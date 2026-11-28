//! Raw declarations of the subset of the Solace C API (solClient 7.x) used by
//! this project. Layouts match `solClient.h` on 64-bit targets.
//!
//! Symbols are resolved at runtime (see [`Api::load`]), so building does not
//! need the Solace SDK. Only running against a broker does.

#![allow(non_camel_case_types, dead_code)]

use std::os::raw::{c_char, c_int, c_uchar, c_uint, c_void};

pub type ReturnCode = c_int;
pub type Opaque = *mut c_void;
pub type PropArray = *mut *const c_char;

pub const RC_OK: ReturnCode = 0;
pub const RC_WOULD_BLOCK: ReturnCode = 1;
pub const RC_IN_PROGRESS: ReturnCode = 2;
pub const RC_NOT_READY: ReturnCode = 3;
pub const RC_EOS: ReturnCode = 4;
pub const RC_NOT_FOUND: ReturnCode = 5;
pub const RC_NOEVENT: ReturnCode = 6;
pub const RC_INCOMPLETE: ReturnCode = 7;
pub const RC_ROLLBACK: ReturnCode = 8;
pub const RC_FAIL: ReturnCode = -1;

pub const CALLBACK_OK: c_uint = 0;

/// `SOLCLIENT_SUBSCRIBE_FLAGS_WAITFORCONFIRM`: block until the broker confirms.
pub const SUBSCRIBE_WAIT_FOR_CONFIRM: c_uint = 0x02;

pub const LOG_ERROR: c_uint = 3;
pub const LOG_WARNING: c_uint = 4;
pub const LOG_NOTICE: c_uint = 5;
pub const LOG_INFO: c_uint = 6;

pub const DEST_NULL: c_int = -1;
pub const DEST_TOPIC: c_int = 0;
pub const DEST_QUEUE: c_int = 1;
pub const DEST_TOPIC_TEMP: c_int = 2;
pub const DEST_QUEUE_TEMP: c_int = 3;

pub const DELIVERY_DIRECT: c_uint = 0;
pub const DELIVERY_PERSISTENT: c_uint = 16;
pub const DELIVERY_NONPERSISTENT: c_uint = 32;

// solClient_fieldType_t
pub const FIELD_BOOL: c_int = 0;
pub const FIELD_UINT8: c_int = 1;
pub const FIELD_INT8: c_int = 2;
pub const FIELD_UINT16: c_int = 3;
pub const FIELD_INT16: c_int = 4;
pub const FIELD_UINT32: c_int = 5;
pub const FIELD_INT32: c_int = 6;
pub const FIELD_UINT64: c_int = 7;
pub const FIELD_INT64: c_int = 8;
pub const FIELD_WCHAR: c_int = 9;
pub const FIELD_STRING: c_int = 10;
pub const FIELD_BYTEARRAY: c_int = 11;
pub const FIELD_FLOAT: c_int = 12;
pub const FIELD_DOUBLE: c_int = 13;
pub const FIELD_MAP: c_int = 14;
pub const FIELD_STREAM: c_int = 15;
pub const FIELD_NULL: c_int = 16;

// solClient_session_event_t (subset)
pub const SESSION_EVENT_UP_NOTICE: c_uint = 0;
pub const SESSION_EVENT_DOWN_ERROR: c_uint = 1;
pub const SESSION_EVENT_CONNECT_FAILED_ERROR: c_uint = 2;
pub const SESSION_EVENT_REJECTED_MSG_ERROR: c_uint = 3;
pub const SESSION_EVENT_ACKNOWLEDGEMENT: c_uint = 6;
pub const SESSION_EVENT_RECONNECTING_NOTICE: c_uint = 12;
pub const SESSION_EVENT_RECONNECTED_NOTICE: c_uint = 13;

// solClient_flow_event_t
pub const FLOW_EVENT_UP_NOTICE: c_uint = 0;
pub const FLOW_EVENT_DOWN_ERROR: c_uint = 1;
pub const FLOW_EVENT_BIND_FAILED_ERROR: c_uint = 2;
pub const FLOW_EVENT_REJECTED_MSG_ERROR: c_uint = 3;
pub const FLOW_EVENT_SESSION_DOWN: c_uint = 4;
pub const FLOW_EVENT_ACTIVE: c_uint = 5;
pub const FLOW_EVENT_INACTIVE: c_uint = 6;
pub const FLOW_EVENT_RECONNECTING: c_uint = 7;
pub const FLOW_EVENT_RECONNECTED: c_uint = 8;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Destination {
    pub dest_type: c_int,
    pub dest: *const c_char,
}

/// `solClient_field_t`: type, length, 16-byte value union.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Field {
    pub field_type: c_int,
    pub length: c_uint,
    pub value: [u64; 2],
}

#[repr(C)]
pub struct ErrorInfo {
    pub sub_code: c_uint,
    pub response_code: c_uint,
    pub error_str: [c_char; 256],
}

#[repr(C)]
pub struct SessionEventInfo {
    pub session_event: c_uint,
    pub response_code: c_uint,
    pub info: *const c_char,
    pub correlation: *mut c_void,
}

#[repr(C)]
pub struct FlowEventInfo {
    pub flow_event: c_uint,
    pub response_code: c_uint,
    pub info: *const c_char,
}

pub type SessionRxMsgFn = Option<unsafe extern "C" fn(Opaque, Opaque, *mut c_void) -> c_uint>;
pub type SessionEventFn = Option<unsafe extern "C" fn(Opaque, *mut SessionEventInfo, *mut c_void)>;
pub type FlowRxMsgFn = Option<unsafe extern "C" fn(Opaque, Opaque, *mut c_void) -> c_uint>;
pub type FlowEventFn = Option<unsafe extern "C" fn(Opaque, *mut FlowEventInfo, *mut c_void)>;

#[repr(C)]
pub struct CallbackInfo<F> {
    pub callback: F,
    pub user: *mut c_void,
}

#[repr(C)]
pub struct ContextFuncInfo {
    pub reg_fd: *mut c_void,
    pub unreg_fd: *mut c_void,
    pub user: *mut c_void,
}

#[repr(C)]
pub struct SessionFuncInfo {
    pub rx_info: CallbackInfo<*mut c_void>,
    pub event_info: CallbackInfo<SessionEventFn>,
    pub rx_msg_info: CallbackInfo<SessionRxMsgFn>,
}

#[repr(C)]
pub struct FlowFuncInfo {
    pub rx_info: CallbackInfo<*mut c_void>,
    pub event_info: CallbackInfo<FlowEventFn>,
    pub rx_msg_info: CallbackInfo<FlowRxMsgFn>,
}

macro_rules! solclient_api {
    ($( $field:ident => $sym:literal : fn($($arg:ty),*) -> $ret:ty; )*) => {
        /// Function table resolved from `libsolclient`.
        pub struct Api {
            $( pub $field: unsafe extern "C" fn($($arg),*) -> $ret, )*
            _lib: libloading::Library,
        }

        impl Api {
            /// # Safety
            /// `lib` must be a genuine solClient 7.x library.
            pub unsafe fn load(lib: libloading::Library) -> Result<Self, libloading::Error> {
                $(
                    let $field = *lib.get::<unsafe extern "C" fn($($arg),*) -> $ret>(
                        concat!($sym, "\0").as_bytes(),
                    )?;
                )*
                Ok(Self { $($field,)* _lib: lib })
            }
        }
    };
}

solclient_api! {
    initialize => "solClient_initialize": fn(c_uint, PropArray) -> ReturnCode;
    get_last_error_info => "solClient_getLastErrorInfo": fn() -> *mut ErrorInfo;
    return_code_to_string => "solClient_returnCodeToString": fn(ReturnCode) -> *const c_char;

    context_create => "solClient_context_create": fn(PropArray, *mut Opaque, *mut ContextFuncInfo, usize) -> ReturnCode;
    context_destroy => "solClient_context_destroy": fn(*mut Opaque) -> ReturnCode;

    session_create => "solClient_session_create": fn(PropArray, Opaque, *mut Opaque, *mut SessionFuncInfo, usize) -> ReturnCode;
    session_connect => "solClient_session_connect": fn(Opaque) -> ReturnCode;
    session_disconnect => "solClient_session_disconnect": fn(Opaque) -> ReturnCode;
    session_destroy => "solClient_session_destroy": fn(*mut Opaque) -> ReturnCode;
    session_send_msg => "solClient_session_sendMsg": fn(Opaque, Opaque) -> ReturnCode;
    session_send_request => "solClient_session_sendRequest": fn(Opaque, Opaque, *mut Opaque, c_uint) -> ReturnCode;
    session_topic_subscribe_ext => "solClient_session_topicSubscribeExt": fn(Opaque, c_uint, *const c_char) -> ReturnCode;
    session_topic_unsubscribe_ext => "solClient_session_topicUnsubscribeExt": fn(Opaque, c_uint, *const c_char) -> ReturnCode;
    session_create_flow => "solClient_session_createFlow": fn(PropArray, Opaque, *mut Opaque, *mut FlowFuncInfo, usize) -> ReturnCode;

    flow_start => "solClient_flow_start": fn(Opaque) -> ReturnCode;
    flow_stop => "solClient_flow_stop": fn(Opaque) -> ReturnCode;
    flow_destroy => "solClient_flow_destroy": fn(*mut Opaque) -> ReturnCode;
    flow_send_ack => "solClient_flow_sendAck": fn(Opaque, u64) -> ReturnCode;

    msg_alloc => "solClient_msg_alloc": fn(*mut Opaque) -> ReturnCode;
    msg_free => "solClient_msg_free": fn(*mut Opaque) -> ReturnCode;
    msg_set_destination => "solClient_msg_setDestination": fn(Opaque, *mut Destination, usize) -> ReturnCode;
    msg_get_destination => "solClient_msg_getDestination": fn(Opaque, *mut Destination, usize) -> ReturnCode;
    msg_set_reply_to => "solClient_msg_setReplyTo": fn(Opaque, *const Destination, usize) -> ReturnCode;
    msg_get_reply_to => "solClient_msg_getReplyTo": fn(Opaque, *mut Destination, usize) -> ReturnCode;
    msg_set_delivery_mode => "solClient_msg_setDeliveryMode": fn(Opaque, c_uint) -> ReturnCode;
    msg_set_correlation_id => "solClient_msg_setCorrelationId": fn(Opaque, *const c_char) -> ReturnCode;
    msg_get_correlation_id => "solClient_msg_getCorrelationId": fn(Opaque, *mut *const c_char) -> ReturnCode;
    msg_get_msg_id => "solClient_msg_getMsgId": fn(Opaque, *mut u64) -> ReturnCode;
    msg_get_sender_timestamp => "solClient_msg_getSenderTimestamp": fn(Opaque, *mut i64) -> ReturnCode;
    msg_get_rcv_timestamp => "solClient_msg_getRcvTimestamp": fn(Opaque, *mut i64) -> ReturnCode;
    msg_set_binary_attachment => "solClient_msg_setBinaryAttachment": fn(Opaque, *const c_void, c_uint) -> ReturnCode;
    msg_get_binary_attachment_ptr => "solClient_msg_getBinaryAttachmentPtr": fn(Opaque, *mut *mut c_void, *mut c_uint) -> ReturnCode;
    msg_get_xml_ptr => "solClient_msg_getXmlPtr": fn(Opaque, *mut *mut c_void, *mut c_uint) -> ReturnCode;
    msg_get_binary_attachment_stream => "solClient_msg_getBinaryAttachmentStream": fn(Opaque, *mut Opaque) -> ReturnCode;
    msg_get_binary_attachment_map => "solClient_msg_getBinaryAttachmentMap": fn(Opaque, *mut Opaque) -> ReturnCode;
    msg_create_binary_attachment_stream => "solClient_msg_createBinaryAttachmentStream": fn(Opaque, *mut Opaque, c_uint) -> ReturnCode;

    container_add_byte_array => "solClient_container_addByteArray": fn(Opaque, *const u8, c_uint, *const c_char) -> ReturnCode;
    container_has_next_field => "solClient_container_hasNextField": fn(Opaque) -> c_uchar;
    container_get_next_field => "solClient_container_getNextField": fn(Opaque, *mut Field, usize, *mut *const c_char) -> ReturnCode;
    container_close_map_stream => "solClient_container_closeMapStream": fn(*mut Opaque) -> ReturnCode;
}
