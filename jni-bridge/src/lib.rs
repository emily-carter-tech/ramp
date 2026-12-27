//! JNI bridge between Kotlin (`com.alma.ramp.player.MpvJni`) and `ramp-core`.
//!
//! The engine lives in a `static OnceLock<Mutex<Option<Engine>>>` so Kotlin can
//! address it without passing pointers across the boundary. The engine's event
//! receiver is taken once at creation and parked in a second static; every
//! [`nativePollEvents`] call borrows it, drains it, and puts it back.
//!
//! Every exported entry point is exception-safe: engine/JNI failures become a
//! pending `java/lang/IllegalStateException` and the function returns a neutral
//! value instead of unwinding across the JNI boundary.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::os::raw::c_int;
use std::ptr;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Mutex, MutexGuard, OnceLock};

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jdouble, jint, JavaVM, JNI_FALSE, JNI_TRUE, JNI_VERSION_1_6};
use jni::JNIEnv;
use ramp_core::{Engine, Event};

// FFmpeg's JNI bridge (exported by `libavcodec.so`, which is built with
// `--enable-jni` in the bundled mpv-android ffmpeg).
//
// mpv's Android video output (`vo_mediacodec_embed`) converts the Java
// `Surface` handed to it via `wid` with `ANativeWindow_fromSurface()`, and
// FFmpeg's `content://` protocol resolves URIs through the ContentResolver.
// Both get their `JNIEnv` from `ff_jni_get_env()` -> `av_jni_get_java_vm()`,
// which returns NULL (and makes mpv abort VO init) until
// `av_jni_set_java_vm()` has been called.
#[link(name = "avcodec")]
extern "C" {
    // int av_jni_set_java_vm(void *vm, void *log_ctx);
    fn av_jni_set_java_vm(vm: *mut c_void, log_ctx: *mut c_void) -> c_int;
    // int av_jni_set_android_app_ctx(void *app_ctx, void *log_ctx);
    // `app_ctx` must be a JNI *global* reference to the Android Context.
    fn av_jni_set_android_app_ctx(app_ctx: *mut c_void, log_ctx: *mut c_void) -> c_int;
}

/// Called by the Android runtime while `System.loadLibrary("ramp_jni")` is
/// resolving the library. Registers the JavaVM with FFmpeg so mpv can use JNI
/// (Surface -> ANativeWindow, content:// URIs) later on native threads.
#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
    if !vm.is_null() {
        // SAFETY: `vm` is the valid JavaVM pointer supplied by the runtime.
        // FFmpeg only stores it (and returns an error if a different VM was
        // already registered).
        let _ = unsafe { av_jni_set_java_vm(vm as *mut c_void, ptr::null_mut()) };
    }
    JNI_VERSION_1_6
}

/// Global reference to the Android `Application` context handed to FFmpeg via
/// `av_jni_set_android_app_ctx`; FFmpeg keeps the raw pointer, so the `GlobalRef`
/// must stay alive for the whole process lifetime.
fn app_ctx_ref() -> &'static Mutex<Option<jni::objects::GlobalRef>> {
    static REF: OnceLock<Mutex<Option<jni::objects::GlobalRef>>> = OnceLock::new();
    REF.get_or_init(|| Mutex::new(None))
}

/// The prebuilt mpv/ffmpeg in this bundle is built with JNI support: the
/// `wid` value is the address of a Java `Surface` global reference, which
/// mpv's Android video code turns into an `ANativeWindow` with
/// `ANativeWindow_fromSurface()` (using the JNIEnv from FFmpeg's
/// `av_jni_get_java_vm()`). The reference must outlive every mpv video
/// reconfiguration, so we hold it here and only release it on detach/destroy.
fn surface_ref() -> &'static Mutex<Option<jni::objects::GlobalRef>> {
    static REF: std::sync::OnceLock<std::sync::Mutex<Option<jni::objects::GlobalRef>>> =
        std::sync::OnceLock::new();
    REF.get_or_init(|| std::sync::Mutex::new(None))
}

/// Errors crossing JNI become exceptions with this class name.
const EXC: &str = "java/lang/IllegalStateException";

/// Event type codes handed to `MpvEvents.onEvent(int, long)`.
const EV_END_FILE: jint = 1;
const EV_FILE_LOADED: jint = 2;
const EV_IDLE_ACTIVE: jint = 3;
const EV_TICK: jint = 4;
const EV_UNKNOWN: jint = 5;

/// Global engine slot. Kotlin is the sole owner and drives its lifecycle.
fn slot() -> &'static Mutex<Option<Engine>> {
    static SLOT: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Global event receiver, taken from the engine in `nativeCreate` and parked
/// here between `nativePollEvents` calls.
fn receiver() -> &'static Mutex<Option<Receiver<Event>>> {
    static RX: OnceLock<Mutex<Option<Receiver<Event>>>> = OnceLock::new();
    RX.get_or_init(|| Mutex::new(None))
}

/// Lock `mutex`, turning poisoning into a Java exception instead of a panic.
fn lock<'a, T>(env: &mut JNIEnv, mutex: &'a Mutex<T>) -> Option<MutexGuard<'a, T>> {
    match mutex.lock() {
        Ok(guard) => Some(guard),
        Err(_) => {
            env.throw_new(EXC, "player state lock poisoned").ok();
            None
        }
    }
}

/// Run `f` against the engine stored in the global slot.
///
/// Returns `None` (with a `java/lang/IllegalStateException` pending) when the
/// engine is missing, the slot lock is poisoned, or the call failed. Callers
/// turn that into a neutral value with `unwrap_or(..)`.
fn with_engine<R>(
    env: &mut JNIEnv,
    f: impl FnOnce(&Engine) -> ramp_core::Result<R>,
) -> Option<R> {
    let guard = lock(env, slot())?;
    let engine = match guard.as_ref() {
        Some(engine) => engine,
        None => {
            drop(guard);
            env.throw_new(EXC, "player not initialized").ok();
            return None;
        }
    };
    let result = f(engine);
    drop(guard);
    match result {
        Ok(value) => Some(value),
        Err(err) => {
            env.throw_new(EXC, err.to_string()).ok();
            None
        }
    }
}

/// Read a `java.util.Map<String,String>` into owned pairs.
///
/// `java.util.Map` has no `iterator()` method — iteration goes through
/// `entrySet()` -> `Set.iterator()` -> `Map.Entry.getKey()/getValue()`.
/// Calling `iterator()` on the Map directly threw `NoSuchMethodError` inside
/// `nativeInit`, leaving libmpv uninitialized.
///
/// Returns `None` (with an exception pending) if the map cannot be walked or a
/// key/value is not a `java.lang.String`.
fn read_map(env: &mut JNIEnv, map: &JObject) -> Option<Vec<(String, String)>> {
    let entries = env
        .call_method(map, "entrySet", "()Ljava/util/Set;", &[])
        .and_then(|v| v.l())
        .map_err(|e| {
            env.throw_new(EXC, format!("cannot read options map (entrySet): {e}")).ok();
        })
        .ok()?;

    let iter = env
        .call_method(&entries, "iterator", "()Ljava/util/Iterator;", &[])
        .and_then(|v| v.l())
        .map_err(|e| {
            env.throw_new(EXC, format!("cannot iterate options map: {e}")).ok();
        })
        .ok()?;

    let mut pairs = Vec::new();
    loop {
        let has_next = env
            .call_method(&iter, "hasNext", "()Z", &[])
            .and_then(|v| v.z())
            .map_err(|e| {
                env.throw_new(EXC, format!("cannot read options map: {e}")).ok();
            })
            .ok()?;
        if !has_next {
            break;
        }

        let entry = env
            .call_method(&iter, "next", "()Ljava/lang/Object;", &[])
            .and_then(|v| v.l())
            .map_err(|e| {
                env.throw_new(EXC, format!("cannot read options map entry: {e}"))
                    .ok();
            })
            .ok()?;

        let key_obj = env
            .call_method(&entry, "getKey", "()Ljava/lang/Object;", &[])
            .and_then(|v| v.l())
            .ok()?;
        let value_obj = env
            .call_method(&entry, "getValue", "()Ljava/lang/Object;", &[])
            .and_then(|v| v.l())
            .ok()?;

        let key = object_to_string(env, key_obj)?;
        let value = object_to_string(env, value_obj)?;
        pairs.push((key, value));
    }
    Some(pairs)
}

/// Convert a `java.lang.String` object into an owned Rust string.
fn object_to_string(env: &mut JNIEnv, obj: JObject) -> Option<String> {
    let string: JString = obj.into();
    let fetched = env.get_string(&string);
    match fetched {
        Ok(java_str) => Some(String::from(java_str)),
        Err(e) => {
            env.throw_new(EXC, format!("expected a java.lang.String: {e}"))
                .ok();
            None
        }
    }
}

/// Register the Android application context with FFmpeg's JNI bridge so the
/// `content://` protocol can reach ContentResolver.openFileDescriptor.
/// Returns 0 on success, negative on failure.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetAppContext(
    mut env: JNIEnv,
    _class: JClass,
    context: JObject,
) -> jint {
    if context.as_raw().is_null() {
        return -1;
    }
    let global = match env.new_global_ref(&context) {
        Ok(g) => g,
        Err(e) => {
            env.throw_new(EXC, format!("NewGlobalRef(context) failed: {e}")).ok();
            return -1;
        }
    };
    let mut guard = match lock(&mut env, app_ctx_ref()) {
        Some(g) => g,
        None => return -2,
    };
    *guard = Some(global);
    let raw = guard
        .as_ref()
        .map(|g| g.as_raw() as *mut c_void)
        .unwrap_or(ptr::null_mut());
    // SAFETY: `raw` is a live global JNI reference (kept in `app_ctx_ref`).
    let rc = unsafe { av_jni_set_android_app_ctx(raw, ptr::null_mut()) };
    if rc < 0 {
        *guard = None;
        env.throw_new(
            EXC,
            format!("av_jni_set_android_app_ctx failed: {rc}"),
        )
        .ok();
    }
    rc
}

/// Create the engine. Idempotent: an existing engine is replaced.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeCreate(
    mut env: JNIEnv,
    _class: JClass,
) {
    let mut engine = match Engine::new() {
        Ok(engine) => engine,
        Err(err) => {
            env.throw_new(EXC, err.to_string()).ok();
            return;
        }
    };
    // The receiver must leave the engine before it is shared, otherwise the
    // first poll would race `take_event_receiver`.
    let rx = engine.take_event_receiver();
    match lock(&mut env, slot()) {
        Some(mut guard) => *guard = Some(engine),
        None => return,
    }
    match lock(&mut env, receiver()) {
        Some(mut guard) => *guard = rx,
        None => {}
    }
}

/// Initialise libmpv with key/value option pairs from a `Map<String,String>`.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    options: JObject,
) {
    let pairs = match read_map(&mut env, &options) {
        Some(pairs) => pairs,
        None => return,
    };
    let borrowed: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    with_engine(&mut env, |engine| engine.init(&borrowed));
}

/// Load a file path or URL.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeLoad(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) {
    let path = match env.get_string(&path) {
        Ok(java_str) => String::from(java_str),
        Err(e) => {
            env.throw_new(EXC, format!("path is not a string: {e}")).ok();
            return;
        }
    };
    with_engine(&mut env, |engine| engine.load(&path));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetPause(
    mut env: JNIEnv,
    _class: JClass,
    pause: jboolean,
) {
    with_engine(&mut env, |engine| engine.set_pause(pause == JNI_TRUE));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeIsPaused(
    mut env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let paused = with_engine(&mut env, |engine| engine.pause()).unwrap_or(false);
    if paused {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSeek(
    mut env: JNIEnv,
    _class: JClass,
    seconds: jdouble,
) {
    with_engine(&mut env, |engine| engine.seek(seconds));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSeekAbsolute(
    mut env: JNIEnv,
    _class: JClass,
    seconds: jdouble,
) {
    with_engine(&mut env, |engine| engine.seek_absolute(seconds));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeTimePos(
    mut env: JNIEnv,
    _class: JClass,
) -> jdouble {
    with_engine(&mut env, |engine| engine.time_pos().map(|pos| pos.unwrap_or(0.0)))
        .unwrap_or(0.0)
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeDuration(
    mut env: JNIEnv,
    _class: JClass,
) -> jdouble {
    with_engine(&mut env, |engine| {
        engine.duration().map(|duration| duration.unwrap_or(0.0))
    })
    .unwrap_or(0.0)
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetVolume(
    mut env: JNIEnv,
    _class: JClass,
    volume: jint,
) {
    with_engine(&mut env, |engine| engine.set_volume(volume as i64));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetMute(
    mut env: JNIEnv,
    _class: JClass,
    mute: jboolean,
) {
    with_engine(&mut env, |engine| engine.set_mute(mute == JNI_TRUE));
}

#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetSpeed(
    mut env: JNIEnv,
    _class: JClass,
    speed: jdouble,
) {
    with_engine(&mut env, |engine| engine.set_speed(speed));
}

/// Poll libmpv and return the number of events forwarded to the callback.
///
/// `callback` is a Kotlin object implementing `MpvEvents` with
/// `onEvent(int type, long arg)`. It is invoked synchronously on this thread.
/// The receiver always returns to the global slot, even when the callback
/// fails, so events are never lost to a later poll.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativePollEvents(
    mut env: JNIEnv,
    _class: JClass,
    callback: JObject,
) -> jint {
    // Ask libmpv for fresh events first so this call also sees new ones.
    // If polling failed (engine not initialized yet, destroyed, ...), swallow
    // the Java exception here: the pump calls this every 200 ms and the player
    // should simply stay idle instead of spamming exception traces.
    if with_engine(&mut env, |engine| engine.poll_events()).is_none() {
        let _ = env.exception_clear();
        return 0;
    }

    let rx = match lock(&mut env, receiver()) {
        Some(mut guard) => guard.take(),
        None => return 0,
    };
    let Some(mut rx) = rx else {
        return 0;
    };

    let mut count = 0i32;
    let mut aborted = false;
    while !aborted {
        let event = match rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
        };
        let (kind, arg) = match event {
            Event::EndFile(reason) => (EV_END_FILE, reason),
            Event::FileLoaded => (EV_FILE_LOADED, 0),
            Event::IdleActive => (EV_IDLE_ACTIVE, 0),
            Event::Tick => (EV_TICK, 0),
            Event::Unknown(id) => (EV_UNKNOWN, id as i64),
        };
        let delivered = env
            .call_method(
                &callback,
                "onEvent",
                "(IJ)V",
                &[JValue::Int(kind), JValue::Long(arg)],
            )
            .map(|_| ())
            .map_err(|e| {
                env.throw_new(EXC, format!("event callback failed: {e}")).ok();
            })
            .is_ok();
        if !delivered {
            aborted = true;
            break;
        }
        count += 1;
    }

    // Put it back so the next poll continues where this one stopped.
    if let Ok(mut guard) = receiver().lock() {
        *guard = Some(rx);
    }
    count
}

/// Destroy the engine and release libmpv.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeDestroy(
    mut env: JNIEnv,
    _class: JClass,
) {
    // Detach the surface first so mpv never dereferences a deleted ref.
    detach_surface(&mut env);
    match lock(&mut env, slot()) {
        Some(mut guard) => *guard = None,
        None => {}
    }
}

/// Hand the Surface (as a JNI global reference) to mpv's `wid`.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeAttachSurface(
    mut env: JNIEnv,
    _class: JClass,
    surface: JObject,
) {
    let global = match env.new_global_ref(&surface) {
        Ok(g) => g,
        Err(e) => {
            let _ = env.throw_new(EXC, &format!("NewGlobalRef failed: {e}"));
            return;
        }
    };
    let wid = global.as_raw() as i64;
    let _ = with_engine(&mut env, |e| e.set_wid(wid));
    // Replace the stored reference: mpv now points at the new global ref,
    // so the old one (if any) can be released.
    match lock(&mut env, surface_ref()) {
        Some(mut guard) => {
            let prev = guard.replace(global);
            if let Some(prev) = prev {
                drop(prev);
            }
        }
        None => {}
    }
}

/// Release the attached surface: clear `wid` and drop the global reference.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeDetachSurface(
    mut env: JNIEnv,
    _class: JClass,
) {
    detach_surface(&mut env);
}

/// Set an mpv property (string), e.g. switching `vo` at runtime.
#[no_mangle]
pub extern "system" fn Java_com_alma_ramp_player_MpvJni_nativeSetProperty(
    mut env: JNIEnv,
    _class: JClass,
    name: JString,
    value: JString,
) {
    let name = match env.get_string(&name) {
        Ok(s) => String::from(s),
        Err(e) => {
            let _ = env.throw_new(EXC, &format!("expected a java.lang.String: {e}"));
            return;
        }
    };
    let value = match env.get_string(&value) {
        Ok(s) => String::from(s),
        Err(e) => {
            let _ = env.throw_new(EXC, &format!("expected a java.lang.String: {e}"));
            return;
        }
    };
    let _ = with_engine(&mut env, |e| e.set_property_string(&name, &value));
}

fn detach_surface(env: &mut JNIEnv) {
    let _ = with_engine(env, |e| e.set_wid(0));
    let mut to_delete = None;
    if let Ok(mut guard) = surface_ref().lock() {
        to_delete = guard.take();
    }
    if let Some(prev) = to_delete {
        drop(prev);
    }
}
