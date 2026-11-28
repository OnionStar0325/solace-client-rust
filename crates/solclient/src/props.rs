//! NUL-terminated `key, value, key, value, NULL` property arrays.

use std::ffi::CString;
use std::os::raw::c_char;

use crate::error::{Result, SolError};

#[derive(Default)]
pub(crate) struct Props {
    strings: Vec<CString>,
    ptrs: Vec<*const c_char>,
}

impl Props {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: &str, value: impl AsRef<str>) -> Result<&mut Self> {
        let k = cstring(key)?;
        let v = cstring(value.as_ref())?;
        self.strings.push(k);
        self.strings.push(v);
        Ok(self)
    }

    /// Pointer valid while `self` lives and is not modified.
    pub fn as_ptr(&mut self) -> *mut *const c_char {
        self.ptrs = self.strings.iter().map(|s| s.as_ptr()).collect();
        self.ptrs.push(std::ptr::null());
        self.ptrs.as_mut_ptr()
    }
}

pub(crate) fn cstring(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| SolError::InvalidArgument(format!("NUL byte in `{s}`")))
}
