package com.jerry.mina.update

import org.json.JSONException
import java.io.IOException

internal class NoRelease : IOException()

internal object UpdateFailure {
    const val NOT_FOUND = "暂未找到已发布的更新文件"
    const val INVALID = "更新信息或安装包校验失败，已停止更新"
    const val GENERAL = "更新失败，请检查网络和剩余存储空间后重试"

    fun message(error: Throwable): String = when (error) {
        is NoRelease -> NOT_FOUND
        is IllegalArgumentException, is JSONException -> INVALID
        else -> GENERAL
    }
}
