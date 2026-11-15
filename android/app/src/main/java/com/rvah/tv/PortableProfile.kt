package com.rvah.tv

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.tv.material3.Button
import androidx.tv.material3.Text
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import kotlinx.coroutines.launch
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.generateProfileKey

/** Android TV enrollment for the cross-device, encrypted portable profile. */
@Composable
internal fun PortableProfileScreen(core: AndroidCore, onImported: () -> Unit, onExit: () -> Unit) {
    BackHandler(onBack = onExit)
    val context = LocalContext.current
    val resolver = context.contentResolver
    val enrollment = remember(context) { ProfileEnrollmentStore(context.applicationContext) }
    val scope = rememberCoroutineScope()
    var enrolled by remember { mutableStateOf(runCatching { enrollment.loadRecoveryKey() != null }.getOrDefault(false)) }
    var message by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var pendingBundle by remember { mutableStateOf<ByteArray?>(null) }
    var pendingKey by remember { mutableStateOf<String?>(null) }
    var confirmForget by remember { mutableStateOf(false) }

    fun report(result: Result<String>) {
        result.onSuccess {
            error = null
            message = it
        }.onFailure {
            message = null
            error = it.userMessage()
        }
    }

    val createBundle = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("application/octet-stream"),
    ) { uri ->
        val bytes = pendingBundle
        pendingBundle = null
        if (uri != null && bytes != null) {
            scope.launch {
                report(onIo {
                    resolver.openOutputStream(uri, "rwt").use { output ->
                        requireNotNull(output) { "the selected profile document could not be opened" }
                        output.write(bytes)
                    }
                    "Encrypted profile exported. Keep its recovery key separately."
                })
            }
        }
    }
    val createKey = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("text/plain"),
    ) { uri ->
        val key = pendingKey
        pendingKey = null
        if (uri != null && key != null) {
            scope.launch {
                report(onIo {
                    resolver.openOutputStream(uri, "rwt").use { output ->
                        requireNotNull(output) { "the selected key document could not be opened" }
                        output.write((key + "\n").toByteArray(Charsets.US_ASCII))
                    }
                    "Recovery key exported. Store it apart from the encrypted profile."
                })
            }
        }
    }
    // Many Android TVs ship without the system document picker. There the
    // buttons use the app's own profile folder instead, which `adb push`
    // reaches without any storage permission.
    fun profileFolder(): File =
        requireNotNull(context.getExternalFilesDir("profile")) { "the app's storage folder is unavailable" }
    fun saveToFolder(name: String, bytes: ByteArray, note: String) {
        scope.launch {
            report(onIo {
                val file = File(profileFolder(), name)
                file.writeBytes(bytes)
                "This TV has no file picker, so it was saved to ${file.path}. $note"
            })
        }
    }
    fun importKey(read: () -> String, afterSave: () -> Unit = {}) {
        scope.launch {
            val result = onIo {
                enrollment.saveRecoveryKey(read())
                afterSave()
                "Recovery key imported and protected by Android Keystore."
            }
            result.onSuccess {
                enrolled = true
                confirmForget = false
            }
            report(result)
        }
    }
    fun importBundle(read: () -> ByteArray) {
        scope.launch {
            report(onIo {
                val key = requireNotNull(enrollment.loadRecoveryKey()) {
                    "import or create this device's recovery key first"
                }
                val summary = core.importProfile(read(), key)
                "Imported ${summary.addons} add-ons, ${summary.settings} settings, and ${summary.secrets} secrets."
            }.onSuccess { onImported() })
        }
    }
    val openKey = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            importKey({
                resolver.openInputStream(uri).use { input ->
                    requireNotNull(input) { "the selected recovery-key document could not be opened" }
                    input.bufferedReader(Charsets.US_ASCII).readText()
                }
            })
        }
    }
    val openBundle = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            importBundle {
                resolver.openInputStream(uri).use { input ->
                    requireNotNull(input) { "the selected profile document could not be opened" }
                    input.readBoundedProfile()
                }
            }
        }
    }

    Page("Portable profile") {
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Body(
                if (enrolled) {
                    "This device has a recovery key protected by Android Keystore."
                } else {
                    "No portable-profile key is enrolled on this device."
                },
                if (enrolled) Primary else Secondary,
            )
            Body(
                "The bundle contains add-on settings and account tokens encrypted by the Rust core. " +
                    "Package permissions are never imported automatically.",
                Secondary,
            )
            val first = rememberInitialFocus(enrolled)
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                if (!enrolled) {
                    Button(
                        onClick = {
                            scope.launch {
                                val result = onIo {
                                    enrollment.saveRecoveryKey(generateProfileKey())
                                    "New recovery key created and protected on this device."
                                }
                                result.onSuccess { enrolled = true }
                                report(result)
                            }
                        },
                        modifier = Modifier.focusRequester(first),
                    ) { Text("Create profile key") }
                    Button(onClick = {
                        context.pickOr({ openKey.launch(arrayOf("text/plain", "application/octet-stream")) }) {
                            // The key leaves shared storage once Keystore protects it.
                            importKey(
                                read = { profileFolder().onlyFile(".key").readText(Charsets.US_ASCII) },
                                afterSave = { profileFolder().onlyFile(".key").delete() },
                            )
                        }
                    }) {
                        Text("Import recovery key")
                    }
                } else {
                    Button(
                        onClick = {
                            scope.launch {
                                val result = onIo {
                                    val key = requireNotNull(enrollment.loadRecoveryKey())
                                    core.exportProfile(key)
                                }
                                result.onSuccess {
                                    pendingBundle = it
                                    message = "Choose where to save the encrypted profile."
                                    error = null
                                    context.pickOr({ createBundle.launch("rvah-profile.rvah-profile") }) {
                                        pendingBundle = null
                                        saveToFolder("rvah-profile.rvah-profile", it, "Keep its recovery key separately.")
                                    }
                                }.onFailure { report(Result.failure(it)) }
                            }
                        },
                        modifier = Modifier.focusRequester(first),
                    ) { Text("Export profile") }
                    Button(onClick = {
                        context.pickOr({ openBundle.launch(arrayOf("application/octet-stream", "*/*")) }) {
                            importBundle {
                                profileFolder().onlyFile(".rvah-profile").inputStream().use { it.readBoundedProfile() }
                            }
                        }
                    }) {
                        Text("Import profile")
                    }
                }
            }
            if (enrolled) {
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Button(onClick = {
                        scope.launch {
                            val result = onIo {
                                requireNotNull(enrollment.loadRecoveryKey())
                            }
                            result.onSuccess {
                                pendingKey = it
                                message = "Choose where to save the recovery key."
                                error = null
                                context.pickOr({ createKey.launch("rvah-recovery-key.txt") }) {
                                    pendingKey = null
                                    saveToFolder(
                                        "rvah-recovery-key.key",
                                        (it + "\n").toByteArray(Charsets.US_ASCII),
                                        "Copy it off the TV, delete it there, and keep it apart from the profile.",
                                    )
                                }
                            }.onFailure { report(Result.failure(it)) }
                        }
                    }) { Text("Export recovery key") }
                    Button(onClick = {
                        if (confirmForget) {
                            report(runCatching {
                                enrollment.forget()
                                enrolled = false
                                confirmForget = false
                                "Local recovery key forgotten. Existing encrypted bundles were not deleted."
                            })
                        } else {
                            confirmForget = true
                            message = "Press Forget local key again to confirm. Export it first if this is the only copy."
                            error = null
                        }
                    }) { Text(if (confirmForget) "Confirm forget local key" else "Forget local key") }
                }
            }
            message?.let { Body(it, Secondary) }
            error?.let { Body(it, ErrorText) }
            Body(
                "For a second device: export the encrypted profile and recovery key, transfer them separately, " +
                    "then import the key before the profile. Web pairing automates the same separation.",
                Secondary,
            )
        }
    }
}

/** Android TV's catch-all for intents nothing handles; it only shows "You don't have an app that can do this". */
private const val TV_STUBS_PACKAGE = "com.android.tv.frameworkpackagestubs"

/** Runs [pick], or [fallback] where no real document picker is installed. */
private fun Context.pickOr(pick: () -> Unit, fallback: () -> Unit) {
    val picker = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*")
    val handler = packageManager.resolveActivity(picker, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo?.packageName
    if (handler == null || handler == TV_STUBS_PACKAGE) return fallback()
    try {
        pick()
    } catch (_: ActivityNotFoundException) {
        fallback()
    }
}

/** The one file here ending in [suffix], so `adb push` can drop it in under any name. */
private fun File.onlyFile(suffix: String): File {
    val matches = listFiles { file -> file.isFile && file.name.endsWith(suffix) }.orEmpty()
    require(matches.size == 1) {
        if (matches.isEmpty()) {
            "This TV has no file picker: copy a *$suffix file into $path first."
        } else {
            "More than one *$suffix file in $path; leave just one."
        }
    }
    return matches.single()
}

private const val MAX_PROFILE_BUNDLE_BYTES = 512 * 1024

/** Bound untrusted document-picker input before it can consume device memory. */
internal fun InputStream.readBoundedProfile(): ByteArray {
    val output = ByteArrayOutputStream(MAX_PROFILE_BUNDLE_BYTES)
    val buffer = ByteArray(8 * 1024)
    var total = 0
    while (true) {
        val count = read(buffer)
        if (count < 0) break
        total += count
        require(total <= MAX_PROFILE_BUNDLE_BYTES) { "profile bundle exceeds the 512 KiB limit" }
        output.write(buffer, 0, count)
    }
    return output.toByteArray()
}
