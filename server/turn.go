package main

import (
	"crypto/hmac"
	"crypto/sha1"
	"encoding/base64"
	"errors"
	"fmt"
	"os"
	"regexp"
	"strings"
	"sync"
	"time"
)

// TURN 临时凭据签发(coturn use-auth-secret / TURN REST API 模式):
// 已认证设备经 WS 帧 {"type":"ice_servers"} 请求,服务端回
// ice_servers 帧,内含 STUN 与 TURN(UDP/TCP/TLS)条目。
// username = "<过期 unix 秒>:<deviceId>",
// credential = base64(HMAC-SHA1(sharedSecret, username))。
// sharedSecret 与 coturn 的 static-auth-secret 相同,只存服务器
// 600/640 权限文件或环境变量,绝不进仓库/客户端;客户端拿到的
// 只是单设备、短 TTL 的临时凭据,泄漏面限于该凭据有效期。
// 鉴权复用 hello 设备挑战:handleFrame 只在 hello 验签 +
// TOFU 指纹绑定通过后才分发,未认证连接拿不到凭据。
// 不另开 HTTP 端点:凭据只经已认证的 wss 通道下发,避免
// 明文 HTTP 面与第二套挑战状态。

const (
	defaultTurnTTLSeconds = 3600
	minTurnTTLSeconds     = 60
	maxTurnTTLSeconds     = 86400
	minTurnSecretBytes    = 16
	// 凭据缓存上限:防已认证设备刷不同 deviceId 撑爆内存
	// (deviceId 由 hello 绑定,实际受身份登记总量约束)。
	maxTurnCacheEntries = 65536
)

var turnHostRe = regexp.MustCompile(`^[0-9a-zA-Z.-]{1,253}$`)

// IceServer 与 WebRTC RTCIceServer JSON 形状一致,壳可直接喂
// RTCConfiguration / llwebrtc。
type IceServer struct {
	URLs       []string `json:"urls"`
	Username   string   `json:"username,omitempty"`
	Credential string   `json:"credential,omitempty"`
}

type cachedTurnCred struct {
	username   string
	credential string
	expiresAt  int64
}

// TurnIssuer 为已认证设备签发 TURN 临时凭据。
// host 为空 = 未配置 TURN:回空 iceServers + reason,如实标注
// 不假装可用;host 有但 secret 空 = 只给 STUN + reason。
type TurnIssuer struct {
	host     string
	secret   []byte
	ttl      time.Duration
	stunPort int
	turnPort int
	tlsPort  int // 0 = 不下发 turns: 条目

	mu    sync.Mutex
	cache map[string]cachedTurnCred
}

func NewTurnIssuer(host string, secret []byte, ttlSeconds, stunPort, turnPort, tlsPort int) (*TurnIssuer, error) {
	host = strings.TrimSpace(host)
	if host != "" && !turnHostRe.MatchString(host) {
		return nil, fmt.Errorf("invalid turn host %q", host)
	}
	if len(secret) > 0 && len(secret) < minTurnSecretBytes {
		return nil, fmt.Errorf("turn secret too short (%d bytes, need >= %d)", len(secret), minTurnSecretBytes)
	}
	if ttlSeconds < minTurnTTLSeconds {
		ttlSeconds = minTurnTTLSeconds
	}
	if ttlSeconds > maxTurnTTLSeconds {
		ttlSeconds = maxTurnTTLSeconds
	}
	for name, p := range map[string]int{"stun": stunPort, "turn": turnPort, "turn-tls": tlsPort} {
		if p < 0 || p > 65535 || (p == 0 && name != "turn-tls") {
			return nil, fmt.Errorf("invalid %s port %d", name, p)
		}
	}
	return &TurnIssuer{
		host:     host,
		secret:   secret,
		ttl:      time.Duration(ttlSeconds) * time.Second,
		stunPort: stunPort,
		turnPort: turnPort,
		tlsPort:  tlsPort,
		cache:    make(map[string]cachedTurnCred),
	}, nil
}

// loadTurnSecret 从文件(优先)或环境变量 LITTLELAW_TURN_SECRET
// 读共享密钥。两者皆空返回 nil(未配置);文件指定了却读不到
// 是配置错误,直接报错让启动失败,不静默降级成无 TURN。
func loadTurnSecret(file string) ([]byte, error) {
	if file != "" {
		data, err := os.ReadFile(file)
		if err != nil {
			return nil, fmt.Errorf("read turn secret file: %w", err)
		}
		secret := strings.TrimSpace(string(data))
		if secret == "" {
			return nil, errors.New("turn secret file is empty")
		}
		return []byte(secret), nil
	}
	if secret := strings.TrimSpace(os.Getenv("LITTLELAW_TURN_SECRET")); secret != "" {
		return []byte(secret), nil
	}
	return nil, nil
}

// Configured 是否配置了 TURN 主机(启动日志用,不含 secret)。
func (t *TurnIssuer) Configured() bool { return t != nil && t.host != "" }

// HasSecret 是否具备签发凭据的共享密钥(启动日志用)。
func (t *TurnIssuer) HasSecret() bool { return t != nil && len(t.secret) > 0 }

func (t *TurnIssuer) stunServer() IceServer {
	return IceServer{URLs: []string{fmt.Sprintf("stun:%s:%d", t.host, t.stunPort)}}
}

// Issue 为 deviceID 签发(或复用未过半衰期的缓存)临时凭据。
// 同一设备在凭据剩余寿命 > TTL/2 时重复请求回同一凭据:
// 壳在通话/远控前多次调用不产生新 username,coturn 的
// user-quota 也因此真正按设备计。
func (t *TurnIssuer) Issue(deviceID string, now time.Time) IceServersFrame {
	if t == nil || t.host == "" {
		return IceServersFrame{
			Type:       "ice_servers",
			IceServers: []IceServer{},
			Reason:     "turn not configured on server",
		}
	}
	if len(t.secret) == 0 {
		return IceServersFrame{
			Type:       "ice_servers",
			IceServers: []IceServer{t.stunServer()},
			Reason:     "turn credentials not configured on server (stun only)",
		}
	}

	nowUnix := now.Unix()
	t.mu.Lock()
	cred, ok := t.cache[deviceID]
	if !ok || cred.expiresAt-nowUnix <= int64(t.ttl/time.Second)/2 {
		expiresAt := nowUnix + int64(t.ttl/time.Second)
		username := fmt.Sprintf("%d:%s", expiresAt, deviceID)
		mac := hmac.New(sha1.New, t.secret)
		mac.Write([]byte(username))
		cred = cachedTurnCred{
			username:   username,
			credential: base64.StdEncoding.EncodeToString(mac.Sum(nil)),
			expiresAt:  expiresAt,
		}
		if len(t.cache) >= maxTurnCacheEntries {
			// 顺手清过期条目;仍满则不缓存本次(照常签发)。
			for id, c := range t.cache {
				if c.expiresAt <= nowUnix {
					delete(t.cache, id)
				}
			}
		}
		if len(t.cache) < maxTurnCacheEntries {
			t.cache[deviceID] = cred
		}
	}
	t.mu.Unlock()

	turnURLs := []string{
		fmt.Sprintf("turn:%s:%d?transport=udp", t.host, t.turnPort),
		fmt.Sprintf("turn:%s:%d?transport=tcp", t.host, t.turnPort),
	}
	if t.tlsPort > 0 {
		turnURLs = append(turnURLs,
			fmt.Sprintf("turns:%s:%d?transport=tcp", t.host, t.tlsPort))
	}
	return IceServersFrame{
		Type: "ice_servers",
		IceServers: []IceServer{
			t.stunServer(),
			{URLs: turnURLs, Username: cred.username, Credential: cred.credential},
		},
		TTL:       cred.expiresAt - nowUnix,
		ExpiresAt: cred.expiresAt,
	}
}
