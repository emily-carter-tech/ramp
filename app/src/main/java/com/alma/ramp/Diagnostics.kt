package com.alma.ramp

import android.app.Application
import android.util.Log
import com.alma.ramp.player.MpvJni
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Startup-stage logging + crash capture.
 *
 * Every boot stage is appended to `filesDir/stages.log`; uncaught exceptions
 * are written to `filesDir/crash.log` before the process dies. MainActivity
 * surfaces the previous run's crash (if any) on launch so crashes can be
 * reported without adb.
 *
 * Notes on thread-safety: `stage()` is called from the main thread, the
 * mpv engine thread and JNI callbacks. SimpleDateFormat is NOT thread-safe
 * (concurrent formatting throws ArrayIndexOutOfBoundsException /
 * NumberFormatException), so both the formatter and the file append are
 * guarded by a lock.
 */
object Diagnostics {
    const val TAG = "RAMP-DIAG"
    private const val STAGES = "stages.log"
    private const val CRASH = "crash.log"

    @Volatile var app: Application? = null
    @Volatile var lastCrash: String? = null
    private val started = System.currentTimeMillis()
    private val lock = Any()
    private val fmt = SimpleDateFormat("HH:mm:ss.SSS", Locale.US)

    /** Start a new process session: drop the previous stages log, keep the crash log. */
    fun beginSession() {
        val ctx = app ?: return
        synchronized(lock) {
            try {
                File(ctx.filesDir, STAGES).writeText("")
            } catch (e: Exception) {
                Log.w(TAG, "stage truncate failed", e)
            }
        }
    }

    fun stage(msg: String) {
        val now = System.currentTimeMillis()
        val line = synchronized(lock) {
            "[${fmt.format(Date(now))} +${now - started}ms] $msg"
        }
        Log.i(TAG, line)
        val ctx = app ?: return
        synchronized(lock) {
            try {
                File(ctx.filesDir, STAGES).appendText(line + "\n")
            } catch (e: Exception) {
                Log.w(TAG, "stage write failed", e)
            }
        }
    }

    fun readStages(): String {
        val ctx = app ?: return ""
        return try {
            synchronized(lock) { File(ctx.filesDir, STAGES).readText() }.takeLast(6000)
        } catch (e: Exception) {
            ""
        }
    }

    fun readCrash(): String {
        val ctx = app ?: return ""
        return try {
            synchronized(lock) { File(ctx.filesDir, CRASH).readText() }.takeLast(6000)
        } catch (e: Exception) {
            ""
        }
    }

    fun clearCrash() {
        val ctx = app ?: return
        synchronized(lock) {
            try {
                File(ctx.filesDir, CRASH).writeText("")
            } catch (_: Exception) {
            }
        }
    }

    fun install() {
        Thread.setDefaultUncaughtExceptionHandler { t, e ->
            val trace = Log.getStackTraceString(e)
            Log.e(TAG, "uncaught on ${t.name}", e)
            lastCrash = trace
            val ctx = app
            if (ctx != null) {
                try {
                    synchronized(lock) {
                        File(ctx.filesDir, CRASH).appendText(
                            "=== ${fmt.format(Date())} thread=${t.name} ===\n$trace\n\n",
                        )
                    }
                } catch (_: Exception) {
                }
            }
            // Die normally so the system shows the crash dialog too.
            android.os.Process.killProcess(android.os.Process.myPid())
            System.exit(10)
        }
    }
}

class RampApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Diagnostics.app = this
        Diagnostics.beginSession()
        Diagnostics.install()
        Diagnostics.stage("app.onCreate")
        // Load the native libraries early (this also runs JNI_OnLoad, which
        // registers the JavaVM with FFmpeg/mpv) and hand the Android
        // application context to FFmpeg so that content:// URIs can be opened
        // as a fallback path. A failure here must not crash the UI: it is
        // recorded and shown by MainActivity's diagnostics dialog.
        try {
            val rc = MpvJni.nativeSetAppContext(applicationContext)
            Diagnostics.stage("nativeSetAppContext rc=$rc")
        } catch (t: Throwable) {
            Diagnostics.stage("nativeSetAppContext FAILED: $t")
        }
    }
}
