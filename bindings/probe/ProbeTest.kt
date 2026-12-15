package uniffi.ts6_probe

import kotlinx.coroutines.*

fun main() = runBlocking {
    withTimeout(90_000L) {
        check(liveProbes() == 0uL && waiting() == 0uL)
        val startHandles = uniffiContinuationHandleMap.size
        check(startHandles == 0)
        val probe = Probe()
        try {
            check(liveProbes() == 1uL)
            val start = probe.revision()
            var cursor = start
            var n = 0
            var batches = 0
            val began = System.nanoTime()
            while (n < 10_000) {
                val size = minOf(32, 10_000 - n)
                check(probe.publish(n.toULong() + 1uL, size.toUInt()))
                val target = cursor + size.toULong()
                while (cursor < target) {
                    val page = probe.read(cursor)
                    check(!page.closed && !page.resync && page.permissions.isNotEmpty())
                    check(page.revision == cursor + page.permissions.size.toULong())
                    for (item in page.permissions) {
                        n++
                        check(item == (n % 2 == 1))
                    }
                    cursor = page.revision
                    batches++
                }
                check(cursor == target)
            }
            check(cursor == start + 10000uL && cursor == probe.revision())
            println("ordered=$n batches=$batches elapsed_ms=" + (System.nanoTime() - began) / 1_000_000L)
            check(probe.publish(10001uL, 100u))
            val overflow = probe.read(cursor)
            check(overflow.resync && overflow.permissions.isEmpty() && overflow.revision == probe.revision())
            check(overflow.revision == start + 10100uL)
            println("resync=true revision=" + overflow.revision)
            var resumed = 0
            repeat(100) {
                val job = launch(start = CoroutineStart.UNDISPATCHED) {
                    probe.read(overflow.revision)
                    resumed++
                }
                withTimeout(5000L) { while (waiting() != 1uL) yield() }
                job.cancelAndJoin()
                // Cancellation retires the wait and invalidates its cursor.
                val recover = probe.read(overflow.revision)
                check(recover.resync && recover.revision == overflow.revision && !recover.closed)
                check(waiting() == 0uL)
                check(uniffiContinuationHandleMap.size == startHandles)
            }
            check(resumed == 0)
            println("cancelled=100 resumed=$resumed active=" + waiting())
            val pending = async(start = CoroutineStart.UNDISPATCHED) { probe.read(overflow.revision) }
            withTimeout(5000L) { while (waiting() != 1uL) yield() }
            val closed = probe.shutdown()
            check(pending.await().closed)
            check(probe.shutdown() == closed && probe.revision() == closed)
            check(!probe.publish(10101uL, 1u))
            check(probe.read(closed).closed)
        } finally {
            probe.close()
            probe.close()
        }
        check(waiting() == 0uL && liveProbes() == 0uL)
        check(uniffiContinuationHandleMap.size == startHandles)
        println("double_close=ok live=" + liveProbes() + " continuations=" + uniffiContinuationHandleMap.size)
    }
}
