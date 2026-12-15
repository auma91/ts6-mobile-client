// JVM conformance reader for synthetic Rust traces. No Android dependencies.
import java.io.File

private data class Cursor(val epoch: ULong, val revision: ULong)

private val evidenceCodes = setOf("1", "2", "3")
private val reasonCodes = setOf("1", "2")

private fun isAvailable(encoded: String): Boolean {
    val fields = encoded.split(':')
    return when (fields.first()) {
        "?" -> {
            check(fields.size == 1)
            false
        }
        "+" -> {
            check(fields.size == 2 && fields[1] in evidenceCodes)
            true
        }
        "!", "x" -> {
            check(fields.size == 3 && fields[1] in reasonCodes && fields[2] in evidenceCodes)
            false
        }
        else -> error("Invalid capability state")
    }
}

private fun verifyGates(version: Int, phase: String, permissions: String, audio: String, share: String) {
    val (talkAvailable, broadcastAvailable) = if (version >= 4) {
        val capabilities = permissions.split(',')
        check(capabilities.size == 2)
        capabilities.map(::isAvailable)
    } else {
        permissions.map { it == '+' }
    }
    val (permission, open, deafened) = audio.toList()
    if (open == '1') {
        check(permission == '1' && deafened == '0' && talkAvailable)
    }
    if (share != "off") check(broadcastAvailable)
    if (phase != "ready") check(open == '0' && share == "off")
}

private fun verifyDeltas(version: Int, cursor: Cursor, next: Cursor, row: List<String>) {
    val encoded = row[14]
    if (next.epoch != cursor.epoch) {
        check(next.revision == cursor.revision + 1u)
        check(encoded == if (cursor.epoch == 0uL) "-" else "resync")
        return
    }
    val deltas = if (encoded == "-") emptyList() else encoded.split('|')
    check(next.revision == cursor.revision + deltas.size.toULong())
    deltas.forEachIndexed { index, delta ->
        val fields = delta.split('~')
        check(fields.size == 10)
        check(fields[0].toULong() == cursor.revision + index.toULong() + 1u)
        verifyGates(version, fields[1], fields[4], fields[5], fields[6])
        if (index == deltas.lastIndex) {
            // Deltas include the tree revision. Tree rows are fetched separately.
            check(fields == row.subList(2, 6) + row.subList(7, 13))
        }
    }
}

private fun verify(version: Int, trace: List<List<String>>) {
    val label = if (version >= 3) "steps and transitions" else "steps"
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
            when (version) {
                1 -> check(next.revision in cursor.revision..cursor.revision + 1u)
                2 -> check(next.revision >= cursor.revision)
                3, 4 -> verifyDeltas(version, cursor, next, row)
            }
            if (version >= 2) {
                verifyGates(version, row[3], row[7], row[8], row[9])
                if (next.epoch != cursor.epoch) check(row[8][1] == '0' && row[9] == "off")
            }
            cursor = next
        }
    }
    println("Kotlin verified v$version twice (${expected.size} $label)")
}

fun main() {
    val traces = generateSequence(::readlnOrNull).map { it.split('\t') }.groupBy(
        keySelector = { it.first().toInt() },
        valueTransform = { it.drop(1) },
    )
    check(traces.keys == setOf(1, 2, 3, 4))
    traces.forEach { (version, rows) -> verify(version, rows) }
}
