package com.jerry.mina.update

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.widget.Toast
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
import javax.net.ssl.HttpsURLConnection

internal class Updates(private val activity: Activity) {
    private val worker = Executors.newSingleThreadExecutor()
    private var busy = false
    private var dialog: AlertDialog? = null
    private var awaitingPermission: File? = null

    fun check() {
        if (busy) return notice("正在处理更新，请稍候")
        Diagnostics.record(activity, DiagnosticEvents.UPDATE_CHECK)
        notice("正在检查更新…")
        background(::latest) { update ->
            if (update.versionCode <= BuildConfig.VERSION_CODE) {
                notice("当前已是最新版本")
                return@background
            }
            dialog = AlertDialog.Builder(activity)
                .setTitle("发现新版本 ${update.versionName}")
                .setMessage("从 GitHub 下载约 ${1 + (update.size - 1) / 1048576} MB，校验后由系统确认安装。")
                .setNegativeButton("稍后", null)
                .setPositiveButton("下载") { _, _ ->
                    notice("正在下载并校验，请保持此页面打开…")
                    background({ download(update) }, ::ready)
                }.show()
        }
    }

    private fun latest(): Update = fetch(URI("$RELEASES/latest/download/update.json"), 8192) { input ->
        val bytes = ByteArrayOutputStream()
        copyBounded(input, bytes, 8192)
        val json = JSONObject(bytes.toString("UTF-8"))
        fun number(key: String): Long {
            val value = json.get(key)
            require(value is Int || value is Long)
            return (value as Number).toLong()
        }
        Update(json.getString("versionName"), number("versionCode"), number("size"), json.getString("sha256"))
    }

    @Suppress("DEPRECATION") // Android 8、9 使用旧的 int flags 重载。
    private fun download(update: Update): File {
        val dir = File(activity.cacheDir, "updates")
        dir.mkdirs()
        // 使用独立文件名，避免新下载覆盖已授权给系统安装器的 URI。
        dir.listFiles()?.filter { it.lastModified() < System.currentTimeMillis() - 86_400_000 }?.forEach { it.delete() }
        val apk = File.createTempFile("mina-", ".apk", dir)
        try {
            fetch(update.apkUri, update.size) { input ->
                apk.outputStream().use { output -> update.copyVerified(input, output) }
            }
            val pm = activity.packageManager
            val flags = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
                        else PackageManager.GET_SIGNATURES
            val installed = pm.getPackageInfo(activity.packageName, flags)
            val archive = requireNotNull(pm.getPackageArchiveInfo(apk.absolutePath, flags))
            require(update.accepts(installed.identity(), archive.identity()))
            return apk
        } catch (e: Exception) {
            apk.delete()
            throw e
        }
    }

    @Suppress("DEPRECATION")
    private fun PackageInfo.identity(): ApkIdentity {
        val current = if (Build.VERSION.SDK_INT >= 28) signingInfo?.apkContentsSigners else signatures
        val code = if (Build.VERSION.SDK_INT >= 28) longVersionCode else versionCode.toLong()
        return ApkIdentity(packageName, versionName, code, current.orEmpty().map { it.toCharsString() }.toSet())
    }

    private fun ready(apk: File) {
        Diagnostics.record(activity, DiagnosticEvents.UPDATE_READY)
        // 即使下载期间切到后台，也只在用户明确点击后打开系统界面。
        val permitted = activity.packageManager.canRequestPackageInstalls()
        dialog = AlertDialog.Builder(activity)
            .setTitle("安装包验证通过")
            .setMessage(if (permitted) "即将打开系统安装器。" else "请先在系统设置中允许 mina 安装应用，返回后继续。")
            .setNegativeButton("取消") { _, _ -> apk.delete() }
            .setOnCancelListener { apk.delete() }
            .setPositiveButton(if (permitted) "安装" else "去设置") { _, _ ->
                if (permitted) install(apk) else {
                    awaitingPermission = apk
                    try {
                        activity.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:${activity.packageName}")))
                    } catch (_: RuntimeException) {
                        awaitingPermission = null
                        failed("无法打开系统设置，请手动允许 mina 安装应用后重试")
                    }
                }
            }.show()
    }

    fun onResume() {
        val apk = awaitingPermission ?: return
        awaitingPermission = null
        if (activity.packageManager.canRequestPackageInstalls()) install(apk)
        else {
            apk.delete()
            notice("未授权安装，已取消更新")
        }
    }

    private fun install(apk: File) {
        try {
            require(apk.isFile)
            val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.updates", apk)
            activity.startActivity(Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, "application/vnd.android.package-archive")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        } catch (_: RuntimeException) {
            failed("无法打开系统安装器，请检查安装权限后重试")
        }
    }

    private fun <T> background(task: () -> T, completed: (T) -> Unit) {
        busy = true
        worker.execute {
            val result = runCatching(task)
            activity.runOnUiThread {
                if (worker.isShutdown || activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                busy = false
                result.fold(completed) { error ->
                    failed(when (error) {
                        is NoRelease -> "暂未找到已发布的更新文件"
                        is IllegalArgumentException, is JSONException -> "更新信息或安装包校验失败，已停止更新"
                        else -> "更新失败，请检查网络和剩余存储空间后重试"
                    })
                }
            }
        }
    }

    private fun failed(message: String) {
        Diagnostics.record(activity, DiagnosticEvents.UPDATE_FAILED)
        notice(message)
    }

    private fun notice(message: String) = Toast.makeText(activity, message, Toast.LENGTH_LONG).show()

    fun close() {
        worker.shutdownNow()
        dialog?.dismiss()
        awaitingPermission = null
    }
}

private class NoRelease : IOException()

private fun <T> fetch(start: URI, limit: Long, consume: (InputStream) -> T): T {
    var uri = start
    repeat(5) {
        require(isReleaseUri(uri))
        val connection = uri.toURL().openConnection() as HttpsURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = 10_000
            connection.readTimeout = 20_000
            when (connection.responseCode) {
                200 -> {
                    require(connection.contentLengthLong <= limit)
                    return connection.inputStream.use(consume)
                }
                301, 302, 303, 307, 308 -> uri = uri.resolve(requireNotNull(connection.getHeaderField("Location")))
                404 -> throw NoRelease()
                else -> throw IOException("HTTP ${connection.responseCode}")
            }
        } finally {
            connection.disconnect()
        }
    }
    throw IOException("Too many redirects")
}
