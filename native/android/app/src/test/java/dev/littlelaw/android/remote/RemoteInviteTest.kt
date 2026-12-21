package dev.littlelaw.android.remote

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteInviteTest {
    private val invite = RemoteInvite.arm(
        peerId = "dev-a",
        peerName = "桌面",
        grantInput = true,
        grantClipboard = true,
        grantFile = false,
        nowMs = 1_000_000L,
    )

    @Test
    fun onlyInvitedPeerAutoGrants() {
        assertNull(
            invite.autoGrant(
                "dev-other", 1_000_000L,
                requestedKnown = true,
                requestedInput = true,
                requestedClipboard = true,
                requestedFile = true,
            ),
        )
        val grant = invite.autoGrant(
            "dev-a", 1_000_000L,
            requestedKnown = true,
            requestedInput = true,
            requestedClipboard = true,
            requestedFile = true,
        )
        assertEquals(RemoteInvite.Grant(true, true, false), grant)
    }

    @Test
    fun grantIsIntersectionWithRequest() {
        // 对方只申请查看:预授权的操作/剪贴板不硬塞。
        val grant = invite.autoGrant(
            "dev-a", 1_000_000L,
            requestedKnown = true,
            requestedInput = false,
            requestedClipboard = false,
            requestedFile = false,
        )
        assertEquals(RemoteInvite.Grant(false, false, false), grant)
    }

    @Test
    fun unknownRequestFallsBackToArmedGrant() {
        val grant = invite.autoGrant(
            "dev-a", 1_000_000L,
            requestedKnown = false,
            requestedInput = false,
            requestedClipboard = false,
            requestedFile = false,
        )
        assertEquals(RemoteInvite.Grant(true, true, false), grant)
    }

    @Test
    fun expiredInviteDoesNotAutoGrant() {
        val at = 1_000_000L + RemoteInvite.TTL_MS
        assertTrue(invite.isExpired(at))
        assertNull(
            invite.autoGrant(
                "dev-a", at,
                requestedKnown = false,
                requestedInput = true,
                requestedClipboard = true,
                requestedFile = true,
            ),
        )
    }

    @Test
    fun inviteMessageNamesActionAndGrant() {
        val text = RemoteInvite.inviteMessage(invite)
        assertTrue(text.contains("分享我的屏幕"))
        assertTrue(text.contains("请求控制"))
        assertTrue(text.contains("查看屏幕、操作、剪贴板"))
        assertTrue(text.contains("10 分钟"))
    }
}
