//! Context, session and flow handles.

use std::os::raw::{c_uint, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use crate::error::{check, cstr_lossy, Result};
use crate::ffi::{self, Api, Opaque};
use crate::loader::SolClient;
use crate::message::{MessageView, OutMessage, OwnedMessage};
use crate::props::Props;

// ---------------------------------------------------------------- context

/// A solClient context with its own internal I/O thread.
///
/// One context per GUI tab keeps tabs isolated: a slow consumer in one tab
/// never blocks callbacks of another.
pub struct Context {
    lib: Arc<SolClient>,
    ptr: Opaque,
}

unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Context {
    pub fn new(lib: &Arc<SolClient>) -> Result<Arc<Context>> {
        let mut props = Props::new();
        props.set("CONTEXT_CREATE_THREAD", "1")?;
        let mut ptr: Opaque = std::ptr::null_mut();
        let mut info = ffi::ContextFuncInfo {
            reg_fd: std::ptr::null_mut(),
            unreg_fd: std::ptr::null_mut(),
            user: std::ptr::null_mut(),
        };
        // SAFETY: props and info outlive the call.
        let rc = unsafe {
            (lib.api.context_create)(props.as_ptr(), &mut ptr, &mut info, std::mem::size_of::<ffi::ContextFuncInfo>())
        };
        check(&lib.api, "solClient_context_create", rc)?;
        Ok(Arc::new(Context { lib: lib.clone(), ptr }))
    }

    pub fn library(&self) -> &Arc<SolClient> {
        &self.lib
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: all sessions holding an Arc<Context> are gone.
        unsafe { (self.lib.api.context_destroy)(&mut self.ptr) };
    }
}

// ---------------------------------------------------------------- session

#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub host: String,
    pub vpn: String,
    pub user: String,
    pub password: String,
    pub client_name: Option<String>,
    pub connect_timeout_ms: u32,
    /// Extra passes over the host list on the first connect (-1 = forever).
    pub connect_retries: i32,
    /// Attempts per host before the next one (-1 = forever).
    pub connect_retries_per_host: i32,
    /// Passes over the host list after a connection loss (-1 = forever).
    pub reconnect_retries: i32,
    pub reconnect_retry_wait_ms: u32,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            host: String::new(),
            vpn: String::new(),
            user: String::new(),
            password: String::new(),
            client_name: None,
            connect_timeout_ms: 10_000,
            connect_retries: 0,
            connect_retries_per_host: 0,
            reconnect_retries: 3,
            reconnect_retry_wait_ms: 3_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Up,
    Down(String),
    ConnectFailed(String),
    Reconnecting,
    Reconnected,
    RejectedMessage(String),
    Other { code: u32, info: String },
}

type SessionEventHandler = Box<dyn Fn(SessionEvent) + Send + Sync>;

type SessionMessageHandler = Box<dyn Fn(&MessageView<'_>) + Send + Sync>;

struct SessionCallbacks {
    lib: Arc<SolClient>,
    on_event: SessionEventHandler,
    /// Direct (topic) messages; `None` ignores them.
    on_message: Option<SessionMessageHandler>,
}

struct SessionInner {
    ctx: Arc<Context>,
    ptr: Opaque,
    _callbacks: Box<SessionCallbacks>,
}

unsafe impl Send for SessionInner {}
unsafe impl Sync for SessionInner {}

impl Drop for SessionInner {
    fn drop(&mut self) {
        // SAFETY: flows hold an Arc<SessionInner>, so none are alive here.
        unsafe {
            (self.ctx.lib.api.session_disconnect)(self.ptr);
            (self.ctx.lib.api.session_destroy)(&mut self.ptr);
        }
    }
}

/// Thread-safe session handle (cheap to clone).
#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

impl Session {
    pub fn create(
        ctx: &Arc<Context>,
        opts: &SessionOptions,
        on_event: impl Fn(SessionEvent) + Send + Sync + 'static,
    ) -> Result<Session> {
        Self::create_with_messages(ctx, opts, on_event, None)
    }

    /// Like [`Session::create`], plus a handler for direct messages that
    /// arrive through topic subscriptions ([`Session::subscribe`]). The
    /// handler runs on the context thread and must not block.
    pub fn create_with_messages(
        ctx: &Arc<Context>,
        opts: &SessionOptions,
        on_event: impl Fn(SessionEvent) + Send + Sync + 'static,
        on_message: Option<SessionMessageHandler>,
    ) -> Result<Session> {
        let api = &ctx.lib.api;
        let mut props = Props::new();
        props
            .set("SESSION_HOST", &opts.host)?
            .set("SESSION_VPN_NAME", &opts.vpn)?
            .set("SESSION_USERNAME", &opts.user)?
            .set("SESSION_PASSWORD", &opts.password)?
            .set("SESSION_CONNECT_TIMEOUT_MS", opts.connect_timeout_ms.to_string())?
            .set("SESSION_CONNECT_RETRIES", opts.connect_retries.to_string())?
            .set("SESSION_CONNECT_RETRIES_PER_HOST", opts.connect_retries_per_host.to_string())?
            .set("SESSION_RECONNECT_RETRIES", opts.reconnect_retries.to_string())?
            .set("SESSION_RECONNECT_RETRY_WAIT_MS", opts.reconnect_retry_wait_ms.to_string())?
            // Topic subscriptions survive a reconnect (the API re-adds them;
            // off by default, which silently stops topic receives).
            .set("SESSION_REAPPLY_SUBSCRIPTIONS", "1")?
            .set("SESSION_RCV_TIMESTAMP", "1")?
            .set("SESSION_SEND_TIMESTAMP", "1")?;
        if let Some(name) = opts.client_name.as_deref().filter(|n| !n.is_empty()) {
            props.set("SESSION_CLIENT_NAME", name)?;
        }

        let mut callbacks =
            Box::new(SessionCallbacks { lib: ctx.lib.clone(), on_event: Box::new(on_event), on_message });
        let user = (&mut *callbacks) as *mut SessionCallbacks as *mut c_void;
        let mut info = ffi::SessionFuncInfo {
            rx_info: ffi::CallbackInfo { callback: std::ptr::null_mut(), user: std::ptr::null_mut() },
            event_info: ffi::CallbackInfo { callback: Some(session_event_trampoline), user },
            rx_msg_info: ffi::CallbackInfo { callback: Some(session_rx_trampoline), user },
        };
        let mut ptr: Opaque = std::ptr::null_mut();
        // SAFETY: callbacks box outlives the session (stored in SessionInner).
        let rc = unsafe {
            (api.session_create)(props.as_ptr(), ctx.ptr, &mut ptr, &mut info, std::mem::size_of::<ffi::SessionFuncInfo>())
        };
        check(api, "solClient_session_create", rc)?;
        Ok(Session { inner: Arc::new(SessionInner { ctx: ctx.clone(), ptr, _callbacks: callbacks }) })
    }

    fn api(&self) -> &Api {
        &self.inner.ctx.lib.api
    }

    pub fn library(&self) -> &Arc<SolClient> {
        &self.inner.ctx.lib
    }

    /// Blocking connect.
    pub fn connect(&self) -> Result<()> {
        // SAFETY: valid session.
        let rc = unsafe { (self.api().session_connect)(self.inner.ptr) };
        check(self.api(), "solClient_session_connect", rc)
    }

    pub fn send(&self, msg: &OutMessage) -> Result<()> {
        // SAFETY: the API copies what it needs; msg stays owned by the caller.
        let rc = unsafe { (self.api().session_send_msg)(self.inner.ptr, msg.ptr) };
        check(self.api(), "solClient_session_sendMsg", rc)
    }

    /// Add a topic subscription (wildcards `*` and `>` allowed) and wait for
    /// the broker's confirmation.
    pub fn subscribe(&self, topic: &str) -> Result<()> {
        let t = crate::props::cstring(topic)?;
        // SAFETY: valid session; the API copies the topic.
        let rc = unsafe {
            (self.api().session_topic_subscribe_ext)(self.inner.ptr, ffi::SUBSCRIBE_WAIT_FOR_CONFIRM, t.as_ptr())
        };
        check(self.api(), "solClient_session_topicSubscribeExt", rc)
    }

    pub fn unsubscribe(&self, topic: &str) -> Result<()> {
        let t = crate::props::cstring(topic)?;
        // SAFETY: as above.
        let rc = unsafe {
            (self.api().session_topic_unsubscribe_ext)(self.inner.ptr, ffi::SUBSCRIBE_WAIT_FOR_CONFIRM, t.as_ptr())
        };
        check(self.api(), "solClient_session_topicUnsubscribeExt", rc)
    }

    /// Blocking request/reply.
    pub fn send_request(&self, msg: &OutMessage, timeout_ms: u32) -> Result<OwnedMessage> {
        let mut reply: Opaque = std::ptr::null_mut();
        // SAFETY: reply is an out-parameter owned by us on success.
        let rc = unsafe { (self.api().session_send_request)(self.inner.ptr, msg.ptr, &mut reply, timeout_ms.max(1)) };
        check(self.api(), "solClient_session_sendRequest", rc)?;
        Ok(OwnedMessage::new(self.library().clone(), reply))
    }

    /// Bind a flow to a durable queue.
    pub fn create_flow(
        &self,
        opts: &FlowOptions,
        on_message: impl Fn(&MessageView<'_>) + Send + Sync + 'static,
        on_event: impl Fn(FlowEvent) + Send + Sync + 'static,
    ) -> Result<Flow> {
        let api = self.api();
        let mut props = Props::new();
        props
            .set("FLOW_BIND_BLOCKING", "1")?
            .set("FLOW_BIND_ENTITY_ID", "2")?
            .set("FLOW_BIND_NAME", &opts.queue)?
            .set("FLOW_ACKMODE", if opts.ack == AckMode::Auto { "1" } else { "2" })?
            .set("FLOW_WINDOWSIZE", opts.window_size.clamp(1, 255).to_string())?
            .set("FLOW_START_STATE", if opts.start { "1" } else { "0" })?;
        if opts.browser {
            props.set("FLOW_BROWSER", "1")?;
        }
        if let Some(sel) = opts.selector.as_deref().filter(|s| !s.is_empty()) {
            props.set("FLOW_SELECTOR", sel)?;
        }

        let mut callbacks = Box::new(FlowCallbacks {
            lib: self.library().clone(),
            ack_after_callback: opts.ack == AckMode::ClientAfterCallback,
            on_message: Box::new(on_message),
            on_event: Box::new(on_event),
        });
        let user = (&mut *callbacks) as *mut FlowCallbacks as *mut c_void;
        let mut info = ffi::FlowFuncInfo {
            rx_info: ffi::CallbackInfo { callback: std::ptr::null_mut(), user: std::ptr::null_mut() },
            event_info: ffi::CallbackInfo { callback: Some(flow_event_trampoline), user },
            rx_msg_info: ffi::CallbackInfo { callback: Some(flow_rx_trampoline), user },
        };
        let mut ptr: Opaque = std::ptr::null_mut();
        // SAFETY: callbacks box outlives the flow (stored in Flow).
        let rc = unsafe {
            (api.session_create_flow)(props.as_ptr(), self.inner.ptr, &mut ptr, &mut info, std::mem::size_of::<ffi::FlowFuncInfo>())
        };
        check(api, "solClient_session_createFlow", rc)?;
        Ok(Flow { session: self.inner.clone(), ptr, _callbacks: callbacks })
    }
}

unsafe extern "C" fn session_event_trampoline(_s: Opaque, info: *mut ffi::SessionEventInfo, user: *mut c_void) {
    if info.is_null() || user.is_null() {
        return;
    }
    let cb = &*(user as *const SessionCallbacks);
    let info = &*info;
    let text = cstr_lossy(info.info);
    let event = match info.session_event {
        ffi::SESSION_EVENT_UP_NOTICE => SessionEvent::Up,
        ffi::SESSION_EVENT_DOWN_ERROR => SessionEvent::Down(text),
        ffi::SESSION_EVENT_CONNECT_FAILED_ERROR => SessionEvent::ConnectFailed(text),
        ffi::SESSION_EVENT_RECONNECTING_NOTICE => SessionEvent::Reconnecting,
        ffi::SESSION_EVENT_RECONNECTED_NOTICE => SessionEvent::Reconnected,
        ffi::SESSION_EVENT_REJECTED_MSG_ERROR => SessionEvent::RejectedMessage(text),
        ffi::SESSION_EVENT_ACKNOWLEDGEMENT => return,
        code => SessionEvent::Other { code, info: text },
    };
    let _ = catch_unwind(AssertUnwindSafe(|| (cb.on_event)(event)));
}

/// Direct messages (topic subscriptions). The message is owned by the API
/// and only valid during the call.
unsafe extern "C" fn session_rx_trampoline(_s: Opaque, msg: Opaque, user: *mut c_void) -> c_uint {
    if user.is_null() || msg.is_null() {
        return ffi::CALLBACK_OK;
    }
    let cb = &*(user as *const SessionCallbacks);
    if let Some(on_message) = &cb.on_message {
        let view = MessageView { api: &cb.lib.api, ptr: msg };
        let _ = catch_unwind(AssertUnwindSafe(|| on_message(&view)));
    }
    ffi::CALLBACK_OK
}

// ---------------------------------------------------------------- flow

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckMode {
    /// Broker removes the message on delivery.
    Auto,
    /// Client ack mode; the application acks with [`Flow::ack`] once a
    /// message is really processed. A browser never acks, so messages stay
    /// on the queue. Unacked messages are redelivered, never lost.
    Client,
    /// Client ack mode, acked right after the message callback returns.
    /// Only safe when the callback fully handles the message itself.
    ClientAfterCallback,
}

#[derive(Debug, Clone)]
pub struct FlowOptions {
    pub queue: String,
    pub browser: bool,
    pub ack: AckMode,
    pub selector: Option<String>,
    pub window_size: u32,
    pub start: bool,
}

impl FlowOptions {
    pub fn browse(queue: &str) -> Self {
        Self { queue: queue.into(), browser: true, ack: AckMode::Client, selector: None, window_size: 255, start: true }
    }

    /// Destructive consumer; call [`Flow::ack`] after processing each message.
    pub fn consume(queue: &str) -> Self {
        Self { queue: queue.into(), browser: false, ack: AckMode::Client, selector: None, window_size: 255, start: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowEvent {
    Up,
    Down(String),
    BindFailed(String),
    Active,
    Inactive,
    SessionDown,
    Reconnecting,
    Reconnected,
    Other { code: u32, info: String },
}

type FlowMessageHandler = Box<dyn Fn(&MessageView<'_>) + Send + Sync>;
type FlowEventHandler = Box<dyn Fn(FlowEvent) + Send + Sync>;

struct FlowCallbacks {
    lib: Arc<SolClient>,
    ack_after_callback: bool,
    on_message: FlowMessageHandler,
    on_event: FlowEventHandler,
}

pub struct Flow {
    session: Arc<SessionInner>,
    ptr: Opaque,
    _callbacks: Box<FlowCallbacks>,
}

unsafe impl Send for Flow {}
unsafe impl Sync for Flow {}

impl Flow {
    fn api(&self) -> &Api {
        &self.session.ctx.lib.api
    }

    /// Acknowledge (remove) a processed message. Thread-safe.
    pub fn ack(&self, msg_id: u64) -> Result<()> {
        // SAFETY: valid flow; the API allows acks from any thread.
        let rc = unsafe { (self.api().flow_send_ack)(self.ptr, msg_id) };
        check(self.api(), "solClient_flow_sendAck", rc)
    }

    /// Resume delivery.
    pub fn start(&self) -> Result<()> {
        // SAFETY: valid flow.
        let rc = unsafe { (self.api().flow_start)(self.ptr) };
        check(self.api(), "solClient_flow_start", rc)
    }

    /// Pause delivery; the broker keeps the messages.
    pub fn stop(&self) -> Result<()> {
        // SAFETY: valid flow.
        let rc = unsafe { (self.api().flow_stop)(self.ptr) };
        check(self.api(), "solClient_flow_stop", rc)
    }
}

impl Drop for Flow {
    fn drop(&mut self) {
        // SAFETY: not called from within a flow callback.
        unsafe { (self.session.ctx.lib.api.flow_destroy)(&mut self.ptr) };
    }
}

unsafe extern "C" fn flow_rx_trampoline(flow: Opaque, msg: Opaque, user: *mut c_void) -> c_uint {
    if user.is_null() || msg.is_null() {
        return ffi::CALLBACK_OK;
    }
    let cb = &*(user as *const FlowCallbacks);
    let view = MessageView { api: &cb.lib.api, ptr: msg };
    let _ = catch_unwind(AssertUnwindSafe(|| (cb.on_message)(&view)));
    if cb.ack_after_callback {
        if let Some(id) = view.msg_id() {
            (cb.lib.api.flow_send_ack)(flow, id);
        }
    }
    ffi::CALLBACK_OK
}

unsafe extern "C" fn flow_event_trampoline(_f: Opaque, info: *mut ffi::FlowEventInfo, user: *mut c_void) {
    if info.is_null() || user.is_null() {
        return;
    }
    let cb = &*(user as *const FlowCallbacks);
    let info = &*info;
    let text = cstr_lossy(info.info);
    let event = match info.flow_event {
        ffi::FLOW_EVENT_UP_NOTICE => FlowEvent::Up,
        ffi::FLOW_EVENT_DOWN_ERROR => FlowEvent::Down(text),
        ffi::FLOW_EVENT_BIND_FAILED_ERROR => FlowEvent::BindFailed(text),
        ffi::FLOW_EVENT_ACTIVE => FlowEvent::Active,
        ffi::FLOW_EVENT_INACTIVE => FlowEvent::Inactive,
        ffi::FLOW_EVENT_SESSION_DOWN => FlowEvent::SessionDown,
        ffi::FLOW_EVENT_RECONNECTING => FlowEvent::Reconnecting,
        ffi::FLOW_EVENT_RECONNECTED => FlowEvent::Reconnected,
        code => FlowEvent::Other { code, info: text },
    };
    let _ = catch_unwind(AssertUnwindSafe(|| (cb.on_event)(event)));
}
