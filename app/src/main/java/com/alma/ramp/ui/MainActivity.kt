package com.alma.ramp.ui

import android.content.Intent
import android.content.pm.ActivityInfo
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.view.SurfaceView
import android.widget.ImageButton
import android.widget.SeekBar
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.alma.ramp.Diagnostics
import com.alma.ramp.R
import com.alma.ramp.player.MpvPlayer
import com.alma.ramp.player.PlayerEvent
import com.google.android.material.button.MaterialButton
import java.util.Locale

/**
 * Single-activity player. Picks a file via SAF, hands it to [MpvPlayer], and
 * renders into the [SurfaceView] declared in `activity_main.xml`.
 */
class MainActivity : AppCompatActivity(), MpvPlayer.Listener {

    private lateinit var surfaceView: SurfaceView
    private lateinit var titleView: TextView
    private lateinit var timeView: TextView
    private lateinit var seekBar: SeekBar
    private lateinit var playPauseButton: ImageButton

    private val diagHandler = Handler(Looper.getMainLooper())
    private var userSeeking = false
    private var surfaceReady = false
    private var pendingUri: Uri? = null

    /**
     * ParcelFileDescriptor currently backing `fd://<fd>` playback. It must stay
     * open while mpv reads from that fd (mpv's fd:// does not take ownership),
     * so it is only closed on the next `open()` (after a grace period) or in
     * [onDestroy].
     */
    private var currentPfd: ParcelFileDescriptor? = null
    private val retiredPfds = ArrayList<ParcelFileDescriptor>()

    private val closeRetired = Runnable {
        for (p in retiredPfds) {
            try {
                p.close()
            } catch (_: Exception) {
            }
        }
        retiredPfds.clear()
    }

    private val picker =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) open(uri)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Diagnostics.stage("MainActivity.onCreate begin")
        setContentView(R.layout.activity_main)
        Diagnostics.stage("setContentView ok")
        surfaceView = findViewById(R.id.surface)
        titleView = findViewById(R.id.title)
        timeView = findViewById(R.id.time)
        seekBar = findViewById(R.id.seek_bar)
        playPauseButton = findViewById(R.id.play_pause)

        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        MpvPlayer.get().listener = this
        MpvPlayer.get().initialize()

        surfaceView.holder.addCallback(object : android.view.SurfaceHolder.Callback {
            override fun surfaceCreated(holder: android.view.SurfaceHolder) {
                Diagnostics.stage("surfaceCreated")
                surfaceReady = true
                MpvPlayer.get().attachSurface(holder.surface)
                pendingUri?.let { open(it) }
            }

            override fun surfaceChanged(
                holder: android.view.SurfaceHolder,
                format: Int,
                width: Int,
                height: Int,
            ) = Unit

            override fun surfaceDestroyed(holder: android.view.SurfaceHolder) {
                Diagnostics.stage("surfaceDestroyed")
                surfaceReady = false
                MpvPlayer.current()?.detachSurface()
            }
        })

        findViewById<MaterialButton>(R.id.open_file).setOnClickListener {
            picker.launch(arrayOf("video/*", "audio/*"))
        }
        playPauseButton.setOnClickListener { MpvPlayer.current()?.togglePause() }
        findViewById<ImageButton>(R.id.rewind).setOnClickListener { MpvPlayer.current()?.seek(-10.0) }
        findViewById<ImageButton>(R.id.forward).setOnClickListener { MpvPlayer.current()?.seek(10.0) }

        seekBar.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(seekBar: SeekBar, progress: Int, fromUser: Boolean) {
                if (fromUser) timeView.text = formatTime(progress.toDouble())
            }

            override fun onStartTrackingTouch(seekBar: SeekBar) {
                userSeeking = true
            }

            override fun onStopTrackingTouch(seekBar: SeekBar) {
                userSeeking = false
                MpvPlayer.current()?.seekTo(seekBar.progress.toDouble())
            }
        })

        // Handle a video/audio shared to RAMP via ACTION_VIEW (content:// or file://).
        intent?.data?.let { uri ->
            Diagnostics.stage("VIEW intent: ${uri.scheme}")
            open(uri)
        }

        Diagnostics.stage("MainActivity.onCreate done")
        showDiagnosticsIfAny()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        intent.data?.let { uri ->
            Diagnostics.stage("onNewIntent VIEW: ${uri.scheme}")
            open(uri)
        }
    }

    /** Diagnostic build: surface the previous run's crash (if any) for reporting. */
    private fun showDiagnosticsIfAny() {
        diagHandler.postDelayed({
            if (isFinishing || isDestroyed) return@postDelayed
            val crash = Diagnostics.readCrash()
            // Only interrupt the user when the previous run actually crashed;
            // a clean launch should not pop a dialog over the player.
            if (crash.isBlank()) return@postDelayed
            val stages = Diagnostics.readStages()
            val msg = buildString {
                append("=== 上次崩溃堆栈 ===\n").append(crash).append("\n\n")
                if (stages.isNotBlank()) {
                    append("=== 本次启动步骤 ===\n").append(stages)
                }
            }
            Diagnostics.clearCrash()
            AlertDialog.Builder(this)
                .setTitle("诊断信息")
                .setMessage(msg)
                .setPositiveButton("关闭", null)
                .show()
        }, 800)
    }

    private fun open(uri: Uri) {
        if (!surfaceReady) {
            pendingUri = uri
            return
        }
        pendingUri = null
        runCatching {
            contentResolver.takePersistableUriPermission(
                uri,
                Intent.FLAG_GRANT_READ_URI_PERMISSION,
            )
        }
        val path = resolvePlayablePath(uri)
        Diagnostics.stage("open path=${path.take(64)}")
        titleView.text = displayName(uri)
        seekBar.max = 0
        seekBar.progress = 0
        timeView.text = "00:00 / 00:00"
        playPauseButton.setImageResource(R.drawable.ic_pause)
        MpvPlayer.current()?.load(path)
    }

    /**
     * Turn a picked/shared [Uri] into something libmpv can open:
     *  - `content://`: open a read-only ParcelFileDescriptor and pass
     *    `fd://<fd>` (mpv's own `fd://` stream reads from the fd without
     *    closing it, so the descriptor is kept alive in [currentPfd]). If the
     *    provider cannot give an fd, fall back to the raw `content://` URI —
     *    FFmpeg's android_content protocol handles it via the JavaVM +
     *    application context registered by the JNI bridge.
     *  - `file://`: use the plain filesystem path.
     *  - anything else (plain paths, network URLs): pass through unchanged.
     */
    private fun resolvePlayablePath(uri: Uri): String {
        val scheme = uri.scheme?.lowercase(Locale.US)
        return when (scheme) {
            null -> uri.toString()
            "file" -> uri.path ?: uri.toString()
            "content" -> openContentFd(uri) ?: uri.toString()
            else -> uri.toString()
        }
    }

    private fun openContentFd(uri: Uri): String? {
        val pfd = try {
            contentResolver.openFileDescriptor(uri, "r")
        } catch (t: Throwable) {
            Diagnostics.stage("openFileDescriptor failed: $t")
            null
        } ?: return null

        val old = currentPfd
        currentPfd = pfd
        if (old != null) retirePfd(old)
        Diagnostics.stage("content fd=${pfd.fd}")
        return "fd://${pfd.fd}"
    }

    /**
     * Keep a replaced descriptor open for a few seconds: mpv needs a moment to
     * close the old stream after `loadfile` before the fd can safely be closed.
     */
    private fun retirePfd(pfd: ParcelFileDescriptor) {
        retiredPfds.add(pfd)
        diagHandler.removeCallbacks(closeRetired)
        diagHandler.postDelayed(closeRetired, FD_RETIRE_MS)
    }

    private fun closeMediaFds() {
        diagHandler.removeCallbacks(closeRetired)
        try {
            currentPfd?.close()
        } catch (_: Exception) {
        }
        currentPfd = null
        closeRetired.run()
    }

    override fun onStateChanged(state: MpvPlayer.PlaybackState) {
        if (state.duration > 0) {
            seekBar.max = state.duration.toInt()
            if (!userSeeking) seekBar.progress = state.position.toInt()
            timeView.text = "${formatTime(state.position)} / ${formatTime(state.duration)}"
        }
        playPauseButton.setImageResource(
            if (state.paused) R.drawable.ic_play else R.drawable.ic_pause,
        )
    }

    override fun onEvent(event: PlayerEvent) {
        when (event) {
            is PlayerEvent.EndFile -> if (event.reason == PlayerEvent.REASON_ERROR) {
                titleView.text = getString(R.string.playback_failed)
            }
            else -> Unit
        }
    }

    override fun onDestroy() {
        diagHandler.removeCallbacksAndMessages(null)
        var closed = false
        val closeOnce = {
            if (!closed) {
                closed = true
                Diagnostics.stage("MainActivity.onDestroy close fds")
                closeMediaFds()
            }
        }
        val player = MpvPlayer.current()
        if (player != null) {
            // Let the engine destroy libmpv before the fds are closed; fall
            // back to closing after a short delay if the callback never fires.
            player.release { closeOnce() }
            diagHandler.postDelayed({ closeOnce() }, 1500L)
        } else {
            closeOnce()
        }
        super.onDestroy()
    }

    private fun displayName(uri: Uri): String {
        var name = uri.lastPathSegment ?: "media"
        try {
            contentResolver.query(uri, null, null, null, null)?.use { c ->
                val idx = c.getColumnIndex(android.provider.OpenableColumns.DISPLAY_NAME)
                if (idx >= 0 && c.moveToFirst()) name = c.getString(idx)
            }
        } catch (t: Throwable) {
            Diagnostics.stage("displayName query failed: $t")
        }
        return name
    }

    private fun formatTime(seconds: Double): String {
        val total = seconds.toInt().coerceAtLeast(0)
        val h = total / 3600
        val m = (total % 3600) / 60
        val s = total % 60
        return if (h > 0) String.format(Locale.US, "%d:%02d:%02d", h, m, s)
        else String.format(Locale.US, "%02d:%02d", m, s)
    }

    companion object {
        private const val FD_RETIRE_MS = 5000L
    }
}
