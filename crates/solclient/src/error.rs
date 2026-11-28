use std::ffi::CStr;

use crate::ffi::{self, Api, ReturnCode};

#[derive(Debug, Clone, thiserror::Error)]
pub enum SolError {
    #[error("solClient library not available: {0}")]
    Library(String),
    #[error("{op} failed ({rc_name}, subcode {sub_code}): {message}")]
    Call {
        op: &'static str,
        rc: ReturnCode,
        rc_name: String,
        sub_code: u32,
        message: String,
    },
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

pub type Result<T> = std::result::Result<T, SolError>;

impl SolError {
    /// Build from the thread-local last error. Call right after the failing API call.
    pub(crate) fn last(api: &Api, op: &'static str, rc: ReturnCode) -> Self {
        // SAFETY: both functions return pointers to static / thread-local storage.
        unsafe {
            let rc_name = cstr_lossy((api.return_code_to_string)(rc));
            let info = (api.get_last_error_info)();
            let (sub_code, message) = if info.is_null() {
                (0, String::new())
            } else {
                let info = &*info;
                (info.sub_code, cstr_lossy(info.error_str.as_ptr()))
            };
            SolError::Call { op, rc, rc_name, sub_code, message }
        }
    }

    /// `true` for a request/reply or bind timeout (subcode `SOLCLIENT_SUBCODE_TIMEOUT` = 10).
    pub fn is_timeout(&self) -> bool {
        matches!(self, SolError::Call { sub_code: 10, .. })
    }
}

pub(crate) fn check(api: &Api, op: &'static str, rc: ReturnCode) -> Result<()> {
    if rc == ffi::RC_OK {
        Ok(())
    } else {
        Err(SolError::last(api, op, rc))
    }
}

/// # Safety
/// `p` must be null or a valid NUL-terminated string.
pub(crate) unsafe fn cstr_lossy(p: *const std::os::raw::c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}
