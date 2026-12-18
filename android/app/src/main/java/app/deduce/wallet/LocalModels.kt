package app.deduce.wallet

import android.app.DownloadManager
import android.content.Context
import android.content.SharedPreferences
import android.net.Uri
import android.os.StatFs
import java.io.File
import java.security.MessageDigest

/** A model the wallet can download to split questions on the phone. */
data class LocalModelSpec(
    val name: String,
    val file: String,
    val url: String,
    val bytes: Long,
    val sha256: String,
    /** Context the planner and stitcher run with. */
    val nCtx: UInt,
)

/**
 * Gemma 3 4B, Q4_K_M, from ggml-org's GGUF build (pinned revision). In the
 * leak tests (deduce-core tests/model.rs) it split 4 of 5 fixtures cleanly;
 * Gemma 3 1B leaked in 4 of 5, so it is not offered.
 */
val GEMMA3_4B = LocalModelSpec(
    name = "Gemma 3 4B",
    file = "gemma-3-4b-it-Q4_K_M.gguf",
    url = "https://huggingface.co/ggml-org/gemma-3-4b-it-GGUF/resolve/d0976223747697cb51e056d85c532013931fe52e/gemma-3-4b-it-Q4_K_M.gguf",
    bytes = 2_489_757_856L,
    sha256 = "882e8d2db44dc554fb0ea5077cb7e4bc49e7342a1f0da57901c0802ea21a0863",
    nCtx = 4096u,
)

/** Where the on-phone model is. */
sealed interface LocalState {
    /** This build has no model runtime. */
    data object Unsupported : LocalState
    data object Absent : LocalState
    /** [waiting] says why it is paused (e.g. waiting for Wi-Fi), if it is. */
    data class Downloading(val done: Long, val total: Long, val waiting: String?) : LocalState
    data object Verifying : LocalState
    data object Loading : LocalState
    data object Ready : LocalState
    data class Failed(val message: String) : LocalState
}

/** "2.5 GB" */
fun gb(bytes: Long): String = "%.1f GB".format(bytes / 1e9)

/**
 * Downloads the model with Android's DownloadManager, which keeps going
 * when the app is closed, waits for Wi-Fi when asked to, and picks up
 * where it stopped after the network drops. The file lands in the app's
 * own external files folder (removed on uninstall) and is checked against
 * its SHA-256 before use.
 */
class ModelDownloads(private val ctx: Context, private val prefs: SharedPreferences, val spec: LocalModelSpec) {
    private val dm = ctx.getSystemService(Context.DOWNLOAD_SERVICE) as DownloadManager
    private val dir: File? get() = ctx.getExternalFilesDir("models")
    val file: File? get() = dir?.resolve(spec.file)
    private val part: File? get() = dir?.resolve(spec.file + ".part")

    private var id: Long
        get() = prefs.getLong("model_download_id", -1L)
        set(v) { prefs.edit().putLong("model_download_id", v).apply() }

    val installed: Boolean get() = file?.let { it.exists() && it.length() == spec.bytes } ?: false

    /** Bytes free where the model goes. */
    fun freeBytes(): Long = dir?.let { StatFs(it.path).availableBytes } ?: 0L

    /** Start (or keep) the download. Returns an error to show, or null. */
    fun start(wifiOnly: Boolean): String? {
        val d = dir ?: return "No storage for the model on this phone"
        if (id >= 0 && status() != null) return null
        val have = part?.takeIf { it.exists() }?.length() ?: 0L
        if (freeBytes() + have < spec.bytes + 300_000_000L) {
            return "Needs ${gb(spec.bytes)} free; this phone has ${gb(freeBytes())}"
        }
        part?.delete()
        val req = DownloadManager.Request(Uri.parse(spec.url))
            .setTitle("${spec.name} for Deduce")
            .setDescription("On-phone model for private questions (${gb(spec.bytes)})")
            .setDestinationUri(Uri.fromFile(d.resolve(spec.file + ".part")))
            .setAllowedOverMetered(!wifiOnly)
            .setAllowedOverRoaming(false)
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE)
        id = dm.enqueue(req)
        return null
    }

    data class Status(val state: Int, val done: Long, val total: Long, val reason: Int)

    fun status(): Status? {
        if (id < 0) return null
        dm.query(DownloadManager.Query().setFilterById(id)).use { c ->
            if (!c.moveToFirst()) return null
            fun col(n: String) = c.getColumnIndexOrThrow(n)
            return Status(
                c.getInt(col(DownloadManager.COLUMN_STATUS)),
                c.getLong(col(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR)),
                c.getLong(col(DownloadManager.COLUMN_TOTAL_SIZE_BYTES)).takeIf { it > 0 } ?: spec.bytes,
                c.getInt(col(DownloadManager.COLUMN_REASON)),
            )
        }
    }

    /** The current state, from the file on disk and the download in progress. */
    fun state(): LocalState {
        if (installed) return LocalState.Ready
        val s = status() ?: return LocalState.Absent
        return when (s.state) {
            DownloadManager.STATUS_SUCCESSFUL -> LocalState.Verifying
            DownloadManager.STATUS_FAILED -> LocalState.Failed("Download failed (${failure(s.reason)})")
            DownloadManager.STATUS_PAUSED -> LocalState.Downloading(s.done, s.total, paused(s.reason))
            else -> LocalState.Downloading(s.done, s.total, null)
        }
    }

    /** Check a finished download and move it into place. Slow: run off the main thread. */
    fun verify(): LocalState {
        val p = part ?: return LocalState.Failed("No storage for the model")
        val f = file ?: return LocalState.Failed("No storage for the model")
        if (!p.exists() || p.length() != spec.bytes) {
            forget(deleteFile = true)
            return LocalState.Failed("Download was ${gb(p.length())}, expected ${gb(spec.bytes)}")
        }
        val md = MessageDigest.getInstance("SHA-256")
        p.inputStream().use { input ->
            val buf = ByteArray(1 shl 20)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
        }
        val hex = md.digest().joinToString("") { "%02x".format(it) }
        if (hex != spec.sha256) {
            forget(deleteFile = true)
            return LocalState.Failed("Downloaded file did not match its checksum; deleted it")
        }
        if (!p.renameTo(f)) return LocalState.Failed("Could not move the model into place")
        forget(deleteFile = false)
        return LocalState.Ready
    }

    /** Stop the download and drop what it fetched. */
    fun cancel() = forget(deleteFile = true)

    /** Delete the model. */
    fun remove() {
        cancel()
        file?.delete()
    }

    private fun forget(deleteFile: Boolean) {
        if (id >= 0) {
            // Also deletes the .part file, which is already renamed once verified.
            dm.remove(id)
            id = -1L
        }
        if (deleteFile) part?.delete()
    }

    private fun paused(reason: Int) = when (reason) {
        DownloadManager.PAUSED_QUEUED_FOR_WIFI -> "Waiting for Wi-Fi"
        DownloadManager.PAUSED_WAITING_FOR_NETWORK -> "Waiting for a network"
        DownloadManager.PAUSED_WAITING_TO_RETRY -> "Connection dropped; will resume"
        else -> "Paused"
    }

    private fun failure(reason: Int) = when (reason) {
        DownloadManager.ERROR_INSUFFICIENT_SPACE -> "not enough space"
        DownloadManager.ERROR_CANNOT_RESUME -> "could not resume"
        DownloadManager.ERROR_HTTP_DATA_ERROR -> "network error"
        else -> "code $reason"
    }
}
