package dev.littlelaw.android.remote

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteGateTest {
    private var now = 1_000_000L
    private val gate = RemoteGate(nowMs = { now })
    private val paired = listOf(
        RemoteGate.PairedPeer("dev-a", "桌面", "abcd1234ef"),
    )

    @Test
    fun unpairedPeerIsRejected() {
        val result = gate.request("dev-stranger", paired)
        assertTrue(result is RemoteGate.Result.Rejected)
        assertEquals(
            RemoteGate.RejectReason.NOT_PAIRED,
            (result as RemoteGate.Result.Rejected).reason,
        )
        assertEquals(RemoteGate.State.Idle, gate.state)
    }

    @Test
    fun pairedRequestNeedsApprovalBeforeInject() {
        assertEquals(RemoteGate.Result.Ok, gate.request("dev-a", paired))
        assertTrue(gate.state is RemoteGate.State.Pending)
        // 未批准前注入必须被拒
        val early = gate.checkInject("anything")
        assertTrue(early is RemoteGate.Result.Rejected)

        assertEquals(RemoteGate.Result.Ok, gate.approve())
        val sessionId = gate.activeSessionId()!!
        assertEquals(RemoteGate.Result.Ok, gate.checkInject(sessionId))
        // 伪造/旧 sessionId 被拒
        assertTrue(gate.checkInject("sess-fake") is RemoteGate.Result.Rejected)
    }

    @Test
    fun approvalWindowExpires() {
        gate.request("dev-a", paired)
        now += 61_000
        val result = gate.approve()
        assertTrue(result is RemoteGate.Result.Rejected)
        assertEquals(
            RemoteGate.RejectReason.EXPIRED,
            (result as RemoteGate.Result.Rejected).reason,
        )
        assertEquals(RemoteGate.State.Idle, gate.state)
    }

    @Test
    fun disconnectBlocksFurtherInject() {
        gate.request("dev-a", paired)
        gate.approve()
        val sessionId = gate.activeSessionId()!!
        gate.disconnect()
        assertTrue(gate.checkInject(sessionId) is RemoteGate.Result.Rejected)
    }

    @Test
    fun unattendedStillNeedsPasswordVerification() {
        gate.unattendedEnabled = true
        // 开了无人值守但密码未校验:仍走弹窗批准
        gate.request("dev-a", paired, unattendedPasswordVerified = false)
        assertTrue(gate.state is RemoteGate.State.Pending)
        gate.disconnect()
        // 密码校验通过才直达 Active
        gate.request("dev-a", paired, unattendedPasswordVerified = true)
        assertTrue(gate.state is RemoteGate.State.Active)
    }

    @Test
    fun secondRequestWhileBusyIsRejected() {
        gate.request("dev-a", paired)
        val result = gate.request("dev-a", paired)
        assertTrue(result is RemoteGate.Result.Rejected)
        assertEquals(
            RemoteGate.RejectReason.BUSY,
            (result as RemoteGate.Result.Rejected).reason,
        )
    }
}
