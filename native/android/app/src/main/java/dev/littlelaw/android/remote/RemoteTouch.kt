package dev.littlelaw.android.remote

/** Visible video bounds in local pixels. The black bars are not remote input. */
internal data class RemoteBounds(val left: Float, val top: Float, val width: Float, val height: Float) {
    fun point(x: Float, y: Float): Pair<Float, Float>? {
        val u = (x - left) / width
        val v = (y - top) / height
        return if (u in 0f..1f && v in 0f..1f) u to v else null
    }

    fun move(from: Pair<Float, Float>, dx: Float, dy: Float) =
        (from.first + dx / width).coerceIn(0f, 1f) to
            (from.second + dy / height).coerceIn(0f, 1f)

    /** Drawing and touches must use the same transformed video, including its bars. */
    fun transformed(zoom: Float, dx: Float, dy: Float): RemoteBounds {
        val z = zoom.coerceIn(1f, 5f)
        val halfW = left + width / 2
        val halfH = top + height / 2
        val limitX = (width * z / 2 - halfW).coerceAtLeast(0f)
        val limitY = (height * z / 2 - halfH).coerceAtLeast(0f)
        return RemoteBounds(halfW - width * z / 2 + dx.coerceIn(-limitX, limitX),
            halfH - height * z / 2 + dy.coerceIn(-limitY, limitY), width * z, height * z)
    }

    companion object {
        fun fit(w: Int, h: Int, frameW: Int, frameH: Int): RemoteBounds? {
            if (minOf(w, h, frameW, frameH) <= 0) return null
            val scale = minOf(w.toFloat() / frameW, h.toFloat() / frameH)
            val width = frameW * scale
            val height = frameH * scale
            return RemoteBounds((w - width) / 2, (h - height) / 2, width, height)
        }
    }
}

internal class WheelSteps(private val pixelsPerStep: Float) {
    private var remainder = 0f
    init { require(pixelsPerStep > 0) }

    fun consume(dy: Float): Int {
        remainder += dy
        val steps = (remainder / pixelsPerStep).toInt()
        remainder -= steps * pixelsPerStep
        return steps.coerceIn(-8, 8)
    }
}
