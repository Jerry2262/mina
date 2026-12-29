package com.jerry.mina.chat

import android.content.Context
import java.io.File

/**
 * Rust 与 Android 的进程级桥接对象。只持有 applicationContext 派生的文件路径，
 * 不持有 Activity；所有方法都可从 Rust 工作线程调用。
 */
class ChatBridge(context: Context) {
    private val store = ChatSettingsStore(
        dir = File(context.applicationContext.noBackupFilesDir, "chat"),
        cipher = AndroidKeystoreCipher(),
    )
    private val transport = ChatTransport(settingsSnapshot = { store.snapshot() })

    fun settingsSummary(): String = try {
        store.summary()
    } catch (_: Throwable) {
        "{\"state\":\"unreadable\"}"
    }

    fun saveSettings(requestJson: String): String = try {
        store.save(requestJson)
    } catch (_: Throwable) {
        "{\"ok\":false,\"error\":\"storage\"}"
    }

    fun send(attemptId: Long, endpointUrl: String, requestBody: String) {
        transport.send(
            attemptId = attemptId,
            endpointUrl = endpointUrl,
            requestBody = requestBody,
            onStreamData = { id, data ->
                try {
                    nativeOnStreamData(id, data)
                } catch (_: Throwable) {
                    // JNI 回调异常不影响后续流式数据与终态。
                }
            },
            callback = { id, resultJson ->
                try {
                    nativeOnResult(id, resultJson)
                } catch (_: Throwable) {
                    // JNI 回调异常不回传异常正文，也不影响传输终态。
                }
            },
        )
    }

    external fun nativeOnStreamData(attemptId: Long, data: String)
    external fun nativeOnResult(attemptId: Long, resultJson: String)
}
