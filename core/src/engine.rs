//! Thread-safe facade over a libmpv client handle.
//!
//! The raw `mpv_handle` is not `Send`/`Sync`, so it lives in [`Inner`] behind
//! an [`Arc`], and every access goes through [`Engine::with_handle`], which
//! takes the engine lock and verifies the handle has not been destroyed.

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use libmpv_sys::{
    mpv_command, mpv_create, mpv_event, mpv_handle, mpv_initialize, mpv_set_option,
    mpv_set_option_string, mpv_set_property_string, mpv_terminate_destroy, mpv_wait_event,
};

use crate::error::{check, invalid, Error, Result};
use crate::events::from_event_id;
use crate::property::{self, Property, PropertyMap};
use crate::utils::cstr;

/// Owned libmpv handle plus a liveness flag.
struct Inner {
    ctx: *mut mpv_handle,
    /// Flipped in `Drop` before `mpv_terminate_destroy` runs so no caller
    /// touches a destroyed handle.
    dead: AtomicBool,
    /// Set after `mpv_initialize` succeeds; lets callers take the pre-init
    /// (option) code path for things like `wid` before the surface exists.
    initialized: AtomicBool,
}

// SAFETY: an `mpv_handle` may be used from any thread as long as calls are
// serialized; every call site serializes through the `Engine` mutex, and
// `dead` prevents use after `mpv_terminate_destroy`.
unsafe impl Send for Inner {}
// SAFETY: see above — `&Inner` only exposes the pointer, and all libmpv
// calls made through it happen while holding the engine lock.
unsafe impl Sync for Inner {}

/// A single libmpv player instance.
///
/// Cloning is intentionally not implemented: the handle is destroyed exactly
/// once in `Drop`, and callers that need shared ownership should wrap the
/// engine in an `Arc` themselves.
pub struct Engine {
    inner: Arc<Inner>,
    lock: Mutex<()>,
    tx: mpsc::Sender<Event>,
    rx: Mutex<Option<mpsc::Receiver<Event>>>,
}

impl Engine {
    /// Create a libmpv instance in an uninitialized state.
    ///
    /// Options must be set with [`Engine::init`] before playback.
    pub fn new() -> Result<Self> {
        // SAFETY: no preconditions; returns null only on allocation failure.
        let ctx = unsafe { mpv_create() };
        if ctx.is_null() {
            return Err(Error::Uninitialized);
        }
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            inner: Arc::new(Inner {
                ctx,
                dead: AtomicBool::new(false),
                initialized: AtomicBool::new(false),
            }),
            lock: Mutex::new(()),
            tx,
            rx: Mutex::new(Some(rx)),
        })
    }

    /// Whether the handle is still usable (not yet terminated).
    pub fn is_alive(&self) -> bool {
        !self.inner.dead.load(Ordering::Acquire)
    }

    /// Whether [`Engine::init`] has completed.
    pub fn is_initialized(&self) -> bool {
        self.inner.initialized.load(Ordering::Acquire)
    }

    /// Borrow the raw handle, or null once the engine has been terminated.
    ///
    /// # Safety
    /// The pointer is only valid until the engine is dropped; callers must
    /// not store it beyond the engine's lifetime and must not call libmpv
    /// concurrently with other engine methods (i.e. not from multiple threads
    /// without external serialization).
    pub unsafe fn raw_handle(&self) -> *mut mpv_handle {
        if self.is_alive() {
            self.inner.ctx
        } else {
            ptr::null_mut()
        }
    }

    /// Apply `options` (name/value pairs) and initialize libmpv.
    ///
    /// Options must be set before initialization; this is the only place the
    /// crate does so. Errors from unknown options or an invalid value are
    /// returned before `mpv_initialize` is called.
    pub fn init(&self, options: &[(&str, &str)]) -> Result<()> {
        self.with_handle(|ctx| {
            for (name, value) in options {
                let cname = cstr(name)?;
                let cvalue = cstr(value)?;
                // SAFETY: `ctx` is live (checked by `with_handle`), both
                // arguments are valid NUL-terminated strings that outlive
                // the call.
                if let Err(err) = check(unsafe { mpv_set_option_string(ctx, cname.as_ptr(), cvalue.as_ptr()) }) {
                    return Err(Error::InvalidArgument(format!(
                        "option `{name}` = `{value}`: {err}"
                    )));
                }
            }
            // SAFETY: `ctx` is live and has not been initialized yet.
            check(unsafe { mpv_initialize(ctx) })?;
            self.inner.initialized.store(true, Ordering::Release);
            Ok(())
        })
    }

    /// Take the receiving half of the event channel.
    ///
    /// Returns `None` if the receiver was already taken; there is exactly one
    /// consumer of playback events per engine.
    pub fn take_event_receiver(&mut self) -> Option<mpsc::Receiver<Event>> {
        self.rx.lock().ok().and_then(|mut guard| guard.take())
    }

    /// Drain all pending libmpv events into the event channel.
    ///
    /// Uses a zero timeout so it never blocks; call from a ticker. Events are
    /// sent only after the engine lock has been released, so a slow consumer
    /// cannot stall other engine calls.
    pub fn poll_events(&self) -> Result<()> {
        // `mpv_wait_event` must not be called on an uninitialized handle.
        if !self.is_initialized() {
            return Ok(());
        }
        let drained = self.with_handle(|ctx| {
            let mut drained = Vec::new();
            loop {
                // SAFETY: `ctx` is live. `mpv_wait_event` returns a pointer
                // to storage owned by the handle that is valid until the next
                // `mpv_wait_event` call, so the fields we need are read
                // before the next iteration.
                let (id, reason) = unsafe {
                    let ev = mpv_wait_event(ctx, 0.0);
                    if ev.is_null() {
                        break;
                    }
                    ((*ev).event_id, end_file_reason(ev))
                };
                if id == libmpv_sys::mpv_event_id_MPV_EVENT_NONE {
                    break;
                }
                drained.push(from_event_id(id, reason));
            }
            Ok(drained)
        })?;
        for event in drained {
            // A disconnected receiver just means nobody is listening; that is
            // not an error for the player.
            let _ = self.tx.send(event);
        }
        Ok(())
    }

    /// Load `path` for playback, replacing the current file.
    pub fn load(&self, path: &str) -> Result<()> {
        if path.is_empty() {
            return invalid("path must not be empty");
        }
        let path = cstr(path)?;
        let cmd = cstr("loadfile")?;
        // `mpv_command` takes a NULL-terminated array of arguments.
        let mut args: [*const std::os::raw::c_char; 3] = [cmd.as_ptr(), path.as_ptr(), ptr::null()];
        // SAFETY: `ctx` is live, `args` is a valid NULL-terminated argument
        // vector whose strings outlive the call.
        self.with_handle(|ctx| check(unsafe { mpv_command(ctx, args.as_mut_ptr()) }))
    }

    /// Set the pause state (`true` pauses, `false` resumes).
    pub fn set_pause(&self, paused: bool) -> Result<()> {
        self.with_handle(|ctx| property::set_flag(ctx, Property::PAUSE.name(), paused))
    }

    /// Current pause state. Pre-init this reports `false` instead of an error.
    pub fn pause(&self) -> Result<bool> {
        if !self.is_initialized() {
            return Ok(false);
        }
        self.with_handle(|ctx| property::get_flag(ctx, Property::PAUSE.name()))
    }

    /// Seek relative to the current position by `seconds` (may be negative).
    pub fn seek(&self, seconds: f64) -> Result<()> {
        let amount = cstr(&seconds.to_string())?;
        let flags = cstr("relative")?;
        let mut args = seek_args(&amount, &flags)?;
        // SAFETY: `ctx` is live, `args` is a valid NULL-terminated argument
        // vector whose strings outlive the call.
        self.with_handle(|ctx| check(unsafe { mpv_command(ctx, args.as_mut_ptr()) }))
    }

    /// Seek to an absolute position, clamped to `[0, duration]`.
    ///
    /// When the duration is unknown the position is only clamped at the low
    /// end.
    pub fn seek_absolute(&self, seconds: f64) -> Result<()> {
        let max = self.duration()?.unwrap_or(f64::INFINITY);
        let target = seconds.clamp(0.0, max);
        let amount = cstr(&target.to_string())?;
        let flags = cstr("absolute")?;
        let mut args = seek_args(&amount, &flags)?;
        // SAFETY: `ctx` is live, `args` is a valid NULL-terminated argument
        // vector whose strings outlive the call.
        self.with_handle(|ctx| check(unsafe { mpv_command(ctx, args.as_mut_ptr()) }))
    }

    /// Duration of the current file in seconds, or `None` if unknown.
    pub fn duration(&self) -> Result<Option<f64>> {
        if !self.is_initialized() {
            return Ok(None);
        }
        self.with_handle(|ctx| property::get_f64(ctx, Property::DURATION.name()))
    }

    /// Current playback position in seconds, or `None` if no file is loaded.
    pub fn time_pos(&self) -> Result<Option<f64>> {
        if !self.is_initialized() {
            return Ok(None);
        }
        self.with_handle(|ctx| property::get_f64(ctx, Property::TIME_POS.name()))
    }

    /// Set the volume in percent (`0..=100` typically, mpv allows higher).
    ///
    /// `volume` is a float property in mpv, so it is written as `f64`.
    pub fn set_volume(&self, volume: i64) -> Result<()> {
        self.with_handle(|ctx| property::set_f64(ctx, Property::VOLUME.name(), volume as f64))
    }

    /// Set the mute flag.
    pub fn set_mute(&self, muted: bool) -> Result<()> {
        self.with_handle(|ctx| property::set_flag(ctx, Property::MUTE.name(), muted))
    }

    /// Set the playback speed multiplier (`1.0` is normal speed).
    pub fn set_speed(&self, speed: f64) -> Result<()> {
        self.with_handle(|ctx| property::set_f64(ctx, Property::SPEED.name(), speed))
    }

    /// Set the Android window id (`wid`) for `vo=mediacodec_embed`.
    ///
    /// `wid` is an `ANativeWindow*` cast to `i64` (0 detaches the surface).
    ///
    /// This uses `mpv_set_option` rather than a property write, mirroring how
    /// mpv-android attaches its surface: `wid` is an option that works both
    /// pre-init (applied at `mpv_initialize`) and at runtime (the video
    /// output reconfigures with the new surface).
    pub fn set_wid(&self, wid: i64) -> Result<()> {
        self.with_handle(|ctx| {
            let name = cstr("wid")?;
            // SAFETY: `ctx` is live and `wid` is a valid output pointer.
            check(unsafe {
                mpv_set_option(
                    ctx,
                    name.as_ptr(),
                    libmpv_sys::mpv_format_MPV_FORMAT_INT64,
                    &wid as *const i64 as *mut _,
                )
            })
        })
    }

    /// Set an mpv option by name.
    ///
    /// Before [`Engine::init`] this stores a pending option; afterwards it
    /// only succeeds for options that support runtime changes (like `vo`).
    pub fn set_option(&self, name: &str, value: &str) -> Result<()> {
        self.with_handle(|ctx| {
            let name = cstr(name)?;
            let value = cstr(value)?;
            // SAFETY: `ctx` is live; both pointers are valid NUL-terminated.
            check(unsafe { mpv_set_option_string(ctx, name.as_ptr(), value.as_ptr()) })
        })
    }

    /// Set an mpv property by name and string value.
    ///
    /// Used for the runtime `vo` switch (e.g. `vo=null` → `vo=mediacodec_embed`)
    /// once the handle is initialised.
    pub fn set_property_string(&self, name: &str, value: &str) -> Result<()> {
        self.with_handle(|ctx| {
            let name = cstr(name)?;
            let value = cstr(value)?;
            // SAFETY: `ctx` is live; both pointers are valid NUL-terminated.
            check(unsafe { mpv_set_property_string(ctx, name.as_ptr(), value.as_ptr()) })
        })
    }

    /// Capture the playback properties the UI displays.
    ///
    /// Properties that are unavailable (e.g. `time-pos` with no file) are
    /// reported as `None`/defaults rather than failing the whole snapshot.
    pub fn snapshot(&self) -> Result<PropertyMap> {
        self.with_handle(|ctx| {
            Ok(PropertyMap {
                time_pos: property::get_f64(ctx, Property::TIME_POS.name())?,
                duration: property::get_f64(ctx, Property::DURATION.name())?,
                pause: property::get_flag(ctx, Property::PAUSE.name())?,
                speed: property::get_f64(ctx, Property::SPEED.name())?.unwrap_or(1.0),
                volume: property::get_f64(ctx, Property::VOLUME.name())?
                    .map(|v| v.round() as i64)
                    .unwrap_or(0),
                mute: property::get_flag(ctx, Property::MUTE.name())?,
                media_title: property::get_string(ctx, Property::MEDIA_TITLE.name())?,
                file_path: property::get_string(ctx, Property::PATH.name())?,
                eof_reached: property::get_flag(ctx, Property::EOF_REACHED.name())?,
                seeking: property::get_flag(ctx, Property::SEEKING.name())?,
                core_idle: property::get_flag(ctx, Property::CORE_IDLE.name())?,
            })
        })
    }

    /// Run `f` with the live handle while holding the engine lock.
    ///
    /// Returns [`Error::Uninitialized`] if the handle was already terminated
    /// so callers never touch a dangling pointer.
    fn with_handle<T>(&self, f: impl FnOnce(*mut mpv_handle) -> Result<T>) -> Result<T> {
        let _guard = self.lock.lock().map_err(|_| Error::Uninitialized)?;
        if !self.is_alive() {
            return Err(Error::Uninitialized);
        }
        // SAFETY: `dead` is false and we hold the lock, so the handle is
        // live and no other thread is inside libmpv through this engine.
        f(self.inner.ctx)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // The swap guarantees `mpv_terminate_destroy` runs exactly once per
        // handle, even if `drop` were somehow reached twice.
        if self.inner.dead.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: `dead` is now true, so no `with_handle` call can be using
        // the handle; the pointer came from `mpv_create` and has not been
        // destroyed before.
        unsafe { mpv_terminate_destroy(self.inner.ctx) };
    }
}

/// Build the NULL-terminated `seek` argument vector for `mpv_command`.
fn seek_args(
    amount: &std::ffi::CString,
    flags: &std::ffi::CString,
) -> Result<[*const std::os::raw::c_char; 4]> {
    let cmd = cstr("seek")?;
    Ok([cmd.as_ptr(), amount.as_ptr(), flags.as_ptr(), ptr::null()])
}

/// Read the `reason` of an `MPV_EVENT_END_FILE` event (`mpv_end_file_reason`:
/// 0 = EOF, 2 = stopped, 3 = quit, 4 = error, 5 = redirect), `0` for every
/// other event (and when the optional payload is missing).
///
/// # Safety
/// `event` must point to a valid `mpv_event` returned by `mpv_wait_event`
/// whose storage is still alive (i.e. `mpv_wait_event` has not been called
/// again).
unsafe fn end_file_reason(event: *const mpv_event) -> i64 {
    if (*event).event_id != libmpv_sys::mpv_event_id_MPV_EVENT_END_FILE {
        return 0;
    }
    let data = (*event).data as *const libmpv_sys::mpv_event_end_file;
    if data.is_null() {
        return 0;
    }
    // SAFETY: for END_FILE, `data` references an `mpv_event_end_file` owned
    // by the handle and valid under the same lifetime as `event`.
    unsafe { (*data).reason as i64 }
}

use crate::events::Event;
