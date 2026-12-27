//! Small helpers shared across the engine.

use std::ffi::{CStr, CString};

use crate::error::{Error, Result};

/// Build a [`CString`], mapping interior NUL bytes to [`Error::InteriorNul`].
pub fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error::InteriorNul)
}

/// Read a `char*` owned by libmpv into an owned [`String`].
///
/// # Safety
/// `ptr` must be either null or a valid pointer to a NUL-terminated string.
pub unsafe fn cstr_to_string(ptr: *const std::os::raw::c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: caller guarantees a valid NUL-terminated string.
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}
