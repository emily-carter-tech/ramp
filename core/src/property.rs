//! Typed access to libmpv properties (time-pos, duration, pause, speed…).

use std::ffi::CStr;

use libmpv_sys::{
    mpv_format_MPV_FORMAT_DOUBLE, mpv_format_MPV_FORMAT_FLAG, mpv_format_MPV_FORMAT_INT64,
    mpv_get_property, mpv_get_property_string, mpv_handle, mpv_set_property, mpv_set_property_string,
};

use crate::error::{check, Error, Result};
use crate::utils::cstr;

/// A snapshot of the most useful playback properties.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropertyMap {
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub pause: bool,
    pub speed: f64,
    pub volume: i64,
    pub mute: bool,
    pub media_title: Option<String>,
    pub file_path: Option<String>,
    pub eof_reached: bool,
    pub seeking: bool,
    pub core_idle: bool,
}

/// `demuxer-cache-state` snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CacheState {
    pub cache_duration: f64,
    pub eof: bool,
    pub underrun: bool,
}

/// Typed wrapper over a property name so we get compile-time spelling safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Property(&'static str);

impl Property {
    pub const TIME_POS: Self = Self("time-pos");
    pub const DURATION: Self = Self("duration");
    pub const PAUSE: Self = Self("pause");
    pub const SPEED: Self = Self("speed");
    pub const VOLUME: Self = Self("volume");
    pub const MUTE: Self = Self("mute");
    pub const MEDIA_TITLE: Self = Self("media-title");
    pub const PATH: Self = Self("path");
    pub const EOF_REACHED: Self = Self("eof-reached");
    pub const SEEKING: Self = Self("seeking");
    pub const CORE_IDLE: Self = Self("core-idle");
    pub const DEMUXER_CACHE_STATE: Self = Self("demuxer-cache-state");

    /// Raw property name as used by libmpv.
    pub fn name(&self) -> &'static str {
        self.0
    }

    /// Fetch the property as an `f64`.
    pub fn get_f64(&self, mpv: *mut mpv_handle) -> Result<Option<f64>> {
        get_f64(mpv, self.0)
    }

    /// Fetch the property as a `bool` flag (`yes`/`no`).
    pub fn get_flag(&self, mpv: *mut mpv_handle) -> Result<bool> {
        get_flag(mpv, self.0)
    }

    /// Fetch the property as an owned [`String`].
    pub fn get_string(&self, mpv: *mut mpv_handle) -> Result<Option<String>> {
        get_string(mpv, self.0)
    }

    /// Fetch the property as an `i64`.
    pub fn get_i64(&self, mpv: *mut mpv_handle) -> Result<Option<i64>> {
        get_i64(mpv, self.0)
    }
}

/// Read an `f64` property. `None` when the property is unavailable (e.g. no file).
pub fn get_f64(mpv: *mut mpv_handle, name: &str) -> Result<Option<f64>> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    let mut value: f64 = 0.0;
    // SAFETY: `mpv` is a live handle, `name` is a valid C string and `value` is a valid out-pointer.
    let rc = unsafe {
        mpv_get_property(mpv, name.as_ptr(), mpv_format_MPV_FORMAT_DOUBLE, &mut value as *mut f64 as *mut _)
    };
    match rc {
        0 => Ok(Some(value)),
        libmpv_sys::mpv_error_MPV_ERROR_PROPERTY_UNAVAILABLE => Ok(None),
        code => Err(Error::Mpv(code)),
    }
}

/// Read an `i64` property. `None` when unavailable.
pub fn get_i64(mpv: *mut mpv_handle, name: &str) -> Result<Option<i64>> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    let mut value: i64 = 0;
    // SAFETY: see `get_f64`.
    let rc = unsafe {
        mpv_get_property(mpv, name.as_ptr(), mpv_format_MPV_FORMAT_INT64, &mut value as *mut i64 as *mut _)
    };
    match rc {
        0 => Ok(Some(value)),
        libmpv_sys::mpv_error_MPV_ERROR_PROPERTY_UNAVAILABLE => Ok(None),
        code => Err(Error::Mpv(code)),
    }
}

/// Read a flag property (`pause`, `mute`, `eof-reached`, ...). Unavailable is
/// reported as `false`.
///
/// Flags MUST be read/written with `MPV_FORMAT_FLAG` (a C `int`): libmpv
/// returns `MPV_ERROR_PROPERTY_FORMAT` when a flag property is queried as
/// `MPV_FORMAT_INT64` (the client only auto-converts INT64 <-> DOUBLE).
pub fn get_flag(mpv: *mut mpv_handle, name: &str) -> Result<bool> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    let mut value: std::os::raw::c_int = 0;
    // SAFETY: `mpv` is a live handle, `name` is a valid C string and `value`
    // is a valid out-pointer for an `int` (MPV_FORMAT_FLAG).
    let rc = unsafe {
        mpv_get_property(
            mpv,
            name.as_ptr(),
            mpv_format_MPV_FORMAT_FLAG,
            &mut value as *mut std::os::raw::c_int as *mut _,
        )
    };
    match rc {
        0 => Ok(value != 0),
        libmpv_sys::mpv_error_MPV_ERROR_PROPERTY_UNAVAILABLE => Ok(false),
        code => Err(Error::Mpv(code)),
    }
}

/// Read a string property. `None` when unavailable.
pub fn get_string(mpv: *mut mpv_handle, name: &str) -> Result<Option<String>> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    // SAFETY: `mpv` live, `name` valid; returns heap string we must free.
    let ptr = unsafe { mpv_get_property_string(mpv, name.as_ptr()) };
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: mpv returns a NUL-terminated heap string.
    let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    // SAFETY: ptr was allocated by mpv.
    // SAFETY: `ptr` was allocated by libmpv and must be released with its allocator.
    unsafe { libmpv_sys::mpv_free(ptr as *mut _) };
    Ok(Some(s))
}

/// Set a property to an `f64`.
pub fn set_f64(mpv: *mut mpv_handle, name: &str, value: f64) -> Result<()> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    // SAFETY: live handle, valid strings, valid in-pointer.
    check(unsafe {
        mpv_set_property(mpv, name.as_ptr(), mpv_format_MPV_FORMAT_DOUBLE, &value as *const f64 as *mut _)
    })
}

/// Set a property to an `i64`.
pub fn set_i64(mpv: *mut mpv_handle, name: &str, value: i64) -> Result<()> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    // SAFETY: live handle, valid strings, valid in-pointer.
    check(unsafe {
        mpv_set_property(mpv, name.as_ptr(), mpv_format_MPV_FORMAT_INT64, &value as *const i64 as *mut _)
    })
}

/// Set a flag property (`yes`/`no`) using `MPV_FORMAT_FLAG`.
pub fn set_flag(mpv: *mut mpv_handle, name: &str, value: bool) -> Result<()> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    let flag: std::os::raw::c_int = if value { 1 } else { 0 };
    // SAFETY: live handle, valid name, `flag` is a valid `int` in-pointer.
    check(unsafe {
        mpv_set_property(
            mpv,
            name.as_ptr(),
            mpv_format_MPV_FORMAT_FLAG,
            &flag as *const std::os::raw::c_int as *mut _,
        )
    })
}

/// Set a property to a string.
pub fn set_string(mpv: *mut mpv_handle, name: &str, value: &str) -> Result<()> {
    if mpv.is_null() {
        return Err(Error::Uninitialized);
    }
    let name = cstr(name)?;
    let value = cstr(value)?;
    // SAFETY: live handle, both pointers valid C strings.
    check(unsafe { mpv_set_property_string(mpv, name.as_ptr(), value.as_ptr()) })
}
