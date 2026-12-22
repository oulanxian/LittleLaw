package dev.littlelaw.android.remote

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class RemoteTouchTest {
    @Test fun fittedVideoRejectsLetterboxAndMissingFrames() {
        assertNull(RemoteBounds.fit(100, 100, 0, 50))
        val b = RemoteBounds.fit(200, 200, 200, 100)!!
        assertNull(b.point(10f, 49f))
        assertEquals(0f to 0f, b.point(0f, 50f))
        assertEquals(0.5f to 0.5f, b.point(100f, 100f))
        assertEquals(1f to 1f, b.point(200f, 150f))
        assertNull(b.point(200f, 151f))
    }

    @Test fun touchpadUsesVideoScaleAndClampsToScreen() {
        val b = RemoteBounds.fit(300, 100, 100, 200)!!
        assertNull(b.point(124f, 50f))
        assertEquals(0.75f to 0.75f, b.move(0.5f to 0.5f, 12.5f, 25f))
        assertEquals(0f to 1f, b.move(0.5f to 0.5f, -300f, 300f))
    }

    @Test fun viewportPanKeepsLetterboxAndCoordinatesAligned() {
        val fit = RemoteBounds.fit(320, 640, 1920, 1080)!!
        val b = fit.transformed(2f, 999f, 999f)
        assertEquals(0f to 0.5f, b.point(0f, 320f))
        assertEquals(0.5f to 0.5f, b.point(320f, 320f))
        assertNull(b.point(20f, 40f))
        assertEquals(fit, fit.transformed(0.1f, 100f, 200f))
        val rotated = RemoteBounds.fit(640, 320, 1080, 1920)!!.transformed(2f, -999f, -999f)
        assertEquals(0.5f to 1f, rotated.point(320f, 320f))
    }

    @Test fun scrollAccumulatesMotionAndChangesDirection() {
        val wheel = WheelSteps(20f)
        assertEquals(0, wheel.consume(15f))
        assertEquals(1, wheel.consume(10f))
        assertEquals(-1, wheel.consume(-25f))
        assertEquals(8, wheel.consume(900f))
        assertEquals(0, wheel.consume(0f))
    }
}
