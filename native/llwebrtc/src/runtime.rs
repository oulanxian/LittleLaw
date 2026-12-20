//! 本 crate 专属 tokio 运行时:webrtc-rs 的 driver 任务跑在
//! 这里,与 llcore 自研轮询 executor 完全隔离。
//!
//! 同步接缝约定:llcore 的 `DataChannel` trait 是同步的
//! (`send`/`try_recv`),本 crate 用 `block_on` 把 async 调用
//! 桥回调用线程。因此**不要**在本运行时的工作线程里调用
//! 本 crate 的同步 API(会死锁);llcore pump 线程、壳的
//! UI/业务线程调用是预期用法。

use std::future::Future;
use std::sync::Arc;

/// 共享运行时句柄(克隆廉价)。一个进程建一个即可,
/// 多个 PeerConnection 共用。
#[derive(Clone)]
pub struct WebRtcRuntime {
    rt: Arc<tokio::runtime::Runtime>,
}

impl WebRtcRuntime {
    /// 2 个工作线程:一个跑 PeerConnection driver/ICE/DTLS,
    /// 一个跑 DataChannel/Track 事件泵。远控单会话足够;
    /// 多会话并发时可 `with_worker_threads` 调大。
    pub fn new() -> std::io::Result<Self> {
        Self::with_worker_threads(2)
    }

    pub fn with_worker_threads(worker_threads: usize) -> std::io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads.max(1))
            .thread_name("llwebrtc")
            .enable_all()
            .build()?;
        Ok(WebRtcRuntime { rt: Arc::new(rt) })
    }

    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.rt.block_on(future)
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.rt.spawn(future);
    }
}
