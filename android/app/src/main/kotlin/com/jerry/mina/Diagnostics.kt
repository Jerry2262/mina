package com.jerry.mina

import android.app.Activity
import android.app.ActivityManager
import android.app.AlertDialog
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import android.util.AtomicFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** Local breadcrumbs only. Exception text, paths, logcat and app data never enter the report. */
internal object Diagnostics {
    private const val LIMIT = 64
    private val allowed = setOf(
        "start", "game_open", "save_failed", "maintenance_open",
        "update_check", "update_ready", "update_failed",
        "rust_panic", "jvm_crash", "native_crash", "anr",
    )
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
                rust -> "rust_panic"
                jvm -> "jvm_crash"
                else -> if (lastStart > 0) previousExit(activity, lastStart) else null
            }
            rust.delete()
            jvm.delete()
            if (crash != null) {
                pendingReminder = true
                record(activity, crash)
            }
        }
        record(activity, "start")
    }

    private fun previousExit(activity: Activity, since: Long): String? {
        if (Build.VERSION.SDK_INT < 30) return null
        val manager = activity.getSystemService(ActivityManager::class.java) ?: return null
        val last = manager.getHistoricalProcessExitReasons(activity.packageName, 0, 8)
            .firstOrNull { it.processName == activity.applicationInfo.processName } ?: return null
        if (last.timestamp < since) return null
        return when (last.reason) {
            ApplicationExitInfo.REASON_CRASH -> "jvm_crash"
            ApplicationExitInfo.REASON_CRASH_NATIVE -> "native_crash"
            ApplicationExitInfo.REASON_ANR -> "anr"
            else -> null // force-stop, low memory and normal shutdown are not crash reports
        }
    }

    fun remind(activity: Activity) {
        if (!pendingReminder || activity.isFinishing || activity.isDestroyed) return
        pendingReminder = false
        AlertDialog.Builder(activity)
            .setTitle("上次运行异常退出")
            .setMessage("诊断记录只保存在本机。可以预览后决定是否发送。")
            .setPositiveButton("预览诊断") { _, _ -> Reports.preview(activity) }
            .setNegativeButton("暂不处理", null)
            .show()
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
            if (event in allowed && at > 0 && code > 0) events.put(entry(at, code, event))
        }
        return events
    }

    @Synchronized
    fun record(context: Context, event: String) {
        if (event !in allowed) return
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
}
