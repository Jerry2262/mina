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

    fun send(
        requestId: Long,
        attemptId: Long,
        clearGeneration: Long,
        endpointUrl: String,
        requestBody: String,
    ) {
        transport.send(
            requestId = requestId,
            attemptId = attemptId,
            clearGeneration = clearGeneration,
            endpointUrl = endpointUrl,
            requestBody = requestBody,
            onStage = { id, stage ->
                try {
                    nativeOnStage(id, stage)
                } catch (_: Throwable) {
                    // JNI 回调异常不影响阶段证据与终态。
                }
            },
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

    /** 兼容旧调用：默认清除代次 1。 */
    fun send(requestId: Long, attemptId: Long, endpointUrl: String, requestBody: String) {
        send(requestId, attemptId, CHAT_DEFAULT_CLEAR_GENERATION, endpointUrl, requestBody)
    }

    fun revokeWrites(upToGeneration: Long, timeoutMs: Long): Boolean =
        transport.revokeWrites(upToGeneration, timeoutMs)

    external fun nativeOnStage(requestId: Long, stage: String)
    external fun nativeOnStreamData(requestId: Long, data: String)
    external fun nativeOnResult(requestId: Long, resultJson: String)
}
