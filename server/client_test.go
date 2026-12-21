package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"
)

// 构造已认证的假连接(不走真实 WS,只测 handleFrame 分发校验)。
func testClient(t *testing.T, m *Mailbox) *Client {
	t.Helper()
	return &Client{
		hub:      NewHub(),
		mailbox:  m,
		push:     &PushService{notify: make(chan string, 16)},
		send:     make(chan []byte, 64),
		done:     make(chan struct{}),
		deviceID: "sender-1",
		authed:   true,
		limiter:  NewLimiter(16, 100, 100000),
	}
}

func drainFrames(c *Client) []map[string]any {
	var out []map[string]any
	for {
		select {
		case data := <-c.send:
			var f map[string]any
			if err := json.Unmarshal(data, &f); err == nil {
				out = append(out, f)
			}
		default:
			return out
		}
	}
}

func sendFrame(t *testing.T, c *Client, v any) []map[string]any {
	t.Helper()
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	c.handleFrame(data)
	return drainFrames(c)
}

func expectError(t *testing.T, frames []map[string]any, substr string) {
	t.Helper()
	for _, f := range frames {
		if f["type"] == "error" {
			if msg, _ := f["message"].(string); strings.Contains(msg, substr) {
				return
			}
		}
	}
	t.Fatalf("no error frame containing %q in %v", substr, frames)
}

// mailbox_push 非法收件人:回 error 帧且不建桶;合法收件人正常投递。
func TestHandleMailboxPushInvalidRecipient(t *testing.T) {
	m, _ := openTestMailbox(t)
	c := testClient(t, m)
	for _, to := range []string{"", "bad/id", "a b", strings.Repeat("x", 100)} {
		frames := sendFrame(t, c, MailboxPushFrame{Type: "mailbox_push", To: to, Data: "data"})
		expectError(t, frames, "invalid recipient")
	}
	if names := bucketNames(t, m); len(names) != 0 {
		t.Errorf("invalid mailbox_push created buckets: %v", names)
	}
	frames := sendFrame(t, c, MailboxPushFrame{Type: "mailbox_push", To: "dev-a", Data: "data"})
	if len(frames) != 0 {
		t.Errorf("valid push got frames %v, want none", frames)
	}
	if !bucketNames(t, m)["dev-a"] {
		t.Error("valid push did not create bucket")
	}
}

// signal:非法收件人与超限都回 error(旧版超限静默丢弃),
// 合法但离线回 peer offline。
func TestHandleSignalValidation(t *testing.T) {
	m, _ := openTestMailbox(t)
	c := testClient(t, m)

	frames := sendFrame(t, c, SignalFromClientFrame{Type: "signal", To: "bad/id", Data: "x"})
	expectError(t, frames, "invalid recipient")

	frames = sendFrame(t, c, SignalFromClientFrame{
		Type: "signal", To: "dev-a", Data: strings.Repeat("x", maxSignalDataBytes+1),
	})
	expectError(t, frames, "signal too large")

	frames = sendFrame(t, c, SignalFromClientFrame{Type: "signal", To: "dev-a", Data: "x"})
	expectError(t, frames, "peer offline")
}

// subscribe:非法 ID 被丢弃,不进订阅表,presence 只含合法 ID。
func TestHandleSubscribeFiltersInvalid(t *testing.T) {
	m, _ := openTestMailbox(t)
	c := testClient(t, m)
	frames := sendFrame(t, c, SubscribeFrame{
		Type: "subscribe",
		IDs:  []string{"dev-a", "bad/id", "", strings.Repeat("x", 5000), "sender-1", "dev-b"},
	})
	if len(frames) != 1 || frames[0]["type"] != "presence" {
		t.Fatalf("frames=%v, want one presence", frames)
	}
	offline, _ := frames[0]["offline"].([]any)
	if len(offline) != 2 {
		t.Fatalf("presence offline=%v, want [dev-a dev-b]", offline)
	}
	c.hub.mu.RLock()
	defer c.hub.mu.RUnlock()
	if len(c.hub.watchers["sender-1"]) != 2 {
		t.Errorf("watchers=%v, want only dev-a/dev-b", c.hub.watchers["sender-1"])
	}
	for id := range c.hub.watchedBy {
		if !deviceIDRe.MatchString(id) {
			t.Errorf("invalid id in watchedBy: %q", id)
		}
	}
}

// 未认证 deadline 从连接建立起算:连接时刻已超 authTimeout 的
// 连接应立即被读泵关闭,而不是再等 pongWait。
func TestUnauthedDeadlineFromConnect(t *testing.T) {
	m, _ := openTestMailbox(t)
	hub := NewHub()
	limiter := NewLimiter(16, 100, 1000)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		conn, err := upgrader.Upgrade(w, r, nil)
		if err != nil {
			return
		}
		client := newClient(hub, m, nil, nil, conn, limiter, nil)
		// 模拟连接已建立超过 authTimeout 仍未 hello。
		client.connectedAt = time.Now().Add(-authTimeout - time.Second)
		go client.writePump()
		go client.readPump()
	}))
	defer srv.Close()

	url := "ws" + strings.TrimPrefix(srv.URL, "http")
	conn, _, err := websocket.DefaultDialer.Dial(url, nil)
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	defer conn.Close()
	_ = conn.SetReadDeadline(time.Now().Add(3 * time.Second))
	start := time.Now()
	for {
		if _, _, err := conn.ReadMessage(); err != nil {
			if elapsed := time.Since(start); elapsed > 2*time.Second {
				t.Fatalf("unauthenticated conn closed after %v, want immediate", elapsed)
			}
			return // 被服务端关闭(challenge 帧可能先到,随后关闭)
		}
	}
}
