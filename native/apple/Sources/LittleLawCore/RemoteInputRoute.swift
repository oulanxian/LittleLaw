/// 发送目标在入队时确定。已配对会话缺少授权时，不能改走临时连接。
public enum RemoteInputRoute: Equatable, Sendable {
    case paired(String)
    case temporary(String)

    public init?(paired: RemoteStateInfo, temporary: PublicRemoteState, kind: String) {
        if paired.state == "idle" {
            guard temporary.controllerState == "active",
                  let target = temporary.controllerTarget, !target.isEmpty else { return nil }
            self = .temporary(target)
            return
        }
        guard paired.state == "active", paired.role == "controller",
              let id = paired.peerId, !id.isEmpty else { return nil }
        let allowed: Bool?
        switch kind {
        case "clipboard": allowed = paired.grantedClipboard
        case "annotation": allowed = paired.grantedAnnotation
        case "flush": allowed = true
        default: allowed = paired.grantedInput
        }
        guard allowed == true else { return nil }
        self = .paired(id)
    }
}

public enum RemoteInputResult: Equatable, Sendable {
    case sent, queued, failed

    public init(response: JSONValue) {
        guard response["ok"]?.boolValue == true else { self = .failed; return }
        self = response["transportRouted"]?.boolValue == true &&
            (response["sent"]?.intValue ?? 0) > 0 ? .sent : .queued
    }
}
