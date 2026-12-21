import CoreGraphics
import Foundation
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// 图片降采样管线：高清图卡顿的根因是此前气泡/预览在
/// 主线程 UIImage(contentsOfFile:) / NSImage(contentsOf:)
/// 整图解码（几千万像素原图每次 body 求值都重解）。
/// 现在统一走 ImageIO 缩略图降采样：
/// - CGImageSourceCreateThumbnailAtIndex 按显示尺寸
///   （maxPixel）解码，内存与耗时只跟显示尺寸走；
/// - 后台并发队列解码，主线程只收 CGImage；
/// - NSCache 按「路径+尺寸+文件 mtime/大小」缓存，
///   同图同尺寸只解一次，内存压力时系统自动回收。
enum ImageDownsampler {
    private final class Box {
        let image: CGImage
        init(_ image: CGImage) { self.image = image }
    }

    private static let cache: NSCache<NSString, Box> = {
        let cache = NSCache<NSString, Box>()
        // 约 96MB 像素预算（cost 按宽*高*4 记），
        // 预览大图几张 + 气泡缩略图一屏足够。
        cache.totalCostLimit = 96 * 1024 * 1024
        cache.countLimit = 240
        return cache
    }()

    private static let decodeQueue = DispatchQueue(
        label: "cc.joywiki.littlelaw.imagedecode",
        qos: .userInitiated, attributes: .concurrent)

    /// 同步取缓存（命中才返回，不解码）。body 里先查它，
    /// 命中直接渲染零闪烁；未命中走 load 异步补。
    static func cached(url: URL, maxPixel: Int) -> CGImage? {
        cache.object(forKey: key(url: url, maxPixel: maxPixel))?.image
    }

    /// 后台降采样解码；同一 key 并发请求各自解码后
    /// 后写覆盖缓存（解码本身便宜到可接受，不做去重锁）。
    static func load(url: URL, maxPixel: Int) async -> CGImage? {
        if let hit = cached(url: url, maxPixel: maxPixel) {
            return hit
        }
        let cacheKey = key(url: url, maxPixel: maxPixel)
        return await withCheckedContinuation { continuation in
            decodeQueue.async {
                let image = decode(url: url, maxPixel: maxPixel)
                if let image {
                    cache.setObject(
                        Box(image), forKey: cacheKey,
                        cost: image.width * image.height * 4)
                }
                continuation.resume(returning: image)
            }
        }
    }

    /// 内存数据版（通话视频帧 JPEG 等）：按调用方给的
    /// key 缓存最新一帧即可，帧本身已是显示尺寸量级，
    /// 降采样上限只防异常大帧拖垮主线程。
    static func decode(data: Data, maxPixel: Int) -> CGImage? {
        guard let source = CGImageSourceCreateWithData(
            data as CFData, nil) else { return nil }
        return thumbnail(source: source, maxPixel: maxPixel)
    }

    static func load(data: Data, maxPixel: Int) async -> CGImage? {
        await withCheckedContinuation { continuation in
            decodeQueue.async {
                continuation.resume(
                    returning: decode(data: data, maxPixel: maxPixel))
            }
        }
    }

    private static func key(url: URL, maxPixel: Int) -> NSString {
        // mtime+size 入 key：文件被同名覆盖（重收/解密导出）
        // 后旧缓存自然失效，不显示过期图。
        let values = try? url.resourceValues(
            forKeys: [.contentModificationDateKey, .fileSizeKey])
        let stamp = values?.contentModificationDate?
            .timeIntervalSince1970 ?? 0
        let size = values?.fileSize ?? 0
        return "\(url.path)|\(maxPixel)|\(stamp)|\(size)" as NSString
    }

    private static func decode(url: URL, maxPixel: Int) -> CGImage? {
        let sourceOptions: [CFString: Any] = [
            kCGImageSourceShouldCache: false
        ]
        guard let source = CGImageSourceCreateWithURL(
            url as CFURL, sourceOptions as CFDictionary) else {
            return nil
        }
        return thumbnail(source: source, maxPixel: maxPixel)
    }

    private static func thumbnail(
        source: CGImageSource, maxPixel: Int
    ) -> CGImage? {
        let options: [CFString: Any] = [
            // FromImageAlways：即使文件自带小缩略图也按
            // maxPixel 从原图降采样，画质/尺寸可控；
            // WithTransform 应用 EXIF 方向（手机竖拍不躺倒）；
            // ShouldCacheImmediately 在本后台队列完成解码，
            // 不把解码推迟到主线程绘制时。
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: max(16, maxPixel),
        ]
        return CGImageSourceCreateThumbnailAtIndex(
            source, 0, options as CFDictionary)
    }
}

/// 降采样图片视图：先查缓存同步渲染，未命中后台解码
/// 后补上（占位灰块，不阻塞滚动）。maxPixel 由调用方
/// 按显示尺寸×倍率给（气泡 720、预览 2048 量级）。
struct DownsampledImageView: View {
    let url: URL
    var maxPixel: Int
    var contentMode: ContentMode = .fit
    /// 深色背景（全屏预览）占位不铺灰，只转菊花。
    var darkBackground: Bool = false
    @State private var image: CGImage?
    @State private var failed = false

    var body: some View {
        Group {
            if let image {
                Image(decorative: image, scale: 1)
                    .resizable()
                    .aspectRatio(contentMode: contentMode)
            } else if failed {
                Image(systemName: "photo")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if darkBackground {
                ProgressView()
                    .controlSize(.small)
                    .tint(.white)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                Color.secondary.opacity(0.10)
                    .overlay {
                        ProgressView().controlSize(.small)
                    }
            }
        }
        .task(id: "\(url.path)|\(maxPixel)") {
            if let hit = ImageDownsampler.cached(
                url: url, maxPixel: maxPixel) {
                image = hit
                failed = false
                return
            }
            // 切图/尺寸档位变化时保留旧图垫底，避免闪白；
            // 首次无图才走占位。
            let loaded = await ImageDownsampler.load(
                url: url, maxPixel: maxPixel)
            guard !Task.isCancelled else { return }
            if let loaded {
                image = loaded
                failed = false
            } else if image == nil {
                failed = true
            }
        }
    }
}

/// JPEG 编码与缩放工具（通话摄像头帧 JPEG 上行用
/// encode；被控截屏只用 scale 缩放后走 WebRTC H264）。
/// 全部纯 CoreGraphics/ImageIO，双平台同代码；
/// 调用方保证在后台队列执行，不占主线程。
enum JPEGEncoder {
    /// CGImage 缩到 maxWidth 内（等比，不放大）后编 JPEG。
    /// 返回 (数据, 实际宽, 实际高) 供帧头填写。
    static func encode(
        _ image: CGImage, maxWidth: Int, quality: Double
    ) -> (data: Data, width: Int, height: Int)? {
        let scaled = scale(image, maxWidth: maxWidth) ?? image
        let data = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(
            data, UTType.jpeg.identifier as CFString, 1, nil) else {
            return nil
        }
        let options: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: quality
        ]
        CGImageDestinationAddImage(
            destination, scaled, options as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return (data as Data, scaled.width, scaled.height)
    }

    /// 等比缩到 maxWidth；已不宽于上限返回 nil（用原图）。
    static func scale(_ image: CGImage, maxWidth: Int) -> CGImage? {
        guard maxWidth > 0, image.width > maxWidth else { return nil }
        let ratio = Double(maxWidth) / Double(image.width)
        let width = maxWidth
        let height = max(1, Int(Double(image.height) * ratio))
        guard let context = CGContext(
            data: nil, width: width, height: height,
            bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { return nil }
        context.interpolationQuality = .medium
        context.draw(
            image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return context.makeImage()
    }
}
