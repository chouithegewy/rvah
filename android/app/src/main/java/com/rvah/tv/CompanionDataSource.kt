package com.rvah.tv

import android.content.ContentProviderClient
import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.PlaybackException
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.BaseDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSourceException
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.TransferListener
import java.io.FileInputStream
import java.io.IOException

private const val STREAM_PREFIX = "content://$COMPANION_AUTHORITY/stream/"

/** Whether [uri] is a stream of the companion's: `content://com.rvah.tor.stream/stream/<16 lowercase hex>` and nothing more. */
internal fun isCompanionStream(uri: String): Boolean {
    if (!uri.startsWith(STREAM_PREFIX)) return false
    val id = uri.substring(STREAM_PREFIX.length)
    return id.length == 16 && id.all { it in '0'..'9' || it in 'a'..'f' }
}

/**
 * How many bytes a read from [position] covers in a file of [fileBytes],
 * when [wanted] of them were asked for (-1: all there are). Null when
 * there is no such position.
 */
internal fun bytesToRead(fileBytes: Long, position: Long, wanted: Long): Long? {
    if (position < 0 || position > fileBytes) return null
    val left = fileBytes - position
    return if (wanted < 0) left else minOf(wanted, left)
}

/**
 * Reads a companion stream from the companion's provider.
 *
 * Media3's own source for `content://` addresses keeps a stable reference
 * to the provider for as long as the file is open, and Android kills every
 * process that holds one when the provider's process dies: a companion
 * that crashed or was stopped took RVAH with it in the middle of a film.
 * This source holds the provider by an unstable reference instead. A
 * companion that dies is then a read that fails, and the player says so.
 *
 * It talks only to the companion signed like this app (see
 * [requireCompanion]), and seeks in the descriptor the provider hands out.
 */
@OptIn(UnstableApi::class)
internal class CompanionDataSource(private val context: Context) : BaseDataSource(false) {
    private var client: ContentProviderClient? = null
    private var descriptor: ParcelFileDescriptor? = null
    private var input: FileInputStream? = null
    private var uri: Uri? = null
    private var left = 0L
    private var opened = false

    override fun open(dataSpec: DataSpec): Long {
        uri = dataSpec.uri
        transferInitializing(dataSpec)
        try {
            requireCompanion(context)
            val provider = context.contentResolver.acquireUnstableContentProviderClient(COMPANION_AUTHORITY)
                ?: throw NoCompanion()
            client = provider
            val file = provider.openFile(dataSpec.uri, "r") ?: throw IOException("the companion opened no stream")
            descriptor = file
            val stream = FileInputStream(file.fileDescriptor)
            input = stream
            // No size: the companion went away under the descriptor. A failed read, to be tried again.
            if (file.statSize < 0) throw IOException("the stream has no size")
            left = bytesToRead(file.statSize, dataSpec.position, dataSpec.length)
                ?: throw DataSourceException(PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE)
            if (stream.skip(dataSpec.position) != dataSpec.position) {
                throw DataSourceException(PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE)
            }
        } catch (e: DataSourceException) {
            release()
            throw e
        } catch (e: Exception) {
            // A companion that is gone, or will not serve this stream: only
            // the kind of failure is passed on, as its text can name the provider.
            release()
            throw DataSourceException(IOException(e.javaClass.simpleName), PlaybackException.ERROR_CODE_IO_UNSPECIFIED)
        }
        opened = true
        transferStarted(dataSpec)
        return left
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        if (left == 0L) return C.RESULT_END_OF_INPUT
        val read = try {
            input?.read(buffer, offset, minOf(left, length.toLong()).toInt()) ?: -1
        } catch (e: IOException) {
            throw DataSourceException(IOException(e.javaClass.simpleName), PlaybackException.ERROR_CODE_IO_UNSPECIFIED)
        }
        // The stream ended before its length: the companion stopped serving it.
        if (read < 0) throw DataSourceException(PlaybackException.ERROR_CODE_IO_UNSPECIFIED)
        left -= read
        bytesTransferred(read)
        return read
    }

    override fun getUri(): Uri? = uri

    override fun close() {
        uri = null
        try {
            release()
        } finally {
            if (opened) {
                opened = false
                transferEnded()
            }
        }
    }

    private fun release() {
        runCatching { input?.close() }
        input = null
        runCatching { descriptor?.close() }
        descriptor = null
        @Suppress("DEPRECATION")
        runCatching { client?.release() }
        client = null
    }
}

/** Reads a companion stream through [CompanionDataSource] and everything else as before. */
@OptIn(UnstableApi::class)
internal class CompanionAwareDataSource(
    private val companion: DataSource,
    private val other: DataSource,
) : DataSource {
    private var active: DataSource? = null

    override fun addTransferListener(transferListener: TransferListener) {
        companion.addTransferListener(transferListener)
        other.addTransferListener(transferListener)
    }

    override fun open(dataSpec: DataSpec): Long {
        val chosen = if (isCompanionStream(dataSpec.uri.toString())) companion else other
        active = chosen
        return chosen.open(dataSpec)
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int =
        (active ?: throw IOException("not open")).read(buffer, offset, length)

    override fun getUri(): Uri? = active?.uri

    override fun getResponseHeaders(): Map<String, List<String>> = active?.responseHeaders ?: emptyMap()

    override fun close() {
        try {
            active?.close()
        } finally {
            active = null
        }
    }

    class Factory(private val context: Context, private val other: DataSource.Factory) : DataSource.Factory {
        override fun createDataSource(): DataSource =
            CompanionAwareDataSource(CompanionDataSource(context.applicationContext), other.createDataSource())
    }
}
