package org.ts6mobile.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.PairedChatTestData.Epoch
import org.ts6mobile.app.PairedChatTestData.ProofBytes
import org.ts6mobile.app.PairedChatTestData.Request
import org.ts6mobile.app.PairedChatTestData.isWiped

class PairedChatAdmissionTest {
    @Test
    fun validProofsAreWipedAndProjectTheVerifiedMutedPair() {
        val native = PairedChatFakeAttempt()
        val peerProof = ByteArray(ProofBytes) { 5 }
        val current = checkNotNull(preparePairedChat(native, Epoch, Request, { local, _ ->
            assertTrue(local === native.proof)
            peerProof
        }) { false })
        assertTrue(native.proof.isWiped())
        assertTrue(peerProof.isWiped())
        assertEquals(1, native.proofReads.get())
        assertEquals(1, native.binds.get())
        assertEquals(1, native.readyReads.get())
        assertTrue(current.session.muted)
        assertTrue(current.isolatedPairEnabled)
        val admission = checkNotNull(current.admission)
        assertEquals(Epoch, admission.placement.scope.epoch)
        assertEquals(4L, admission.placement.scope.channel.value)
        assertEquals(7L, admission.placement.local.value)
        assertEquals(9L, admission.placement.verifiedRemote.value)
        assertEquals(Request, admission.requestId)
    }
}
