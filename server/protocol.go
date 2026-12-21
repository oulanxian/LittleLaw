package main

// 协议帧(WS JSON 文本消息)。
// 方向:C→S 客户端到服务端;S→C 服务端到客户端。

// 通用帧(解码时先读 type)。
type Frame struct {
	Type string `json:"type"`
}

// ---- S→C ----

type ChallengeFrame struct {
	Type  string `json:"type"` // "challenge"
	Nonce string `json:"nonce"`
}

type HelloOKFrame struct {
	Type       string `json:"type"` // "hello_ok"
	ServerTime int64  `json:"serverTime"`
}

type ErrorFrame struct {
	Type    string `json:"type"` // "error"
	Message string `json:"message"`
}

type PresenceItem struct {
	ID       string `json:"id"`
	Endpoint string `json:"endpoint,omitempty"` // 公网直连端点(UPnP 映射,可空)
}

type PresenceFrame struct {
	Type    string         `json:"type"` // "presence"
	Online  []PresenceItem `json:"online"`
	Offline []string       `json:"offline"`
}

type PeerEventFrame struct {
	Type     string `json:"type"` // "peer_online" / "peer_offline"
	ID       string `json:"id"`
	Endpoint string `json:"endpoint,omitempty"`
}

type SignalToClientFrame struct {
	Type string `json:"type"` // "signal"
	From string `json:"from"`
	Data string `json:"data"` // 密文(base64)
}

type MailboxItem struct {
	ID   uint64 `json:"id"`
	From string `json:"from"`
	Data string `json:"data"` // 密文(base64)
}

type MailboxFrame struct {
	Type  string        `json:"type"` // "mailbox"
	Items []MailboxItem `json:"items"`
}

// IceServersFrame 是 {"type":"ice_servers"} 请求的回应(仅已认证
// 连接可请求):STUN + TURN 临时凭据(coturn use-auth-secret)。
// ttl 为凭据剩余寿命秒数,expiresAt 为过期 unix 秒;未配置
// TURN 时 iceServers 为空(或仅 STUN)且 reason 说明原因,
// 不下发假凭据。签发逻辑见 turn.go。
type IceServersFrame struct {
	Type       string      `json:"type"` // "ice_servers"
	IceServers []IceServer `json:"iceServers"`
	TTL        int64       `json:"ttl"`
	ExpiresAt  int64       `json:"expiresAt"`
	Reason     string      `json:"reason,omitempty"`
}

// ---- C→S ----

type HelloFrame struct {
	Type        string `json:"type"` // "hello"
	DeviceID    string `json:"deviceId"`
	Fingerprint string `json:"fingerprint"`
	CertPEM     string `json:"cert"`
	Sig         string `json:"sig"` // hex(r||s),对 sha256(deviceId|fingerprint|nonce) 的 ECDSA 签名
	Endpoint    string `json:"endpoint,omitempty"` // 公网直连端点(UPnP,host:port,可空)
}

type SubscribeFrame struct {
	Type string   `json:"type"` // "subscribe"
	IDs  []string `json:"ids"`
}

type SignalFromClientFrame struct {
	Type string `json:"type"` // "signal"
	To   string `json:"to"`
	Data string `json:"data"`
}

type MailboxPushFrame struct {
	Type string `json:"type"` // "mailbox_push"
	To   string `json:"to"`
	Data string `json:"data"`
}

type MailboxFetchFrame struct {
	Type string `json:"type"` // "mailbox_fetch"
}

type MailboxAckFrame struct {
	Type string   `json:"type"` // "mailbox_ack"
	IDs  []uint64 `json:"ids"`
}

type PushRegisterFrame struct {
	Type     string `json:"type"` // "push_register"
	Token    string `json:"token"`
	Platform string `json:"platform"` // android / ios
}

// TURN 临时凭据请求:无字段,凭据绑定本连接已认证的 deviceId。
type IceServersRequestFrame struct {
	Type string `json:"type"` // "ice_servers"
}
