import Foundation
import SwiftUI

/// Telegram 式富文本：与 Dart rich_text.dart 同数据模型。
/// entity 紧凑 JSON [[type,offset,length,data?]]，
/// offset/length 以 UTF-16 code unit 计（emoji 占 2）。
/// 发送侧解析 Markdown 快捷语法（**粗** *斜* __下划线__
/// ~~删除线~~ `等宽` [文字](url) > 引用行），并自动识别
/// 裸 URL；接收侧按 entities 渲染 AttributedString。
/// 未闭合标记按纯文本保留，不吞字。
struct RichEntity: Equatable {
    var type: String
    var offset: Int
    var length: Int
    var data: String?
}

enum RichText {
    /// 解析 Markdown -> (纯文本, entities JSON；无标注时空串)。
    static func parseMarkdown(_ input: String) -> (plain: String, entitiesJson: String) {
        var plain = ""
        var entities: [RichEntity] = []
        let chars = Array(input)
        var index = 0

        func utf16Count(_ text: String) -> Int { text.utf16.count }

        // 引用行：行首 "> " 整行标 quote，纯文本去掉 "> "。
        // 先按行处理引用，其余行内解析。
        let lines = input.components(separatedBy: "\n")
        if lines.contains(where: { $0.hasPrefix("> ") || $0 == ">" }) {
            var outLines: [String] = []
            var offset = 0
            for line in lines {
                if line.hasPrefix("> ") || line == ">" {
                    let content = line == ">" ? "" : String(line.dropFirst(2))
                    if !content.isEmpty {
                        entities.append(RichEntity(
                            type: "quote", offset: offset,
                            length: utf16Count(content), data: nil))
                    }
                    outLines.append(content)
                    offset += utf16Count(content) + 1
                } else {
                    // 行内标记在引用混排时降级为纯文本保留标记，
                    // 与 Dart「引用内不解析嵌套」同口径简化。
                    outLines.append(line)
                    offset += utf16Count(line) + 1
                }
            }
            let plainText = outLines.joined(separator: "\n")
            return (plainText, encode(entities))
        }

        let markers: [(String, String)] = [
            ("**", "bold"), ("__", "underline"),
            ("~~", "strikethrough"), ("*", "italic"), ("`", "code"),
        ]
        while index < chars.count {
            // [文字](url)
            if chars[index] == "[",
               let closeBracket = chars[index...].firstIndex(of: "]"),
               closeBracket + 1 < chars.count,
               chars[closeBracket + 1] == "(",
               let closeParen = chars[(closeBracket + 2)...].firstIndex(of: ")") {
                let label = String(chars[(index + 1)..<closeBracket])
                let url = String(chars[(closeBracket + 2)..<closeParen])
                if !label.isEmpty, !url.isEmpty {
                    entities.append(RichEntity(
                        type: "link", offset: utf16Count(plain),
                        length: utf16Count(label), data: url))
                    plain += label
                    index = closeParen + 1
                    continue
                }
            }
            var matched = false
            for (marker, type) in markers {
                let markerChars = Array(marker)
                guard index + markerChars.count < chars.count,
                      Array(chars[index..<(index + markerChars.count)]) == markerChars
                else { continue }
                // 找闭合标记（内容非空、不跨行）。
                var search = index + markerChars.count
                var close: Int?
                while search + markerChars.count <= chars.count {
                    if chars[search] == "\n" { break }
                    if Array(chars[search..<(search + markerChars.count)]) == markerChars,
                       search > index + markerChars.count {
                        close = search
                        break
                    }
                    search += 1
                }
                guard let close else { continue }
                let content = String(chars[(index + markerChars.count)..<close])
                entities.append(RichEntity(
                    type: type, offset: utf16Count(plain),
                    length: utf16Count(content), data: nil))
                plain += content
                index = close + markerChars.count
                matched = true
                break
            }
            if matched { continue }
            plain.append(chars[index])
            index += 1
        }
        entities.append(contentsOf: detectUrls(in: plain, skipping: entities))
        entities.sort { $0.offset < $1.offset }
        return (plain, encode(entities))
    }

    private static func detectUrls(
        in plain: String, skipping: [RichEntity]
    ) -> [RichEntity] {
        guard let regex = try? NSRegularExpression(
            pattern: #"(?:https?://|www\.)[^\s<>\"'，。；：！？、·…）】》」』”’]+"#)
        else { return [] }
        let ns = plain as NSString
        var found: [RichEntity] = []
        for match in regex.matches(
            in: plain, range: NSRange(location: 0, length: ns.length)) {
            let range = match.range
            let overlaps = skipping.contains {
                range.location < $0.offset + $0.length
                    && $0.offset < range.location + range.length
            }
            if overlaps { continue }
            var url = ns.substring(with: range)
            if url.hasPrefix("www.") { url = "https://" + url }
            found.append(RichEntity(
                type: "link", offset: range.location,
                length: range.length, data: url))
        }
        return found
    }

    static func encode(_ entities: [RichEntity]) -> String {
        guard !entities.isEmpty else { return "" }
        let list: [[Any]] = entities.map { entity in
            if let data = entity.data {
                return [entity.type, entity.offset, entity.length, data]
            }
            return [entity.type, entity.offset, entity.length]
        }
        guard let data = try? JSONSerialization.data(withJSONObject: list) else {
            return ""
        }
        return String(decoding: data, as: UTF8.self)
    }

    /// 容错解析 entities JSON（list 紧凑式或 map 式，坏条目跳过）。
    static func decode(_ json: String?) -> [RichEntity] {
        guard let json, !json.isEmpty,
              let data = json.data(using: .utf8),
              let raw = try? JSONSerialization.jsonObject(with: data),
              let list = raw as? [Any] else {
            return []
        }
        var entities: [RichEntity] = []
        for item in list {
            if let parts = item as? [Any], parts.count >= 3,
               let type = parts[0] as? String,
               let offset = (parts[1] as? NSNumber)?.intValue,
               let length = (parts[2] as? NSNumber)?.intValue,
               offset >= 0, length > 0 {
                entities.append(RichEntity(
                    type: type, offset: offset, length: length,
                    data: parts.count > 3 ? parts[3] as? String : nil))
            } else if let map = item as? [String: Any],
                      let type = (map["type"] ?? map["t"]) as? String,
                      let offset = ((map["offset"] ?? map["o"]) as? NSNumber)?.intValue,
                      let length = ((map["length"] ?? map["l"]) as? NSNumber)?.intValue,
                      offset >= 0, length > 0 {
                entities.append(RichEntity(
                    type: type, offset: offset, length: length,
                    data: (map["data"] ?? map["d"]) as? String))
            }
        }
        return entities
    }

    /// 渲染为 AttributedString。spoiler 以背景遮盖呈现
    /// （点按揭示未接，标注降级）；quote/codeBlock 以
    /// 等宽/次级色区分。链接可点（系统打开）。
    static func attributed(text: String, entitiesJson: String?) -> AttributedString {
        var result = AttributedString(text)
        let entities = decode(entitiesJson)
        guard !entities.isEmpty else { return result }
        let ns = text as NSString
        for entity in entities {
            guard entity.offset + entity.length <= ns.length else { continue }
            let nsRange = NSRange(location: entity.offset, length: entity.length)
            // String.Index -> AttributedString.Index 用文档化
            // 的 Index(_:within:) 逐端转换，不假设
            // Range(range, in: AttributedString) 存在。
            guard let range = Range(nsRange, in: text),
                  let lower = AttributedString.Index(
                      range.lowerBound, within: result),
                  let upper = AttributedString.Index(
                      range.upperBound, within: result) else {
                continue
            }
            let attrRange = lower..<upper
            switch entity.type {
            case "bold":
                result[attrRange].font = .body.bold()
            case "italic":
                result[attrRange].font = .body.italic()
            case "underline":
                result[attrRange].underlineStyle = .single
            case "strikethrough":
                result[attrRange].strikethroughStyle = .single
            case "code", "codeBlock":
                result[attrRange].font = .body.monospaced()
                result[attrRange].backgroundColor = Color.secondary.opacity(0.15)
            case "quote":
                result[attrRange].foregroundColor = .secondary
                result[attrRange].font = .body.italic()
            case "spoiler":
                result[attrRange].backgroundColor = Color.secondary.opacity(0.6)
                result[attrRange].foregroundColor = Color.secondary.opacity(0.6)
            case "link":
                if let data = entity.data, let url = URL(string: data) {
                    result[attrRange].link = url
                }
                result[attrRange].foregroundColor = .accentColor
                result[attrRange].underlineStyle = .single
            case "mention", "hashtag":
                result[attrRange].foregroundColor = .accentColor
            default:
                break
            }
        }
        return result
    }
}
