package dev.littlelaw.android.core

import android.graphics.Bitmap
import android.graphics.Color
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.EncodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel

/**
 * QR 编解码(ZXing core 纯 Java):「我的二维码」生成 + 相机帧/
 * 导入图片解码。LLQ3 分片帧含 base45 空格,编码必须原样保留,
 * 故不用任何 trim;纠错级别 M 与分片低密度口径一致。
 */
object QrCodec {

    /** 文本 -> QR Bitmap(白底黑码,含静区);内容过长抛 ZXing 异常带原因。 */
    fun encode(text: String, sizePx: Int = 720): Bitmap {
        val hints = mapOf(
            EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M,
            EncodeHintType.MARGIN to 2,
            EncodeHintType.CHARACTER_SET to "UTF-8",
        )
        val matrix = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
        val bitmap = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888)
        val pixels = IntArray(sizePx * sizePx)
        for (y in 0 until sizePx) {
            for (x in 0 until sizePx) {
                pixels[y * sizePx + x] = if (matrix.get(x, y)) Color.BLACK else Color.WHITE
            }
        }
        bitmap.setPixels(pixels, 0, sizePx, 0, 0, sizePx, sizePx)
        return bitmap
    }

    /** 导入图片解码;无码/解不出返回 null(不抛,调用方给明确提示)。 */
    fun decode(bitmap: Bitmap): String? {
        val width = bitmap.width
        val height = bitmap.height
        if (width <= 0 || height <= 0) return null
        val pixels = IntArray(width * height)
        bitmap.getPixels(pixels, 0, width, 0, 0, width, height)
        val source = RGBLuminanceSource(width, height, pixels)
        return decodeSource(source)
    }

    /**
     * 相机 YUV_420_888 的 Y 平面解码:[yBytes] 已按行跨度紧凑拷贝
     * (width*height),[rotationDegrees] 为传感器方向,解码前旋转
     * 到正向。解不出返回 null(逐帧调用,失败是常态不抛)。
     */
    fun decodeYPlane(
        yBytes: ByteArray,
        width: Int,
        height: Int,
        rotationDegrees: Int,
    ): String? {
        if (yBytes.size < width * height) return null
        val (data, w, h) = when (rotationDegrees % 360) {
            90 -> Triple(rotate90(yBytes, width, height), height, width)
            180 -> Triple(rotate180(yBytes, width, height), width, height)
            270 -> Triple(rotate270(yBytes, width, height), height, width)
            else -> Triple(yBytes, width, height)
        }
        val source = PlanarYUVLuminanceSource(data, w, h, 0, 0, w, h, false)
        return decodeSource(source)
    }

    private fun decodeSource(source: com.google.zxing.LuminanceSource): String? {
        val hints = mapOf(
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
            DecodeHintType.TRY_HARDER to true,
        )
        val reader = MultiFormatReader()
        return try {
            reader.decode(BinaryBitmap(HybridBinarizer(source)), hints).text
        } catch (e: Exception) {
            // NotFound/Checksum/Format 都是「这一帧没读出码」。
            try {
                reader.decode(
                    BinaryBitmap(
                        com.google.zxing.common.GlobalHistogramBinarizer(source),
                    ),
                    hints,
                ).text
            } catch (e2: Exception) {
                null
            }
        } finally {
            reader.reset()
        }
    }

    private fun rotate90(src: ByteArray, w: Int, h: Int): ByteArray {
        val out = ByteArray(w * h)
        for (y in 0 until h) {
            for (x in 0 until w) {
                out[x * h + (h - 1 - y)] = src[y * w + x]
            }
        }
        return out
    }

    private fun rotate180(src: ByteArray, w: Int, h: Int): ByteArray {
        val out = ByteArray(w * h)
        for (i in 0 until w * h) out[w * h - 1 - i] = src[i]
        return out
    }

    private fun rotate270(src: ByteArray, w: Int, h: Int): ByteArray {
        val out = ByteArray(w * h)
        for (y in 0 until h) {
            for (x in 0 until w) {
                out[(w - 1 - x) * h + y] = src[y * w + x]
            }
        }
        return out
    }
}
