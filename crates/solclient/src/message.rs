//! Outbound and inbound messages.

use std::ffi::CString;
use std::os::raw::{c_char, c_uint, c_void};
use std::sync::Arc;

use crate::error::{check, cstr_lossy, Result};
use crate::ffi::{self, Api, Opaque};
use crate::loader::SolClient;
use crate::props::cstring;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DestinationKind {
    Topic,
    Queue,
    TempTopic,
    TempQueue,
}

impl DestinationKind {
    fn to_raw(self) -> i32 {
        match self {
            DestinationKind::Topic => ffi::DEST_TOPIC,
            DestinationKind::Queue => ffi::DEST_QUEUE,
            DestinationKind::TempTopic => ffi::DEST_TOPIC_TEMP,
            DestinationKind::TempQueue => ffi::DEST_QUEUE_TEMP,
        }
    }

    fn from_raw(v: i32) -> Option<Self> {
        Some(match v {
            ffi::DEST_TOPIC => DestinationKind::Topic,
            ffi::DEST_QUEUE => DestinationKind::Queue,
            ffi::DEST_TOPIC_TEMP => DestinationKind::TempTopic,
            ffi::DEST_QUEUE_TEMP => DestinationKind::TempQueue,
            _ => return None,
        })
    }
}

/// Decoded message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// SDT stream (the .NET client's send format); fields concatenated.
    Stream(String),
    /// SDT map; values concatenated.
    Map(String),
    /// Raw binary attachment, decoded as UTF-8 (lossy).
    Binary(String),
    /// XML part.
    Xml(String),
    Empty,
}

impl Payload {
    pub fn text(&self) -> &str {
        match self {
            Payload::Stream(s) | Payload::Map(s) | Payload::Binary(s) | Payload::Xml(s) => s,
            Payload::Empty => "",
        }
    }

    pub fn into_text(self) -> String {
        match self {
            Payload::Stream(s) | Payload::Map(s) | Payload::Binary(s) | Payload::Xml(s) => s,
            Payload::Empty => String::new(),
        }
    }
}

/// Borrowed view of a message owned by the API (valid inside a callback)
/// or by an [`OwnedMessage`].
pub struct MessageView<'a> {
    pub(crate) api: &'a Api,
    pub(crate) ptr: Opaque,
}

impl MessageView<'_> {
    pub fn msg_id(&self) -> Option<u64> {
        let mut id = 0u64;
        // SAFETY: ptr is a live message for the lifetime of the view.
        (unsafe { (self.api.msg_get_msg_id)(self.ptr, &mut id) } == ffi::RC_OK).then_some(id)
    }

    pub fn correlation_id(&self) -> Option<String> {
        let mut p: *const c_char = std::ptr::null();
        // SAFETY: as above; returned string is owned by the message.
        unsafe {
            ((self.api.msg_get_correlation_id)(self.ptr, &mut p) == ffi::RC_OK && !p.is_null())
                .then(|| cstr_lossy(p))
        }
    }

    pub fn destination(&self) -> Option<(DestinationKind, String)> {
        self.dest_with(self.api.msg_get_destination)
    }

    pub fn reply_to(&self) -> Option<(DestinationKind, String)> {
        self.dest_with(self.api.msg_get_reply_to)
    }

    fn dest_with(
        &self,
        f: unsafe extern "C" fn(Opaque, *mut ffi::Destination, usize) -> ffi::ReturnCode,
    ) -> Option<(DestinationKind, String)> {
        let mut d = ffi::Destination { dest_type: ffi::DEST_NULL, dest: std::ptr::null() };
        // SAFETY: d is a properly sized out-parameter.
        unsafe {
            if f(self.ptr, &mut d, std::mem::size_of::<ffi::Destination>()) != ffi::RC_OK {
                return None;
            }
            Some((DestinationKind::from_raw(d.dest_type)?, cstr_lossy(d.dest)))
        }
    }

    /// Sender timestamp in ms since the epoch (only if the sender generated one).
    pub fn sender_timestamp_ms(&self) -> Option<i64> {
        let mut ts = 0i64;
        // SAFETY: out-parameter.
        (unsafe { (self.api.msg_get_sender_timestamp)(self.ptr, &mut ts) } == ffi::RC_OK).then_some(ts)
    }

    /// Decode the body: SDT stream, then SDT map, then binary, then XML.
    pub fn payload(&self) -> Payload {
        // SAFETY: container pointers come from the message and are closed below.
        unsafe {
            let mut container: Opaque = std::ptr::null_mut();
            if (self.api.msg_get_binary_attachment_stream)(self.ptr, &mut container) == ffi::RC_OK {
                let text = read_container(self.api, container);
                (self.api.container_close_map_stream)(&mut container);
                return Payload::Stream(text);
            }
            let mut container: Opaque = std::ptr::null_mut();
            if (self.api.msg_get_binary_attachment_map)(self.ptr, &mut container) == ffi::RC_OK {
                let text = read_container(self.api, container);
                (self.api.container_close_map_stream)(&mut container);
                return Payload::Map(text);
            }
            if let Some(bytes) = self.raw_part(self.api.msg_get_binary_attachment_ptr) {
                return Payload::Binary(String::from_utf8_lossy(bytes).into_owned());
            }
            if let Some(bytes) = self.raw_part(self.api.msg_get_xml_ptr) {
                return Payload::Xml(String::from_utf8_lossy(bytes).into_owned());
            }
        }
        Payload::Empty
    }

    /// # Safety
    /// Returned slice borrows message memory; use before the message is freed.
    unsafe fn raw_part(
        &self,
        f: unsafe extern "C" fn(Opaque, *mut *mut c_void, *mut c_uint) -> ffi::ReturnCode,
    ) -> Option<&[u8]> {
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut len: c_uint = 0;
        if f(self.ptr, &mut p, &mut len) != ffi::RC_OK || p.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(p as *const u8, len as usize))
    }
}

/// Concatenate the textual value of every field (byte arrays as UTF-8).
unsafe fn read_container(api: &Api, container: Opaque) -> String {
    let mut out = String::new();
    while (api.container_has_next_field)(container) != 0 {
        let mut field = ffi::Field { field_type: -1, length: 0, value: [0; 2] };
        let mut name: *const c_char = std::ptr::null();
        if (api.container_get_next_field)(container, &mut field, std::mem::size_of::<ffi::Field>(), &mut name)
            != ffi::RC_OK
        {
            break;
        }
        let v = field.value[0];
        match field.field_type {
            ffi::FIELD_BYTEARRAY => {
                let bytes = std::slice::from_raw_parts(v as usize as *const u8, field.length as usize);
                out.push_str(&String::from_utf8_lossy(bytes));
            }
            ffi::FIELD_STRING => out.push_str(&cstr_lossy(v as usize as *const c_char)),
            ffi::FIELD_BOOL => out.push_str(if v as u8 != 0 { "true" } else { "false" }),
            ffi::FIELD_UINT8 => out.push_str(&(v as u8).to_string()),
            ffi::FIELD_INT8 => out.push_str(&(v as u8 as i8).to_string()),
            ffi::FIELD_UINT16 => out.push_str(&(v as u16).to_string()),
            ffi::FIELD_INT16 => out.push_str(&(v as u16 as i16).to_string()),
            ffi::FIELD_UINT32 => out.push_str(&(v as u32).to_string()),
            ffi::FIELD_INT32 => out.push_str(&(v as u32 as i32).to_string()),
            ffi::FIELD_UINT64 => out.push_str(&v.to_string()),
            ffi::FIELD_INT64 => out.push_str(&(v as i64).to_string()),
            ffi::FIELD_FLOAT => out.push_str(&f32::from_bits(v as u32).to_string()),
            ffi::FIELD_DOUBLE => out.push_str(&f64::from_bits(v).to_string()),
            _ => {}
        }
    }
    out
}

/// Message returned by `sendRequest`; freed on drop.
pub struct OwnedMessage {
    lib: Arc<SolClient>,
    ptr: Opaque,
}

unsafe impl Send for OwnedMessage {}

impl OwnedMessage {
    pub(crate) fn new(lib: Arc<SolClient>, ptr: Opaque) -> Self {
        Self { lib, ptr }
    }

    pub fn view(&self) -> MessageView<'_> {
        MessageView { api: &self.lib.api, ptr: self.ptr }
    }
}

impl Drop for OwnedMessage {
    fn drop(&mut self) {
        // SAFETY: we own the message.
        unsafe { (self.lib.api.msg_free)(&mut self.ptr) };
    }
}

/// Message under construction.
pub struct OutMessage {
    lib: Arc<SolClient>,
    pub(crate) ptr: Opaque,
    stream: Opaque,
    _strings: Vec<CString>,
}

unsafe impl Send for OutMessage {}

impl OutMessage {
    pub fn new(lib: &Arc<SolClient>) -> Result<Self> {
        let mut ptr: Opaque = std::ptr::null_mut();
        // SAFETY: out-parameter.
        let rc = unsafe { (lib.api.msg_alloc)(&mut ptr) };
        check(&lib.api, "solClient_msg_alloc", rc)?;
        Ok(Self { lib: lib.clone(), ptr, stream: std::ptr::null_mut(), _strings: Vec::new() })
    }

    fn api(&self) -> &Api {
        &self.lib.api
    }

    pub fn set_destination(&mut self, kind: DestinationKind, name: &str) -> Result<()> {
        let name = cstring(name)?;
        let mut d = ffi::Destination { dest_type: kind.to_raw(), dest: name.as_ptr() };
        // SAFETY: d and name live across the call; the API copies the name.
        let rc = unsafe { (self.api().msg_set_destination)(self.ptr, &mut d, std::mem::size_of::<ffi::Destination>()) };
        self._strings.push(name);
        check(self.api(), "solClient_msg_setDestination", rc)
    }

    pub fn set_reply_to(&mut self, kind: DestinationKind, name: &str) -> Result<()> {
        let name = cstring(name)?;
        let d = ffi::Destination { dest_type: kind.to_raw(), dest: name.as_ptr() };
        // SAFETY: as above.
        let rc = unsafe { (self.api().msg_set_reply_to)(self.ptr, &d, std::mem::size_of::<ffi::Destination>()) };
        self._strings.push(name);
        check(self.api(), "solClient_msg_setReplyTo", rc)
    }

    /// `persistent = false` means direct delivery.
    pub fn set_persistent(&mut self, persistent: bool) -> Result<()> {
        let mode = if persistent { ffi::DELIVERY_PERSISTENT } else { ffi::DELIVERY_DIRECT };
        // SAFETY: valid message.
        let rc = unsafe { (self.api().msg_set_delivery_mode)(self.ptr, mode) };
        check(self.api(), "solClient_msg_setDeliveryMode", rc)
    }

    pub fn set_correlation_id(&mut self, id: &str) -> Result<()> {
        let id = cstring(id)?;
        // SAFETY: API copies the string.
        let rc = unsafe { (self.api().msg_set_correlation_id)(self.ptr, id.as_ptr()) };
        check(self.api(), "solClient_msg_setCorrelationId", rc)
    }

    /// Raw binary attachment.
    pub fn set_binary(&mut self, bytes: &[u8]) -> Result<()> {
        let len = u32::try_from(bytes.len()).map_err(|_| crate::SolError::InvalidArgument("payload too large".into()))?;
        // SAFETY: API copies the buffer.
        let rc = unsafe { (self.api().msg_set_binary_attachment)(self.ptr, bytes.as_ptr().cast(), len) };
        check(self.api(), "solClient_msg_setBinaryAttachment", rc)
    }

    /// SDT stream with one byte-array field (format used by the .NET client).
    pub fn set_stream_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let len = u32::try_from(bytes.len()).map_err(|_| crate::SolError::InvalidArgument("payload too large".into()))?;
        // SAFETY: stream belongs to the message; closed on drop.
        unsafe {
            let rc = (self.api().msg_create_binary_attachment_stream)(self.ptr, &mut self.stream, len.saturating_add(64));
            check(self.api(), "solClient_msg_createBinaryAttachmentStream", rc)?;
            let rc = (self.api().container_add_byte_array)(self.stream, bytes.as_ptr(), len, std::ptr::null());
            check(self.api(), "solClient_container_addByteArray", rc)
        }
    }
}

impl Drop for OutMessage {
    fn drop(&mut self) {
        // SAFETY: we own both handles.
        unsafe {
            if !self.stream.is_null() {
                (self.lib.api.container_close_map_stream)(&mut self.stream);
            }
            (self.lib.api.msg_free)(&mut self.ptr);
        }
    }
}
