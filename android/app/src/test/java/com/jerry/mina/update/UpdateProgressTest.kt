package com.jerry.mina.update

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.ArrayDeque
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.LinkedBlockingQueue

class UpdateProgressTest {
    @Test fun downloadProgressDerivesPercentAndRejectsInvalidValues() {
        assertEquals(0, DownloadProgress(0, 100).percent)
        assertEquals(33, DownloadProgress(1, 3).percent)
        assertEquals(100, DownloadProgress(100, 100).percent)
        assertThrows(IllegalArgumentException::class.java) { DownloadProgress(101, 100) }
        assertThrows(IllegalArgumentException::class.java) { DownloadProgress(0, 0) }
        assertThrows(IllegalArgumentException::class.java) { DownloadProgress(-1, 100) }
    }

    @Test fun progressGateThrottlesKeepsMonotonicAndForcesFinal() {
        val gate = ProgressGate(intervalNanos = 100)
        gate.begin(1, 1_000)
        assertEquals(DownloadProgress(100, 1_000), gate.offer(1, 100, 0))
        assertNull(gate.offer(1, 200, 50))
        assertNull(gate.offer(1, 50, 120))
        assertEquals(DownloadProgress(300, 1_000), gate.offer(1, 300, 120))
        assertNull(gate.offer(1, 400, 150))
        assertEquals(DownloadProgress(1_000, 1_000), gate.offer(1, 1_000, 160))
        assertNull(gate.offer(1, 1_000, 300))
        assertNull(gate.offer(1, 1_001, 400))
    }

    @Test fun progressGateRejectsStaleAttemptsAndNeverExceedsTotal() {
        val gate = ProgressGate(intervalNanos = 100)
        gate.begin(2, 500)
        assertNull(gate.offer(1, 400, 0))
        assertEquals(DownloadProgress(400, 500), gate.offer(2, 400, 0))
        gate.begin(3, 100)
        assertEquals(DownloadProgress(100, 100), gate.offer(3, 200, 0))
        assertNull(gate.offer(2, 500, 100))
    }

    @Test fun latestStateCoalescesPendingUpdatesToNewestValue() {
        val posted = ArrayDeque<Runnable>()
        val delivered = mutableListOf<String>()
        val state = LatestState<String>(
            post = { posted.addLast(it) },
            deliver = { delivered += it },
        )
        state.publish("a")
        state.publish("b")
        state.publish("c")
        assertEquals(1, posted.size)
        posted.removeFirst().run()
        assertEquals(listOf("c"), delivered)
        assertEquals(0, posted.size)

        state.publish("d")
        assertEquals(1, posted.size)
        posted.removeFirst().run()
        assertEquals(listOf("c", "d"), delivered)
    }

    @Test fun latestStateReschedulesWhenValueArrivesDuringDelivery() {
        val posted = ArrayDeque<Runnable>()
        val delivered = mutableListOf<String>()
        lateinit var state: LatestState<String>
        state = LatestState(
            post = { posted.addLast(it) },
            deliver = { value ->
                delivered += value
                if (value == "a") state.publish("b")
            },
        )
        state.publish("a")
        assertEquals(1, posted.size)
        posted.removeFirst().run()
        assertEquals(listOf("a"), delivered)
        assertEquals(1, posted.size)
        posted.removeFirst().run()
        assertEquals(listOf("a", "b"), delivered)
        assertEquals(0, posted.size)
    }

    @Test fun latestStateCoalescesConcurrentPublishesAndEventuallyDeliversNewest() {
        val posted = LinkedBlockingQueue<Runnable>()
        val delivered = CopyOnWriteArrayList<Int>()
        val state = LatestState<Int>(
            post = { posted += it },
            deliver = { delivered += it },
        )
        val threads = (1..4).map { thread ->
            Thread {
                repeat(500) { index -> state.publish(thread * 1_000 + index) }
            }
        }
        threads.forEach { it.start() }
        threads.forEach { it.join(5_000) }
        assertTrue(threads.none { it.isAlive })
        assertEquals(1, posted.size)

        while (true) {
            val runnable = posted.poll() ?: break
            runnable.run()
        }
        assertTrue(delivered.isNotEmpty())
        state.publish(9_999)
        while (true) {
            val runnable = posted.poll() ?: break
            runnable.run()
        }
        assertEquals(9_999, delivered.last())
    }
}
