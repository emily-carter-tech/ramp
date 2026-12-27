package com.alma.ramp.player

import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Surface
import com.alma.ramp.Diagnostics
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ThreadFactory
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * Kotlin facade over [MpvJni]. Owns the single-threaded executor every native
 * call is funneled through, plus the event pump that feeds [listener].
 *
 * Every native call is posted to the same single-thread executor, so the
 * ordering between [initialize], [attachSurface] and [detachSurface] is the
 * call order from the UI thread. On top of that, [attachSurface] refuses to
 * touch libmpv until [initialize] has actually succeeded (a failed init leaves
 * an uninitialized handle behind), and every entry point is safe to call after
 * [release] (the executor is already shut down then, which used to throw
 * RejectedExecutionException on the main thread).
 *
 * Lifecycle (mirrors how the bundled mpv-android ffmpeg build expects a
 * Surface to be delivered):
 *  1. [initialize] — creates the engine and inits libmpv with `vo=null`
 *     (audio only; the media-codec video output cannot pre-init without a
 *     window, and failing init would kill the app).
 *  2. [attachSurface] — hands the Surface's JNI reference to mpv (`wid`),
 *     then switches `vo` to `mediacodec_embed` and `hwdec` to `mediacodec` at
 *     runtime. `vo=mediacodec_embed` only accepts IMGFMT_MEDIACODEC frames,
 *     i.e. it requires hardware decoding to be enabled.
 *  3. [detachSurface] — back to `hwdec=no` / `vo=null`, clears `wid`.
 */
class MpvPlayer private constructor() {

    interface Listener {
        fun onEvent(event: PlayerEvent) {}
        fun onStateChanged(state: PlaybackState) {}
    }

    data class PlaybackState(
        val position: Double,
        val duration: Double,
        val paused: Boolean,
    )

    private val executor = Executors.newSingleThreadExecutor(engineThreadFactory())
    private val mainHandler = Handler(Looper.getMainLooper())
    private val created = AtomicBoolean(false)
    private val initialized = AtomicBoolean(false)
    private val released = AtomicBoolean(false)
    private val voMode = AtomicReference("null")
    private val tickCount = AtomicInteger(0)
    private val failureCount = AtomicInteger(0)

    /** Surface received before engine init finished; touched on the executor only. */
    private var pendingSurface: Surface? = null

    @Volatile
    var listener: Listener? = null

    private val eventSink = object : MpvJni.MpvEvents {
        override fun onEvent(type: Int, arg: Long) {
            val event = when (type) {
                1 -> PlayerEvent.EndFile(arg)
                2 -> PlayerEvent.FileLoaded
                3 -> PlayerEvent.Idle
                4 -> PlayerEvent.Tick
                else -> PlayerEvent.Unknown(arg)
            }
            mainHandler.post { listener?.onEvent(event) }
        }
    }

    /** Create + initialise the engine. Safe before any Surface exists. */
    fun initialize(options: Map<String, String> = defaultOptions()) {
        if (released.get()) return
        if (!created.compareAndSet(false, true)) return
        submit {
            try {
                Diagnostics.stage("nativeCreate")
                MpvJni.nativeCreate()
                Diagnostics.stage("nativeCreate ok")
                Diagnostics.stage("nativeInit")
                MpvJni.nativeInit(options)
                initialized.set(true)
                Diagnostics.stage("nativeInit ok")
                pendingSurface?.let { surface ->
                    pendingSurface = null
                    attachSurfaceOnEngineThread(surface)
                }
            } catch (t: Throwable) {
                initialized.set(false)
                Diagnostics.stage("engine init FAILED: $t")
                Log.e(TAG, "engine init failed", t)
            }
        }
        startPump()
    }

    /** Attach a [Surface] and switch the video output to `mediacodec_embed`. */
    fun attachSurface(surface: Surface) {
        submit {
            if (!initialized.get()) {
                pendingSurface = surface
                Diagnostics.stage("attachSurface deferred (engine not initialized)")
                return@submit
            }
            attachSurfaceOnEngineThread(surface)
        }
    }

    private fun attachSurfaceOnEngineThread(surface: Surface) {
        try {
            Diagnostics.stage("nativeAttachSurface")
            MpvJni.nativeAttachSurface(surface)
            Diagnostics.stage("nativeAttachSurface ok")
            if (voMode.get() != "embed") {
                // `vo` / `hwdec` are options with UPDATE_VO / UPDATE_HWDEC, so
                // they are valid runtime properties. The VO is created during
                // this property write, using the `wid` set above.
                Diagnostics.stage("setProperty vo=mediacodec_embed")
                MpvJni.nativeSetProperty("vo", "mediacodec_embed")
                Diagnostics.stage("vo=mediacodec_embed ok")
                Diagnostics.stage("setProperty hwdec=mediacodec")
                MpvJni.nativeSetProperty("hwdec", "mediacodec")
                Diagnostics.stage("hwdec=mediacodec ok")
                voMode.set("embed")
            }
        } catch (t: Throwable) {
            Diagnostics.stage("attachSurface FAILED: $t")
            Log.e(TAG, "attachSurface failed", t)
        }
    }

    /** Drop the surface and fall back to audio-only output. */
    fun detachSurface() {
        submit {
            try {
                pendingSurface = null
                if (initialized.get() && voMode.compareAndSet("embed", "null")) {
                    // Tear the VO down before releasing the global surface ref.
                    try {
                        MpvJni.nativeSetProperty("hwdec", "no")
                        MpvJni.nativeSetProperty("vo", "null")
                    } catch (t: Throwable) {
                        Diagnostics.stage("detach vo/hwdec FAILED: $t")
                    }
                }
                MpvJni.nativeDetachSurface()
                voMode.set("null")
            } catch (t: Throwable) {
                Log.e(TAG, "detachSurface failed", t)
            }
        }
    }

    fun load(path: String) {
        submit { MpvJni.nativeLoad(path) }
    }

    fun setPause(pause: Boolean) {
        submit { MpvJni.nativeSetPause(pause) }
    }

    fun togglePause() {
        submit { MpvJni.nativeSetPause(!MpvJni.nativeIsPaused()) }
    }

    fun seek(deltaSeconds: Double) {
        submit { MpvJni.nativeSeek(deltaSeconds) }
    }

    fun seekTo(positionSeconds: Double) {
        submit { MpvJni.nativeSeekAbsolute(positionSeconds) }
    }

    fun setVolume(volume: Int) {
        submit { MpvJni.nativeSetVolume(volume.coerceIn(0, 100)) }
    }

    fun setMute(mute: Boolean) {
        submit { MpvJni.nativeSetMute(mute) }
    }

    fun setSpeed(speed: Double) {
        submit { MpvJni.nativeSetSpeed(speed) }
    }

    /**
     * Tear everything down. [onReleased] runs on the main thread after the
     * native engine has been destroyed on the engine thread (or immediately if
     * there is nothing to destroy).
     */
    fun release(onReleased: (() -> Unit)? = null) {
        if (!released.compareAndSet(false, true)) {
            onReleased?.let { mainHandler.post(it) }
            return
        }
        listener = null
        mainHandler.removeCallbacksAndMessages(null)
        try {
            executor.execute {
                try {
                    if (created.get()) MpvJni.nativeDestroy()
                } catch (t: Throwable) {
                    Log.w(TAG, "destroy failed", t)
                } finally {
                    onReleased?.let { mainHandler.post(it) }
                }
            }
        } catch (_: RejectedExecutionException) {
            onReleased?.let { mainHandler.post(it) }
        }
        executor.shutdown()
        synchronized(Companion) {
            if (instance === this) instance = null
        }
    }

    /**
     * Post a native task to the engine thread. Silently drops the task once the
     * player has been released (the executor is shut down then).
     */
    private fun submit(task: () -> Unit) {
        if (released.get()) return
        try {
            executor.execute {
                try {
                    task()
                } catch (t: Throwable) {
                    Log.w(TAG, "engine task failed", t)
                }
            }
        } catch (_: RejectedExecutionException) {
            // Released concurrently; nothing to do.
        }
    }

    private fun startPump() {
        submit(object : Runnable {
            override fun run() {
                if (released.get()) return
                try {
                    MpvJni.nativePollEvents(eventSink)
                    val pos = MpvJni.nativeTimePos()
                    val dur = MpvJni.nativeDuration()
                    val paused = MpvJni.nativeIsPaused()
                    if (tickCount.incrementAndGet() <= 5) {
                        Diagnostics.stage("pump tick ok pos=$pos dur=$dur paused=$paused")
                    }
                    mainHandler.post {
                        listener?.onStateChanged(PlaybackState(pos, dur, paused))
                    }
                } catch (t: Throwable) {
                    // Do not spam the stages log at 5 Hz if the engine is not
                    // initialized yet.
                    if (failureCount.incrementAndGet() <= 5) {
                        Diagnostics.stage("pump tick FAILED: $t")
                        Log.w(TAG, "pump tick failed", t)
                    }
                }
                if (!released.get()) {
                    mainHandler.postDelayed({ submit(this) }, POLL_INTERVAL_MS)
                }
            }
        })
    }

    /** Executor thread that never kills the process on an uncaught exception. */
    private fun engineThreadFactory(): ThreadFactory {
        return ThreadFactory { r ->
            Thread(r, "mpv-engine").apply {
                priority = Thread.NORM_PRIORITY + 1
                uncaughtExceptionHandler = Thread.UncaughtExceptionHandler { t, e ->
                    Log.e(TAG, "engine thread died: ${t.name}", e)
                }
            }
        }
    }

    companion object {
        private const val TAG = "MpvPlayer"
        private const val POLL_INTERVAL_MS = 200L

        /**
         * Boot options: audio-only (`vo=null`, `hwdec=no`). The media-codec
         * video output and hardware decoding are enabled at runtime in
         * [attachSurface] once a real window exists — `mediacodec_embed` needs
         * a Surface during preinit and only accepts MediaCodec hardware frames.
         */
        fun defaultOptions(): Map<String, String> = mapOf(
            "vo" to "null",
            "ao" to "audiotrack,opensles",
            "hwdec" to "no",
            "keep-open" to "yes",
            "idle" to "yes",
            "input-default-bindings" to "no",
            "osc" to "no",
        )

        @Volatile private var instance: MpvPlayer? = null

        fun get(): MpvPlayer = synchronized(this) {
            instance ?: MpvPlayer().also { instance = it }
        }

        /** The live player, or null if none has been created / it was released. */
        fun current(): MpvPlayer? = instance
    }
}

/** Events surfaced from the engine. */
sealed class PlayerEvent {
    /** Playback of the current file ended; [reason] is an mpv end-file reason. */
    data class EndFile(val reason: Long) : PlayerEvent()
    object FileLoaded : PlayerEvent()
    object Idle : PlayerEvent()
    object Tick : PlayerEvent()
    data class Unknown(val id: Long) : PlayerEvent()

    companion object {
        // mpv_end_file_reason values (libmpv client.h)
        const val REASON_EOF = 0L
        const val REASON_STOP = 2L
        const val REASON_QUIT = 3L
        const val REASON_ERROR = 4L
        const val REASON_REDIRECT = 5L
    }
}
