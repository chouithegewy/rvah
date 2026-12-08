package com.rvah.tor
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.*
import android.os.storage.StorageManager
import android.provider.OpenableColumns
import android.system.ErrnoException
import android.system.OsConstants
import org.json.JSONObject
import java.io.FileNotFoundException

class StreamProvider : ContentProvider() {
    companion object { const val PERMISSION = "com.rvah.tor.permission.STREAM" }
    override fun onCreate() = true
    private fun app() = requireNotNull(context)
    private fun service() { app().startForegroundService(Intent(app(), TorService::class.java)) }
    override fun getType(uri: Uri): String { StreamUri.parse(uri.toString()); return "video/*" }
    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        // URI grants authorize file reads only. ContentProvider.call has no automatic read-permission check.
        app().enforceCallingOrSelfPermission(PERMISSION, "Stream control requires the companion signature")
        val core = Core.get(app())
        val json = when (method) {
            "prepare" -> { service(); core.prepareJson(arg ?: "{}") }
            "status" -> core.statusJson(arg.orEmpty())
            "stop" -> { core.stop(arg.orEmpty()); "{}" }
            "list" -> core.listJson()
            // Keeps Tor running for ten minutes although no stream is active; the answer is Tor's status.
            "warm" -> { service(); Warm.hold(android.os.SystemClock.elapsedRealtime()); core.torStatusJson() }
            else -> throw IllegalArgumentException("Unknown control method")
        }
        return Bundle().apply { putString("json", json) }
    }
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor {
        val parsed = StreamUri.parse(uri.toString())
        val status = JSONObject(Core.get(app()).statusJson(parsed.id))
        if (status.has("error")) throw FileNotFoundException("Unknown stream")
        val cols = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        val cursor = MatrixCursor(cols)
        cursor.addRow(cols.map { when (it) {
            OpenableColumns.DISPLAY_NAME -> "stream-video"
            OpenableColumns.SIZE -> if (status.isNull("file_bytes")) null else (status.optLong("file_bytes") - parsed.offset).coerceAtLeast(0)
            else -> null
        } })
        return cursor
    }
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor = openFile(uri, mode, null)
    override fun openFile(uri: Uri, mode: String, signal: CancellationSignal?): ParcelFileDescriptor {
        if (mode != "r") throw FileNotFoundException("Read only")
        val stream = StreamUri.parse(uri.toString())
        service()
        val core = Core.get(app())
        val fileLength = JSONObject(core.statusJson(stream.id)).optLong("file_bytes", -1)
        if (fileLength < 0 || stream.offset > fileLength) throw FileNotFoundException("Stream is not ready")
        val visibleLength = fileLength - stream.offset
        val worker = HandlerThread("stream-reader").apply { start() }
        val currentHandle = java.util.concurrent.atomic.AtomicReference<ULong?>(null)
        val cancelled = java.util.concurrent.atomic.AtomicBoolean(false)
        signal?.setOnCancelListener { cancelled.set(true); currentHandle.getAndSet(null)?.let(core::close) }
        val callback = object : ProxyFileDescriptorCallback() {
            private var handle: ULong?
                get() = currentHandle.get()
                set(value) { currentHandle.set(value) }
            private var position = -1L
            private fun at(offset: Long): ULong {
                if (offset < 0 || offset > Long.MAX_VALUE - stream.offset) throw ErrnoException("read", OsConstants.EINVAL)
                signal?.throwIfCanceled()
                val absolute = stream.offset + offset
                if (handle == null || position != absolute) {
                    handle?.let(core::close)
                    handle = null
                    val opened = core.open(stream.id, absolute.toULong())
                    handle = opened
                    if (cancelled.get()) { currentHandle.getAndSet(null)?.let(core::close); throw OperationCanceledException() }
                    position = absolute
                }
                return requireNotNull(handle)
            }
            override fun onGetSize(): Long = visibleLength
            override fun onRead(offset: Long, size: Int, data: ByteArray): Int = try {
                val requested = minOf(size.coerceAtLeast(0).toLong(), (visibleLength - offset).coerceAtLeast(0)).toInt()
                if (requested == 0) 0 else {
                    val reader = at(offset)
                    val count = fillProxyRead(requested, data) { remaining -> core.read(reader, remaining.toUInt()) }
                    position += count
                    count
                }
            } catch (_: Exception) { currentHandle.getAndSet(null)?.let(core::close); throw ErrnoException("read", OsConstants.EIO) }
            override fun onRelease() { signal?.setOnCancelListener(null); currentHandle.getAndSet(null)?.let(core::close); worker.quitSafely() }
        }
        try {
            return app().getSystemService(StorageManager::class.java).openProxyFileDescriptor(ParcelFileDescriptor.MODE_READ_ONLY, callback, Handler(worker.looper))
        } catch (_: Exception) { signal?.setOnCancelListener(null); currentHandle.getAndSet(null)?.let(core::close); worker.quitSafely(); throw FileNotFoundException("Could not open stream") }
    }
    override fun insert(uri: Uri, values: ContentValues?): Uri? = throw UnsupportedOperationException()
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = throw UnsupportedOperationException()
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = throw UnsupportedOperationException()
}
