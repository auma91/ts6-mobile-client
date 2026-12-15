// JVM conformance reader for synthetic Rust traces. No Android dependencies.
import java.io.File

private data class Cursor(val epoch: ULong, val revision: ULong)

private val evidenceCodes = setOf("1", "2", "3")
private val reasonCodes = setOf("1", "2")
private val moveRetryCodes = mapOf("1" to "1", "2" to "2", "3" to "2", "4" to "3", "5" to "4")
private val broadcastCodes = setOf("1", "2", "3", "4")

private fun receiptIdentity(encoded: String, epoch: ULong, allowBroadcast: Boolean = false): Pair<ULong, ULong> {
    val fields = encoded.split(':')
    check(fields.size in 4..6)
    val requestEpoch = fields[0].toULong()
    val request = fields[1].toULong()
    check(requestEpoch in 1uL..epoch && request != 0uL && fields[2].toULong() != 0uL)
    val status = fields[3]
    when (fields.size) {
        4 -> check(status in setOf("pending", "accepted", "denied", "uncertain", "aborted"))
        5 -> check(allowBroadcast && status == "broadcast" && (fields[4] in broadcastCodes || fields[4] == "5"))
        6 -> check(status == "denied" && moveRetryCodes[fields[4]] == fields[5])
    }
    return requestEpoch to request
}

private fun verifyOutcomes(version: Int, epoch: ULong, share: String, movement: String, broadcast: String) {
    if (movement != "-") receiptIdentity(movement, epoch)
    if (broadcast == "-") {
        check(share != "live")
        return
    }
    val fields = broadcast.split(':')
    check(fields.size == 3)
    val requestEpoch = fields[0].toULong()
    check(requestEpoch in 1uL..epoch && fields[1].toULong() != 0uL)
    check(fields[2] in broadcastCodes || (version >= 6 && fields[2] == "5"))
    if (share == "live") check(requestEpoch == epoch && fields[2] == "1")
}

private fun verifyTerminalReceipts(version: Int, encoded: String, epoch: ULong, latestBroadcast: String) {
    if (encoded == "-") return
    val receipts = encoded.split(',')
    val identities = receipts.map { receiptIdentity(it, epoch, allowBroadcast = version >= 6) }
    check(identities.size <= 64 && identities.toSet().size == identities.size)
    receipts.forEach { receipt ->
        val fields = receipt.split(':')
        check(fields[3] != "pending")
        if (latestBroadcast.startsWith("${fields[0]}:${fields[1]}:")) {
            check(fields[3] == "broadcast" && latestBroadcast == "${fields[0]}:${fields[1]}:${fields[4]}")
        }
    }
}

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
    val encoded = row.last()
    if (next.epoch != cursor.epoch) {
        check(next.revision == cursor.revision + 1u)
        check(encoded == if (cursor.epoch == 0uL) "-" else "resync")
        return
    }
    if (version >= 5 && encoded == "resync") {
        check(next.revision > cursor.revision + 64u)
        return
    }
    val deltas = if (encoded == "-") emptyList() else encoded.split('|')
    check(next.revision == cursor.revision + deltas.size.toULong())
    deltas.forEachIndexed { index, delta ->
        val fields = delta.split('~')
        check(fields.size == if (version >= 5) 11 else 10)
        check(fields[0].toULong() == cursor.revision + index.toULong() + 1u)
        verifyGates(version, fields[1], fields[4], fields[5], fields[6])
        if (version >= 5) verifyOutcomes(version, next.epoch, fields[6], fields[7], fields[10])
        if (index == deltas.lastIndex) {
            // Deltas include the tree revision. Tree rows are fetched separately.
            val viewEnd = if (version >= 5) 14 else 13
            check(fields == row.subList(2, 6) + row.subList(7, viewEnd))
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
                3, 4, 5, 6 -> verifyDeltas(version, cursor, next, row)
            }
            if (version >= 2) {
                verifyGates(version, row[3], row[7], row[8], row[9])
                if (next.epoch != cursor.epoch) check(row[8][1] == '0' && row[9] == "off")
            }
            if (version >= 5) {
                verifyOutcomes(version, next.epoch, row[9], row[10], row[13])
                verifyTerminalReceipts(version, row[14], next.epoch, row[13])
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
    check(traces.keys == setOf(1, 2, 3, 4, 5, 6))
    traces.forEach { (version, rows) -> verify(version, rows) }
}
