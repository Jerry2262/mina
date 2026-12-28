package com.jerry.mina.diagnostics

import android.app.Activity
import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.net.Uri
import android.os.Build
import android.util.AtomicFile
import com.jerry.mina.BuildConfig
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException

/** 本地诊断只记录白名单事件；异常文本、路径、logcat 和应用数据绝不进入导出快照。 */
internal object Diagnostics {
    private const val LIMIT = 64
    private var installed = false
    private var pendingReminder = false

    @Synchronized
    fun install(activity: Activity) {
        if (installed) return
        installed = true
        // A crash handler must not acquire the journal lock or replace Android's normal handler.
        runCatching {
            val dir = activity.noBackupFilesDir
            val jvm = File(dir, "jvm-crash")
            val rust = File(dir, "rust-panic")
            val previous = Thread.getDefaultUncaughtExceptionHandler()
            if (previous != null) {
                Thread.setDefaultUncaughtExceptionHandler { thread, error ->
                    runCatching { jvm.createNewFile() }
                    previous.uncaughtException(thread, error)
                }
            }

            // One incident can leave both a marker and a system exit record. Consume both
            // sources in a single pass and ignore history preceding the previous launch.
            val starts = File(dir, "last-start")
            val lastStart = runCatching { starts.readText().toLong() }.getOrDefault(0L)
            val now = System.currentTimeMillis()
            starts.writeText(now.toString())
            val marker = listOf(rust, jvm).firstOrNull { it.exists() && it.lastModified() >= lastStart }
            val crash = when (marker) {
                rust -> DiagnosticEvents.RUST_PANIC
                jvm -> DiagnosticEvents.JVM_CRASH
                else -> if (lastStart > 0) previousExit(activity, lastStart) else null
            }
            rust.delete()
            jvm.delete()
            if (crash != null) {
                pendingReminder = true
                record(activity, crash)
            }
        }
        record(activity, DiagnosticEvents.START)
    }

    private fun previousExit(activity: Activity, since: Long): String? {
        if (Build.VERSION.SDK_INT < 30) return null
        val manager = activity.getSystemService(ActivityManager::class.java) ?: return null
        val last = manager.getHistoricalProcessExitReasons(activity.packageName, 0, 8)
            .firstOrNull { it.processName == activity.applicationInfo.processName } ?: return null
        if (last.timestamp < since) return null
        return when (last.reason) {
            ApplicationExitInfo.REASON_CRASH -> DiagnosticEvents.JVM_CRASH
            ApplicationExitInfo.REASON_CRASH_NATIVE -> DiagnosticEvents.NATIVE_CRASH
            ApplicationExitInfo.REASON_ANR -> DiagnosticEvents.ANR
            else -> null // force-stop, low memory and normal shutdown are not crash reports
        }
    }

    @Synchronized
    fun takePendingReminder(): Boolean {
        val pending = pendingReminder
        pendingReminder = false
        return pending
    }

    private fun journal(context: Context) = AtomicFile(File(context.noBackupFilesDir, "events.json"))

    private fun entry(at: Long, code: Int, event: String) = JSONObject()
        .put("at", at).put("code", code).put("event", event)

    private fun recent(context: Context, limit: Int): JSONArray {
        val stored = runCatching { JSONArray(journal(context).readFully().decodeToString()) }
            .getOrElse { return JSONArray() }
        val events = JSONArray()
        for (i in (stored.length() - limit).coerceAtLeast(0) until stored.length()) {
            val item = stored.optJSONObject(i) ?: continue
            val event = item.optString("event")
            val at = item.optLong("at")
            val code = item.optInt("code")
            if (event in DiagnosticEvents.allowed && at > 0 && code > 0) events.put(entry(at, code, event))
        }
        return events
    }

    @Synchronized
    fun record(context: Context, event: String) {
        if (event !in DiagnosticEvents.allowed) return
        // A full disk or interrupted write must not prevent the app from starting.
        runCatching {
            val events = recent(context, LIMIT - 1)
            events.put(entry(System.currentTimeMillis(), BuildConfig.VERSION_CODE, event))
            val file = journal(context)
            val stream = file.startWrite()
            try {
                stream.write(events.toString().toByteArray())
                file.finishWrite(stream)
            } catch (e: Exception) {
                file.failWrite(stream)
            }
        }
    }

    @Synchronized
    fun snapshot(context: Context): String = JSONObject()
        .put("version", BuildConfig.VERSION_NAME)
        .put("versionCode", BuildConfig.VERSION_CODE)
        .put("androidApi", Build.VERSION.SDK_INT)
        .put("events", recent(context, LIMIT))
        .toString(2)

    /** 把本机快照写入用户经系统文件选择器指定的目标，不经过网络。 */
    fun export(context: Context, uri: Uri) {
        val bytes = snapshot(context).toByteArray(Charsets.UTF_8)
        val output = context.contentResolver.openOutputStream(uri) ?: throw IOException("无法打开目标文件")
        output.use { it.write(bytes) }
    }
}
