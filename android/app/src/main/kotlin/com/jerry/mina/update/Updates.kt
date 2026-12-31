package com.jerry.mina.update

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import com.jerry.mina.BuildConfig
import com.jerry.mina.diagnostics.DiagnosticEvents
import com.jerry.mina.diagnostics.Diagnostics
import org.json.JSONException
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.URI
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import javax.net.ssl.HttpsURLConnection

internal class Updates(
    private val activity: Activity,
    private val onState: (UpdateStatus) -> Unit,
) {
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "mina-update").apply { isDaemon = true }
    }
    private val attempts = AtomicLong(0)
    private val taskGate = UpdateGate()

    @Volatile
    private var closed = false

    // 以下字段只在主线程读写。
    private var currentStatus: UpdateStatus = UpdateStatus.Idle
    private var pendingUpdate: Update? = null
    private var verifiedApk: File? = null
    private var awaitingPermission: File? = null
    private var dialog: AlertDialog? = null

    private val dispatcher = LatestState<UpdateStatus>(
        post = { runnable -> activity.runOnUiThread(runnable) },
        deliver = ::deliverState,
    )

    val status: UpdateStatus get() = currentStatus

    fun check() {
        if (closed || !currentStatus.canCheck || !taskGate.begin()) return
        pendingUpdate = null
        Diagnostics.record(activity, DiagnosticEvents.UPDATE_CHECK)
        val attempt = nextAttempt()
        publishOnMain(UpdateStatus.Checking(CheckStep.CHECKING))
        submit(attempt, UpdateFailures.unknown(UpdateStage.CHECK)) {
            val result = runCatching { latest(attempt) }
            activity.runOnUiThread {
                if (!isCurrent(attempt) || activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                taskGate.end()
                result.fold(
                    onSuccess = { update ->
                        if (update.versionCode <= BuildConfig.VERSION_CODE) {
                            publishOnMain(UpdateStatus.UpToDate)
                        } else {
                            pendingUpdate = update
                            publishOnMain(UpdateStatus.Available(update))
                        }
                    },
                    onFailure = { error -> fail(UpdateFailures.check(error)) },
                )
            }
        }
    }

    fun download() {
        if (closed || !currentStatus.canDownload) return
        val update = pendingUpdate ?: return
        startDownload(update)
    }

    fun retry() {
        if (closed || taskGate.busy) return
        val failed = currentStatus as? UpdateStatus.Failed ?: return
        val update = pendingUpdate
        val apk = verifiedApk
        when (val outcome = RetryPolicy.resolve(
            failure = failed.failure,
            hasUpdateInfo = update != null,
            hasVerifiedPackage = apk != null && apk.isFile,
        )) {
            RetryOutcome.Check -> check()
            RetryOutcome.Download -> update?.let(::startDownload)
            RetryOutcome.Install -> if (update != null && apk != null) {
                publishOnMain(UpdateStatus.Ready(update))
                showReadyDialog(update, apk)
            } else {
                fail(UpdateFailures.packageUnavailable(update != null), record = false)
            }
            is RetryOutcome.Unavailable -> fail(outcome.failure, record = false)
        }
    }

    fun onResume() {
        if (closed) return
        val awaiting = awaitingPermission != null
        val action = InstallResumePolicy.action(
            awaitingPermission = awaiting,
            permissionGranted = awaiting && activity.packageManager.canRequestPackageInstalls(),
            status = currentStatus,
        )
        when (action) {
            InstallResumeAction.NONE -> return
            InstallResumeAction.LAUNCH_INSTALLER -> {
                // 授权后的同一次 onResume 只启动安装器；下一次 onResume 才处理安装器返回。
                val apk = awaitingPermission ?: return
                awaitingPermission = null
                val update = pendingUpdate
                if (update != null && apk.isFile) {
                    startInstall(update, apk)
                } else {
                    fail(UpdateFailures.packageUnavailable(update != null), record = false)
                }
            }
            InstallResumeAction.PERMISSION_DENIED -> {
                val apk = awaitingPermission
                awaitingPermission = null
                if (apk != null) verifiedApk = apk
                // 保留已验证 APK，允许用户显式继续安装；保持现有语义不记 update_failed。
                fail(
                    UpdateFailures.install(
                        cause = FailureCause.PERMISSION_NOT_GRANTED,
                        packageAvailable = apk?.isFile == true,
                        updateInfoAvailable = pendingUpdate != null,
                    ),
                    record = false,
                )
            }
            InstallResumeAction.INSTALL_NOT_COMPLETED -> {
                // 保留已验证 APK 与更新信息时重试只重新确认安装，不重新下载；缺失时进入回退状态。
                fail(
                    UpdateFailures.install(
                        cause = FailureCause.INSTALLER_NOT_COMPLETED,
                        packageAvailable = verifiedApk?.isFile == true,
                        updateInfoAvailable = pendingUpdate != null,
                    ),
                    record = false,
                )
            }
        }
    }

    fun close() {
        if (closed) return
        closed = true
        attempts.incrementAndGet()
        worker.shutdownNow()
        dialog?.dismiss()
        dialog = null
        awaitingPermission = null
    }

    private fun startDownload(update: Update) {
        if (closed || !taskGate.begin()) return
        val attempt = nextAttempt()
        publishOnMain(UpdateStatus.Downloading(update, progress = null))
        submit(attempt, UpdateFailures.unknown(UpdateStage.DOWNLOAD)) {
            val result = runCatching { downloadApk(attempt, update) }
            activity.runOnUiThread {
                if (!isCurrent(attempt) || activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                taskGate.end()
                result.fold(
                    onSuccess = { apk ->
                        verifiedApk = apk
                        pendingUpdate = update
                        Diagnostics.record(activity, DiagnosticEvents.UPDATE_READY)
                        publishOnMain(UpdateStatus.Ready(update))
                        showReadyDialog(update, apk)
                    },
                    onFailure = { error ->
                        val failure = (error as? FailedUpdate)?.failure
                            ?: UpdateFailures.unknown(UpdateStage.DOWNLOAD)
                        fail(failure)
                    },
                )
            }
        }
    }

    private fun latest(attempt: Long): Update = fetch(
        URI("$RELEASES/latest/download/update.json"),
        8192,
        onConnecting = { publishIfCurrent(attempt, UpdateStatus.Checking(CheckStep.CONNECTING)) },
        onResponse = { publishIfCurrent(attempt, UpdateStatus.Checking(CheckStep.READING)) },
    ) { input ->
        val bytes = ByteArrayOutputStream()
        copyBounded(input, bytes, 8192)
        try {
            val json = JSONObject(bytes.toString("UTF-8"))
            fun number(key: String): Long {
                val value = json.get(key)
                require(value is Int || value is Long)
                return (value as Number).toLong()
            }
            Update(json.getString("versionName"), number("versionCode"), number("size"), json.getString("sha256"))
        } catch (_: JSONException) {
            throw InvalidUpdateInfo()
        } catch (_: IllegalArgumentException) {
            throw InvalidUpdateInfo()
        }
    }

    @Suppress("DEPRECATION") // Android 8、9 使用旧的 int flags 重载。
    private fun downloadApk(attempt: Long, update: Update): File {
        val dir = File(activity.cacheDir, "updates")
        dir.mkdirs()
        // 使用独立文件名，避免新下载覆盖已授权给系统安装器的 URI。
        dir.listFiles()?.filter { it.lastModified() < System.currentTimeMillis() - 86_400_000 }?.forEach { it.delete() }
        val apk = try {
            File.createTempFile("mina-", ".apk", dir)
        } catch (error: IOException) {
            throw FailedUpdate(
                UpdateFailures.download(StorageWriteFailed(error), receiving = false, packageSize = update.size),
            )
        }
        var receiving = false
        try {
            val progression = ProgressGate()
            progression.begin(attempt, update.size)
            fetch(
                update.apkUri,
                update.size,
                onConnecting = { publishIfCurrent(attempt, UpdateStatus.Downloading(update, progress = null)) },
                onResponse = {
                    receiving = true
                    publishIfCurrent(
                        attempt,
                        UpdateStatus.Downloading(update, DownloadProgress(0, update.size)),
                    )
                },
            ) { input ->
                val output = try {
                    StorageOutputStream(apk.outputStream())
                } catch (error: IOException) {
                    throw StorageWriteFailed(error)
                }
                output.use { stream ->
                    update.copyVerified(
                        input,
                        stream,
                        onProgress = { bytes ->
                            val progress = progression.offer(attempt, bytes, System.nanoTime())
                            if (progress != null) {
                                publishIfCurrent(attempt, UpdateStatus.Downloading(update, progress))
                            }
                        },
                        onVerifying = { publishIfCurrent(attempt, UpdateStatus.Verifying(update)) },
                    )
                }
            }
            verifyArchive(apk, update)
            return apk
        } catch (error: Exception) {
            apk.delete()
            throw FailedUpdate(UpdateFailures.download(error, receiving, update.size))
        }
    }

    @Suppress("DEPRECATION")
    private fun verifyArchive(apk: File, update: Update) {
        try {
            val pm = activity.packageManager
            val flags = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
                        else PackageManager.GET_SIGNATURES
            val installed = pm.getPackageInfo(activity.packageName, flags)
            val archive = requireNotNull(pm.getPackageArchiveInfo(apk.absolutePath, flags))
            if (!update.accepts(installed.identity(), archive.identity())) throw VerificationFailed()
        } catch (error: VerificationFailed) {
            throw error
        } catch (_: Exception) {
            throw VerificationFailed()
        }
    }

    @Suppress("DEPRECATION")
    private fun PackageInfo.identity(): ApkIdentity {
        val current = if (Build.VERSION.SDK_INT >= 28) signingInfo?.apkContentsSigners else signatures
        val code = if (Build.VERSION.SDK_INT >= 28) longVersionCode else versionCode.toLong()
        return ApkIdentity(packageName, versionName, code, current.orEmpty().map { it.toCharsString() }.toSet())
    }

    private fun showReadyDialog(update: Update, apk: File) {
        if (closed || activity.isFinishing || activity.isDestroyed) return
        dialog?.dismiss()
        val permitted = activity.packageManager.canRequestPackageInstalls()
        dialog = AlertDialog.Builder(activity)
            .setTitle(UpdateText.READY_DIALOG_TITLE)
            .setMessage(
                if (permitted) UpdateText.READY_DIALOG_MESSAGE_INSTALL
                else UpdateText.READY_DIALOG_MESSAGE_PERMISSION,
            )
            .setNegativeButton(UpdateText.BUTTON_CANCEL) { _, _ -> cancelReady(update, apk) }
            .setOnCancelListener { cancelReady(update, apk) }
            .setPositiveButton(if (permitted) UpdateText.BUTTON_INSTALL else UpdateText.BUTTON_SETTINGS) { _, _ ->
                if (permitted) startInstall(update, apk) else requestPermission(update, apk)
            }.show()
    }

    private fun cancelReady(update: Update, apk: File) {
        if (closed || currentStatus !is UpdateStatus.Ready) return
        dialog = null
        // 只有用户显式取消确认框才删除已验证 APK；安装器/授权返回不删除。
        apk.delete()
        verifiedApk = null
        publishOnMain(UpdateStatus.Available(update))
    }

    private fun requestPermission(update: Update, apk: File) {
        dialog = null
        if (pendingUpdate == null || !apk.isFile) {
            fail(UpdateFailures.packageUnavailable(pendingUpdate != null))
            return
        }
        awaitingPermission = apk
        publishOnMain(UpdateStatus.AwaitingPermission(update))
        try {
            activity.startActivity(
                Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:${activity.packageName}"),
                ),
            )
        } catch (_: RuntimeException) {
            awaitingPermission = null
            fail(
                UpdateFailures.install(
                    cause = FailureCause.SETTINGS_OPEN_FAILED,
                    packageAvailable = apk.isFile,
                    updateInfoAvailable = pendingUpdate != null,
                ),
            )
        }
    }

    private fun startInstall(update: Update, apk: File) {
        dialog = null
        if (pendingUpdate == null || !apk.isFile) {
            // 缺失时直接显示回退状态，不自动检查、下载或重试。
            fail(UpdateFailures.packageUnavailable(pendingUpdate != null))
            return
        }
        try {
            val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.updates", apk)
            activity.startActivity(
                Intent(Intent.ACTION_VIEW)
                    .setDataAndType(uri, "application/vnd.android.package-archive")
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
            )
            verifiedApk = apk
            publishOnMain(UpdateStatus.Installing(update))
        } catch (_: RuntimeException) {
            fail(
                UpdateFailures.install(
                    cause = FailureCause.INSTALLER_OPEN_FAILED,
                    packageAvailable = apk.isFile,
                    updateInfoAvailable = pendingUpdate != null,
                ),
            )
        }
    }

    private fun fail(failure: UpdateFailure, record: Boolean = true) {
        if (record) Diagnostics.record(activity, DiagnosticEvents.UPDATE_FAILED)
        publishOnMain(UpdateStatus.Failed(failure))
    }

    private fun submit(attempt: Long, failure: UpdateFailure, task: () -> Unit) {
        try {
            worker.execute {
                if (isCurrent(attempt)) task()
            }
        } catch (_: Throwable) {
            if (!closed && isCurrent(attempt)) {
                taskGate.end()
                fail(failure)
            }
        }
    }

    private fun nextAttempt(): Long = attempts.incrementAndGet()

    private fun isCurrent(attempt: Long): Boolean = !closed && attempts.get() == attempt

    private fun publishOnMain(state: UpdateStatus) {
        if (closed) return
        dispatcher.publish(state)
    }

    private fun publishIfCurrent(attempt: Long, state: UpdateStatus) {
        if (!isCurrent(attempt)) return
        dispatcher.publish(state)
    }

    private fun deliverState(state: UpdateStatus) {
        if (closed || activity.isFinishing || activity.isDestroyed) return
        currentStatus = state
        onState(state)
    }
}

private fun <T> fetch(
    start: URI,
    limit: Long,
    onConnecting: () -> Unit = {},
    onResponse: () -> Unit = {},
    consume: (InputStream) -> T,
): T {
    var uri = start
    repeat(5) {
        if (!isReleaseUri(uri)) throw UnsafeAddress()
        onConnecting()
        val connection = uri.toURL().openConnection() as HttpsURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = 10_000
            connection.readTimeout = 20_000
            when (connection.responseCode) {
                200 -> {
                    if (connection.contentLengthLong > limit) throw PayloadTooLarge()
                    onResponse()
                    return connection.inputStream.use(consume)
                }
                301, 302, 303, 307, 308 -> {
                    val location = connection.getHeaderField("Location")
                    uri = if (location == null) {
                        throw UnsafeAddress()
                    } else {
                        try {
                            uri.resolve(location)
                        } catch (_: IllegalArgumentException) {
                            throw UnsafeAddress()
                        }
                    }
                }
                404 -> throw ReleaseNotFound()
                else -> throw HttpFailure()
            }
        } finally {
            connection.disconnect()
        }
    }
    throw UnknownUpdateFailure()
}
