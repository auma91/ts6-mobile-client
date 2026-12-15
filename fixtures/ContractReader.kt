// JVM conformance reader for synthetic Rust traces. No Android dependencies.
import java.io.File

private data class Cursor(val epoch: ULong, val revision: ULong)

private fun verify(version: Int, trace: List<List<String>>) {
    val expected = File("fixtures/session-v$version.tsv").readLines()
        .drop(1).map { it.split('\t').drop(4) }
    check(trace.size == expected.size * 2) { "Missing or extra v$version snapshots" }
    for (pass in trace.chunked(expected.size)) {
        var cursor = Cursor(0u, 0u)
        pass.forEachIndexed { index, row ->
            check(row == expected[index]) { "Snapshot mismatch v$version row ${index + 2}" }
            val offset = if (version == 1) 0 else 1
            val next = Cursor(row[offset].toULong(), row[offset + 1].toULong())
            check(next.epoch >= cursor.epoch)
            check(next.revision in cursor.revision..cursor.revision + 1u)
            if (version == 2) {
                val (permission, open, deafened) = row[8].toList()
                val share = row[9]
                if (open == '1') {
                    check(permission == '1' && deafened == '0' && row[7][0] == '+')
                }
                if (share != "off") check(row[7][1] == '+')
                if (row[3] != "ready" || next.epoch != cursor.epoch) {
                    check(open == '0' && share == "off")
                }
                if (row[0] != "0") check(next == cursor)
            }
            cursor = next
        }
    }
    println("Kotlin verified v$version twice (${expected.size} steps)")
}

fun main() {
    val traces = generateSequence(::readlnOrNull).map { it.split('\t') }.groupBy(
        keySelector = { it.first().toInt() },
        valueTransform = { it.drop(1) },
    )
    check(traces.keys == setOf(1, 2))
    traces.forEach { (version, rows) -> verify(version, rows) }
}
