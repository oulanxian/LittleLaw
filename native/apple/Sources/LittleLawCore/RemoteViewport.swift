import CoreGraphics
import Foundation

/// 画面绘制、平移和输入都使用同一个可见矩形。
public struct RemoteViewport: Equatable, Sendable {
    public let bounds: CGSize
    public let fitted: CGSize
    public let zoom: CGFloat

    public init(bounds: CGSize, image: CGSize, zoom: CGFloat) {
        self.bounds = bounds
        self.zoom = min(5, max(1, zoom))
        guard image.width > 0, image.height > 0, bounds.width > 0, bounds.height > 0 else {
            fitted = .zero
            return
        }
        let scale = min(bounds.width / image.width, bounds.height / image.height)
        fitted = CGSize(width: image.width * scale, height: image.height * scale)
    }

    public func clamped(_ pan: CGSize) -> CGSize {
        let x = max(0, (fitted.width * zoom - bounds.width) / 2)
        let y = max(0, (fitted.height * zoom - bounds.height) / 2)
        return CGSize(width: min(x, max(-x, pan.width)), height: min(y, max(-y, pan.height)))
    }

    public func normalized(_ point: CGPoint, pan: CGSize, continuing: Bool = false) -> CGPoint? {
        guard fitted.width > 0, fitted.height > 0 else { return nil }
        let offset = clamped(pan)
        let x = (point.x - bounds.width / 2 - offset.width) / (fitted.width * zoom) + 0.5
        let y = (point.y - bounds.height / 2 - offset.height) / (fitted.height * zoom) + 0.5
        guard continuing || ((0...1).contains(x) && (0...1).contains(y)) else { return nil }
        return CGPoint(x: min(1, max(0, x)), y: min(1, max(0, y)))
    }
}
