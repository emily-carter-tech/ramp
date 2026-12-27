package com.alma.ramp.player

import android.content.Context
import android.view.Surface
import com.alma.ramp.Diagnostics

/**
 * JNI boundary to the Rust engine (`libramp_jni.so`).
 *
 * All methods are synchronous and must be called from a thread that is allowed
 * to block briefly; the UI layer wraps them in coroutines.
 */
object MpvJni {
    init {
        // libmpv and its ffmpeg dependencies are loaded first so the Rust
        // library, which links against them, resolves every symbol.
        // libavcodec MUST be loaded before libramp_jni: loading the latter
        // runs its JNI_OnLoad, which calls av_jni_set_java_vm().
        val libs = arrayOf(
            "c++_shared", "avutil", "avcodec", "avformat", "avfilter", "avdevice",
            "swresample", "swscale", "mpv", "ramp_jni",
        )
        for (lib in libs) {
            Diagnostics.stage("loadLibrary($lib)")
            System.loadLibrary(lib)
            Diagnostics.stage("loadLibrary($lib) ok")
        }
    }

    @JvmStatic external fun nativeCreate()
    @JvmStatic external fun nativeInit(options: Map<String, String>)
    @JvmStatic external fun nativeLoad(path: String)

    /**
     * Register the Android application context with FFmpeg's JNI bridge
     * (av_jni_set_android_app_ctx) so the `content://` protocol handler can use
     * ContentResolver.openFileDescriptor. Returns 0 on success, negative on
     * failure.
     */
    @JvmStatic external fun nativeSetAppContext(context: Context): Int

    @JvmStatic external fun nativeSetPause(pause: Boolean)
    @JvmStatic external fun nativeIsPaused(): Boolean
    @JvmStatic external fun nativeSeek(seconds: Double)
    @JvmStatic external fun nativeSeekAbsolute(seconds: Double)
    @JvmStatic external fun nativeTimePos(): Double
    @JvmStatic external fun nativeDuration(): Double
    @JvmStatic external fun nativeSetVolume(volume: Int)
    @JvmStatic external fun nativeSetMute(mute: Boolean)
    @JvmStatic external fun nativeSetSpeed(speed: Double)
    @JvmStatic external fun nativePollEvents(callback: MpvEvents): Int
    @JvmStatic external fun nativeDestroy()
    @JvmStatic external fun nativeAttachSurface(surface: Surface)
    @JvmStatic external fun nativeDetachSurface()
    @JvmStatic external fun nativeSetProperty(name: String, value: String)

    /** Receives engine events; invoked on whichever thread calls [nativePollEvents]. */
    interface MpvEvents {
        fun onEvent(type: Int, arg: Long)
    }
}
