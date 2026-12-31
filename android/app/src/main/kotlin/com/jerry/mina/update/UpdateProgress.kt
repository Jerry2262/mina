package com.jerry.mina.update

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

internal data class DownloadProgress(val downloaded: Long, val total: Long) {
    init {
        require(downloaded >= 0) { "downloaded must not be negative" }
        require(total > 0) { "total must be positive" }
        require(downloaded <= total) { "downloaded must not exceed total" }
    }

    val percent: Int get() = ((downloaded * 100) / total).toInt().coerceIn(0, 100)
}

/** 同一时刻只允许一个更新任务；忙时重复点击在 begin() 被拒绝，任务结束或失败后释放。 */
internal class UpdateGate {
    var busy: Boolean = false
        private set

    fun begin(): Boolean {
        if (busy) return false
        busy = true
        return true
    }

    fun end() {
        busy = false
    }
}

/**
 * 下载进度节流：只在真实字节增长且满足间隔时发布，最终字节必须发布；
 * 旧尝试、回退和重复字节一律丢弃。
 */
internal class ProgressGate(
    private val intervalNanos: Long = 100_000_000L,
) {
    private var attempt = -1L
    private var total = 0L
    private var lastBytes = -1L
    private var lastAt = 0L
    private var emitted = false

    fun begin(attemptId: Long, total: Long) {
        require(total > 0) { "total must be positive" }
        attempt = attemptId
        this.total = total
        lastBytes = -1L
        lastAt = 0L
        emitted = false
    }

    fun offer(attemptId: Long, downloaded: Long, nowNanos: Long): DownloadProgress? {
        if (attemptId != attempt || total <= 0) return null
        val clamped = downloaded.coerceIn(0L, total)
        if (clamped <= lastBytes) return null
        val done = clamped >= total
        if (!done && emitted && nowNanos - lastAt < intervalNanos) return null
        emitted = true
        lastBytes = clamped
        lastAt = nowNanos
        return DownloadProgress(clamped, total)
    }
}

/**
 * 合并主线程状态：最多保留一个待执行的界面回调，只交付最新值，
 * 避免进度回调在消息队列里堆积或旧值覆盖新值。
 */
internal class LatestState<T>(
    private val post: (Runnable) -> Unit,
    private val deliver: (T) -> Unit,
) {
    private val latest = AtomicReference<T?>(null)
    private val scheduled = AtomicBoolean(false)

    fun publish(value: T) {
        latest.set(value)
        schedule()
    }

    private fun schedule() {
        if (scheduled.compareAndSet(false, true)) {
            post(Runnable { drain() })
        }
    }

    private fun drain() {
        val value = latest.getAndSet(null)
        try {
            if (value != null) deliver(value)
        } finally {
            scheduled.set(false)
            if (latest.get() != null) schedule()
        }
    }
}
