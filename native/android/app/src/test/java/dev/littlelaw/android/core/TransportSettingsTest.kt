package dev.littlelaw.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * transport 配置纯逻辑单测。只测不依赖 Android/org.json 的部分
 * (本地 JVM 单测里 org.json 是桩,toJson/持久化留真机联调)。
 * 未运行:编写环境无 JDK,见 README 未验证项。
 */
class TransportSettingsTest {
    @Test
    fun defaultsEnableTransportAndDiscovery() {
        val settings = TransportSettings()
        assertTrue(settings.enabled)
        assertTrue(settings.discoveryEnabled)
        assertEquals(TransportSettings.DEFAULT_RENDEZVOUS_URL, settings.normalizedRendezvousUrl)
        assertNull(settings.validationError())
    }

    @Test
    fun rendezvousUrlValidation() {
        assertNull(
            TransportSettings(rendezvousUrl = "wss://relay.example.com/ws")
                .validationError(),
        )
        assertNull(
            TransportSettings(rendezvousUrl = "ws://192.168.1.10:8080")
                .validationError(),
        )
        assertNotNull(
            TransportSettings(rendezvousUrl = "https://relay.example.com")
                .validationError(),
        )
        assertNotNull(TransportSettings(rendezvousUrl = "wss://").validationError())
        assertNotNull(
            TransportSettings(rendezvousUrl = "relay.example.com")
                .validationError(),
        )
    }

    @Test
    fun rendezvousUrlIsTrimmed() {
        assertEquals(
            "wss://relay.example.com/ws",
            TransportSettings(rendezvousUrl = "  wss://relay.example.com/ws ")
                .normalizedRendezvousUrl,
        )
    }
}
