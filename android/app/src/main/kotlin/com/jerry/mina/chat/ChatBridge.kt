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
    private val transport = ChatTransport(settingsSnapshot = { serviceId -> store.serviceSnapshot(serviceId) })

    fun settingsSummary(): String = try {
        store.summary()
    } catch (_: Throwable) {
        "{\"state\":\"unreadable\"}"
    }

    fun saveSettings(requestJson: String): String = try {
        store.save(requestJson)
    } catch (_: Throwable) {
        "{\"ok\":false,\"error\":\"unknown\"}"
    }

    fun selectRole(roleId: Long, settingsVersion: Long): String = try {
        store.selectRole(roleId, settingsVersion)
    } catch (_: Throwable) {
        "{\"ok\":false,\"error\":\"unknown\"}"
    }

    fun recheckSettings(): String = try {
        store.recheckSettings()
    } catch (_: Throwable) {
        "{\"state\":\"unreadable\"}"
    }

    fun readProfile(): String = try {
        store.readProfile()
    } catch (_: Throwable) {
        "{\"state\":\"unreadable\"}"
    }

    fun saveProfile(requestJson: String): String = try {
        store.saveProfile(requestJson)
    } catch (_: Throwable) {
        "{\"ok\":false,\"error\":\"unknown\"}"
    }

    fun send(
        requestId: Long,
        attemptId: Long,
        clearGeneration: Long,
        roleId: Long,
        serviceId: Long,
        credentialVersion: Long,
        endpointUrl: String,
        requestBody: String,
    ) {
        transport.send(
            requestId = requestId,
            attemptId = attemptId,
            clearGeneration = clearGeneration,
            roleId = roleId,
            serviceId = serviceId,
            credentialVersion = credentialVersion,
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

    fun revokeWrites(upToGeneration: Long, roleIdsCsv: String?, timeoutMs: Long): Boolean {
        val roleIds = parseRoleIdsCsv(roleIdsCsv) ?: return false
        return try {
            transport.revokeWrites(upToGeneration, roleIds, timeoutMs)
        } catch (_: Throwable) {
            false
        }
    }

    external fun nativeOnStage(requestId: Long, stage: String)
    external fun nativeOnStreamData(requestId: Long, data: String)
    external fun nativeOnResult(requestId: Long, resultJson: String)
}

/** 解析按角色撤销的逗号分隔十进制 ID；null、空串、空项、非数字或溢出返回 null。 */
internal fun parseRoleIdsCsv(csv: String?): Set<Long>? {
    if (csv == null || csv.isEmpty()) return null
    val ids = LinkedHashSet<Long>()
    for (part in csv.split(',')) {
        if (part.isEmpty() || part.any { it !in '0'..'9' }) return null
        ids += part.toLongOrNull() ?: return null
    }
    return ids
}
