//! `llcore::remote_pipeline::DataChannel` 的真 WebRTC 实现。
//!
//! 结构:webrtc-rs 的 async DataChannel 由本 crate 运行时上
//! 的事件泵任务 `poll()`,入站消息进内存队列、open/closed
//! 与 buffered_amount 进原子量;同步 trait 方法只读队列/
//! 原子量,`send` 用 `block_on(try_send)` 桥接。背压:
//! PeerConnection 构建时设 send-buffer limit 后 `try_send`
//! 在超限时立即报错(不阻塞),与 llcore trait 约定
//! (缓冲满 Err、媒体丢帧/键鼠上抛)一致;
//! `buffered_amount` 取 webrtc-rs 的 `outstanding_bytes`
//! (含未打包队列,比浏览器 bufferedAmount 更真实)。
//!
//! 帧长边界:llcore 分片帧上限 MAX_FRAME_BYTES = 64KiB。
//! webrtc-rs 0.21.4 的 OnMessage 文档写单消息上限
//! 16384 字节,但 SDP 协商 max-message-size:65536,
//! 本 crate loopback 实测 64KiB 整帧双向可达(见
//! tests/loopback.rs)。与浏览器/平台栈对端互通时仍
//! 建议把分片上限降到 16KiB 求稳(线格式兼容,只是
//! 片更小);本实现不在内部再套一层分片。
//!
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::BytesMut;
use llcore::error::{Error, Result};
use llcore::remote_pipeline::{DataChannel, DataChannelConfig};
use llcore::webrtc_bridge::MAX_FRAME_BYTES;
use webrtc::data_channel::{DataChannel as WrtcDataChannel, DataChannelEvent};

use crate::runtime::WebRtcRuntime;

/// 真 WebRTC DataChannel(同步接缝实现)。
pub struct WebRtcDataChannel {
    config: DataChannelConfig,
    inner: Arc<dyn WrtcDataChannel>,
    runtime: WebRtcRuntime,
    inbox: Arc<Mutex<VecDeque<Vec<u8>>>>,
    open: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    buffered: Arc<AtomicUsize>,
}

impl WebRtcDataChannel {
    /// 包装一个 webrtc-rs DataChannel 并启动事件泵。
    /// `config` 为 llcore 侧配置(标签/有序/重传),应与
    /// 创建时传入的 RTCDataChannelInit 一致;对端创建的
    /// 通道由 LlPeer 从通道属性回填。
    pub fn wrap(
        config: DataChannelConfig,
        inner: Arc<dyn WrtcDataChannel>,
        runtime: WebRtcRuntime,
    ) -> Self {
        let inbox: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
        let open = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let buffered = Arc::new(AtomicUsize::new(0));
        {
            let inner = inner.clone();
            let inbox = inbox.clone();
            let open = open.clone();
            let closed = closed.clone();
            let buffered = buffered.clone();
            runtime.spawn(async move {
                while let Some(event) = inner.poll().await {
                    match event {
                        DataChannelEvent::OnOpen => open.store(true, Ordering::SeqCst),
                        DataChannelEvent::OnMessage(msg) => {
                            inbox.lock().unwrap().push_back(msg.data.to_vec());
                        }
                        DataChannelEvent::OnClosing | DataChannelEvent::OnClose => {
                            open.store(false, Ordering::SeqCst);
                            closed.store(true, Ordering::SeqCst);
                        }
                        DataChannelEvent::OnBufferedAmountLow
                        | DataChannelEvent::OnBufferedAmountHigh => {
                            if let Ok(n) = inner.outstanding_bytes().await {
                                buffered.store(n, Ordering::SeqCst);
                            }
                        }
                        _ => {}
                    }
                }
                open.store(false, Ordering::SeqCst);
                closed.store(true, Ordering::SeqCst);
            });
        }
        WebRtcDataChannel {
            config,
            inner,
            runtime,
            inbox,
            open,
            closed,
            buffered,
        }
    }

    /// 主动关闭通道(同步桥接)。
    pub fn close(&self) {
        let inner = self.inner.clone();
        let _ = self.runtime.block_on(async move { inner.close().await });
        self.open.store(false, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl DataChannel for WebRtcDataChannel {
    fn config(&self) -> &DataChannelConfig {
        &self.config
    }

    fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst)
    }

    fn buffered_amount(&self) -> usize {
        self.buffered.load(Ordering::SeqCst)
    }

    fn send(&mut self, frame: &[u8]) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Io("data channel closed".into()));
        }
        if frame.len() > MAX_FRAME_BYTES {
            return Err(Error::Arg("frame exceeds data channel limit"));
        }
        let inner = self.inner.clone();
        let data = BytesMut::from(frame);
        let result = self.runtime.block_on(async move {
            let sent = inner.try_send(data).await;
            let outstanding = inner.outstanding_bytes().await.unwrap_or(0);
            (sent, outstanding)
        });
        self.buffered.store(result.1, Ordering::SeqCst);
        result
            .0
            .map_err(|e| Error::Io(format!("webrtc data channel send: {e}")))
    }

    fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.inbox.lock().unwrap().pop_front()
    }
}
