package main

import (
	"crypto/hmac"
	"crypto/sha1"
	"encoding/base64"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const testTurnSecret = "test-turn-secret-0123456789abcdef"

func testIssuer(t *testing.T) *TurnIssuer {
	t.Helper()
	issuer, err := NewTurnIssuer("turn.example.com", []byte(testTurnSecret), 3600, 3478, 3478, 5349)
	if err != nil {
		t.Fatal(err)
	}
	return issuer
}

// 凭据形状:username=<exp>:<deviceId>,credential=HMAC-SHA1
// base64(coturn use-auth-secret 约定),URL 含 stun/turn udp+tcp/turns。
func TestTurnIssueShape(t *testing.T) {
	issuer := testIssuer(t)
	now := time.Unix(1_700_000_000, 0)
	frame := issuer.Issue("dev-a", now)
	if frame.Type != "ice_servers" || frame.Reason != "" {
		t.Fatalf("frame=%+v", frame)
	}
	if frame.ExpiresAt != now.Unix()+3600 || frame.TTL != 3600 {
		t.Fatalf("expiresAt=%d ttl=%d", frame.ExpiresAt, frame.TTL)
	}
	if len(frame.IceServers) != 2 {
		t.Fatalf("iceServers=%+v", frame.IceServers)
	}
	stun := frame.IceServers[0]
	if len(stun.URLs) != 1 || stun.URLs[0] != "stun:turn.example.com:3478" ||
		stun.Username != "" || stun.Credential != "" {
		t.Fatalf("stun=%+v", stun)
	}
	turn := frame.IceServers[1]
	wantURLs := []string{
		"turn:turn.example.com:3478?transport=udp",
		"turn:turn.example.com:3478?transport=tcp",
		"turns:turn.example.com:5349?transport=tcp",
	}
	if strings.Join(turn.URLs, ",") != strings.Join(wantURLs, ",") {
		t.Fatalf("turn urls=%v", turn.URLs)
	}
	wantUser := "1700003600:dev-a"
	if turn.Username != wantUser {
		t.Fatalf("username=%q want %q", turn.Username, wantUser)
	}
	mac := hmac.New(sha1.New, []byte(testTurnSecret))
	mac.Write([]byte(wantUser))
	wantCred := base64.StdEncoding.EncodeToString(mac.Sum(nil))
	if turn.Credential != wantCred {
		t.Fatalf("credential=%q want %q", turn.Credential, wantCred)
	}
}

// 半衰期内重复请求回同一凭据;过半衰期换新;不同设备互不串。
func TestTurnIssueCache(t *testing.T) {
	issuer := testIssuer(t)
	now := time.Unix(1_700_000_000, 0)
	a1 := issuer.Issue("dev-a", now)
	a2 := issuer.Issue("dev-a", now.Add(10*time.Minute))
	if a1.IceServers[1].Username != a2.IceServers[1].Username {
		t.Fatalf("cache miss within half-life: %q vs %q",
			a1.IceServers[1].Username, a2.IceServers[1].Username)
	}
	if a2.TTL != 3600-600 {
		t.Fatalf("ttl should be remaining, got %d", a2.TTL)
	}
	a3 := issuer.Issue("dev-a", now.Add(31*time.Minute))
	if a3.IceServers[1].Username == a1.IceServers[1].Username {
		t.Fatal("credential not rotated after half-life")
	}
	b := issuer.Issue("dev-b", now)
	if !strings.HasSuffix(b.IceServers[1].Username, ":dev-b") {
		t.Fatalf("dev-b username=%q", b.IceServers[1].Username)
	}
	if b.IceServers[1].Credential == a1.IceServers[1].Credential {
		t.Fatal("different devices share credential")
	}
}

// 未配置 host → 空 + reason;有 host 无 secret → STUN-only + reason。
func TestTurnUnconfigured(t *testing.T) {
	now := time.Unix(1_700_000_000, 0)
	none, err := NewTurnIssuer("", nil, 3600, 3478, 3478, 5349)
	if err != nil {
		t.Fatal(err)
	}
	frame := none.Issue("dev-a", now)
	if len(frame.IceServers) != 0 || frame.Reason == "" || frame.TTL != 0 {
		t.Fatalf("unconfigured frame=%+v", frame)
	}
	stunOnly, err := NewTurnIssuer("turn.example.com", nil, 3600, 3478, 3478, 0)
	if err != nil {
		t.Fatal(err)
	}
	frame = stunOnly.Issue("dev-a", now)
	if len(frame.IceServers) != 1 || frame.Reason == "" {
		t.Fatalf("stun-only frame=%+v", frame)
	}
	// nil issuer 同样如实回空,不 panic。
	var nilIssuer *TurnIssuer
	if frame := nilIssuer.Issue("dev-a", now); len(frame.IceServers) != 0 {
		t.Fatalf("nil issuer frame=%+v", frame)
	}
}

// 配置校验:坏 host / 短 secret / 坏端口报错;TTL 钳制。
func TestTurnConfigValidation(t *testing.T) {
	if _, err := NewTurnIssuer("bad host!", []byte(testTurnSecret), 3600, 3478, 3478, 5349); err == nil {
		t.Error("bad host accepted")
	}
	if _, err := NewTurnIssuer("turn.example.com", []byte("short"), 3600, 3478, 3478, 5349); err == nil {
		t.Error("short secret accepted")
	}
	if _, err := NewTurnIssuer("turn.example.com", []byte(testTurnSecret), 3600, 0, 3478, 5349); err == nil {
		t.Error("stun port 0 accepted")
	}
	if _, err := NewTurnIssuer("turn.example.com", []byte(testTurnSecret), 3600, 3478, 3478, 70000); err == nil {
		t.Error("tls port 70000 accepted")
	}
	issuer, err := NewTurnIssuer("turn.example.com", []byte(testTurnSecret), 10, 3478, 3478, 5349)
	if err != nil {
		t.Fatal(err)
	}
	if issuer.ttl != minTurnTTLSeconds*time.Second {
		t.Fatalf("ttl not clamped: %v", issuer.ttl)
	}
}

// secret 加载:文件优先、去空白;指定文件读不到/为空报错;
// 无文件时读环境变量;皆空返回 nil。
func TestLoadTurnSecret(t *testing.T) {
	dir := t.TempDir()
	file := filepath.Join(dir, "secret")
	if err := os.WriteFile(file, []byte("  file-secret-0123456789  \n"), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("LITTLELAW_TURN_SECRET", "env-secret-0123456789")
	secret, err := loadTurnSecret(file)
	if err != nil || string(secret) != "file-secret-0123456789" {
		t.Fatalf("file secret=%q err=%v", secret, err)
	}
	secret, err = loadTurnSecret("")
	if err != nil || string(secret) != "env-secret-0123456789" {
		t.Fatalf("env secret=%q err=%v", secret, err)
	}
	if _, err := loadTurnSecret(filepath.Join(dir, "missing")); err == nil {
		t.Error("missing secret file accepted")
	}
	empty := filepath.Join(dir, "empty")
	if err := os.WriteFile(empty, []byte(" \n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := loadTurnSecret(empty); err == nil {
		t.Error("empty secret file accepted")
	}
	t.Setenv("LITTLELAW_TURN_SECRET", "")
	secret, err = loadTurnSecret("")
	if err != nil || secret != nil {
		t.Fatalf("no secret=%q err=%v", secret, err)
	}
}

// WS 分发:已认证连接 ice_servers 帧回凭据帧,绑定本 deviceId;
// 未配置 turn 时回空 + reason。
func TestHandleIceServersFrame(t *testing.T) {
	m, _ := openTestMailbox(t)
	c := testClient(t, m)
	frames := sendFrame(t, c, IceServersRequestFrame{Type: "ice_servers"})
	if len(frames) != 1 || frames[0]["type"] != "ice_servers" {
		t.Fatalf("frames=%v", frames)
	}
	if servers, _ := frames[0]["iceServers"].([]any); len(servers) != 0 {
		t.Fatalf("unconfigured iceServers=%v", servers)
	}
	if reason, _ := frames[0]["reason"].(string); reason == "" {
		t.Fatal("unconfigured reason empty")
	}

	c.turn = testIssuer(t)
	frames = sendFrame(t, c, IceServersRequestFrame{Type: "ice_servers"})
	if len(frames) != 1 {
		t.Fatalf("frames=%v", frames)
	}
	servers, _ := frames[0]["iceServers"].([]any)
	if len(servers) != 2 {
		t.Fatalf("iceServers=%v", servers)
	}
	turnEntry, _ := servers[1].(map[string]any)
	username, _ := turnEntry["username"].(string)
	if !strings.HasSuffix(username, ":sender-1") {
		t.Fatalf("username=%q not bound to authed deviceId", username)
	}
	if cred, _ := turnEntry["credential"].(string); cred == "" {
		t.Fatal("credential empty")
	}
}
