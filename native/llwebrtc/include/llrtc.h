/*
 * llrtc — LittleLaw WebRTC C ABI(v3.1.0)。
 *
 * 四端壳经本头文件接入 Rust webrtc-rs PeerConnection:
 * SDP/ICE 信令由壳走 LittleLaw 既有信令通道搬运
 * (trickle),本层只管 PeerConnection 本体、DataChannel
 * 与音视频轨。
 *
 * 线程约定:
 * - 所有函数可从任意线程调用(同一 peer 的并发调用由
 *   内部串行化关键状态;媒体发送建议单线程泵)。
 * - 事件/媒体回调在每 peer 的专用回调线程上串行派发,
 *   不在内部运行时线程上。回调里可以调用本 ABI 的其它
 *   函数(包括对另一 peer 的 add_ice_candidate 转发),
 *   但不要对同一 peer 调 llrtc_peer_close/free——free
 *   会等待回调线程退出,在回调里调用只会 close 并泄漏
 *   句柄。回调应尽快返回:媒体帧在队列中等待派发,
 *   回调阻塞会积压后续帧。回调不得抛 C++ 异常或
 *   longjmp 穿过本层。
 * - 回调入参(event_json / data)仅在回调期间有效,
 *   需要保留请自行拷贝。
 *
 * 信令流程:
 *   offerer:  create -> create_offer(内部已
 *             set_local_description;dataChannels=true 时
 *             在此建 ll-input/ll-pointer)
 *             -> 把 SDP 与 iceCandidate 事件发给对端
 *             -> set_remote_description(answer, 0)
 *             -> 持续 add_ice_candidate(对端 trickle)
 *   answerer: create -> set_remote_description(offer, 1)
 *             -> create_answer(内部已 set_local)
 *             -> 把 SDP 与 iceCandidate 事件发给对端
 *             -> 持续 add_ice_candidate
 *   add_ice_candidate 在 set_remote_description 之前
 *   调用会被排队,设置后自动冲刷。
 *
 * 事件 JSON(event_cb):
 *   {"type":"iceCandidate","candidate":"candidate:...",
 *    "sdpMid":"0"|null,"sdpMLineIndex":0|null}
 *   {"type":"iceComplete"}
 *   {"type":"connectionState","state":"new|connecting|
 *    connected|disconnected|failed|closed"}
 *   {"type":"dataChannel","label":"ll-input",
 *    "dataBase64":"..."}
 *   {"type":"track","kind":"video|audio",
 *    "codec":"h264|vp8|vp9|pcmu"}
 *   {"type":"error","message":"..."}  (扩展:非致命问题
 *    说明,如 decodeVp8 缺 libvpx;壳可忽略未知 type)
 *
 * 媒体回调(media_cb):
 *   kind=0 视频编码样本:codec 0=h264(Annex-B AU)
 *          1=vp8 2=vp9;width/height 为已知尺寸(未知
 *          为 0,keyframe 帧通常可解析);keyframe 1/0。
 *   kind=1 音频 PCM16 小端单声道 16kHz:codec 恒 0,
 *          keyframe 恒 0,width/height 恒 0,len 为字节数
 *          (样本数 = len/2)。
 *   kind=2 视频 I420 原始帧(decodeVp8=true 且对端
 *          VP8/VP9、libvpx 可用时,紧随同帧 kind=0
 *          之后):codec 为源 codec(1/2),平面布局
 *          Y(w*h)+U(w*h/4)+V(w*h/4),无 stride 填充。
 *   timestamp_ms 为本轨相对时间戳(首帧为 0,按 RTP
 *   timestamp 换算),只可用于同一轨内相对 pacing,
 *   不是墙钟;音视频两轨基准各自独立。
 */
#ifndef LLRTC_H
#define LLRTC_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 错误码:0 成功,负数为失败,明细见 llrtc_last_error。 */
#define LLRTC_OK 0
#define LLRTC_ERR_ARG (-1)         /* 空指针/长度/参数无效 */
#define LLRTC_ERR_STATE (-2)       /* 状态不允许:未协商/通道不存在/已关闭 */
#define LLRTC_ERR_IO (-3)          /* WebRTC/IO 层失败 */
#define LLRTC_ERR_UNSUPPORTED (-4) /* codec 不符/libvpx 缺失等 */
#define LLRTC_ERR_FORMAT (-5)      /* config JSON 等格式无效 */

/* media_cb kind */
#define LLRTC_MEDIA_VIDEO_SAMPLE 0 /* 视频编码样本 */
#define LLRTC_MEDIA_AUDIO_PCM16 1  /* 音频 PCM16 16k 单声道 */
#define LLRTC_MEDIA_VIDEO_I420 2   /* 视频 I420 原始帧 */

/* media_cb / send_video codec */
#define LLRTC_CODEC_H264 0
#define LLRTC_CODEC_VP8 1
#define LLRTC_CODEC_VP9 2
#define LLRTC_CODEC_PCMU 3 /* 仅 track 事件语义;音频样本已解为 PCM16 */

typedef struct llrtc_peer llrtc_peer_t;
typedef void (*llrtc_event_cb)(void *userdata, const char *event_json);
typedef void (*llrtc_media_cb)(void *userdata, int kind, int codec,
                               int keyframe, int width, int height,
                               int64_t timestamp_ms, const uint8_t *data,
                               size_t len);

/*
 * 创建 peer。config_json 示例:
 *   {"iceServers":[{"urls":["stun:...","turn:..."],
 *                   "username":"..","credential":".."}],
 *    "sendVideoCodec":"h264|vp8|vp9|none",
 *    "recvVideo":true,"sendAudio":true,"recvAudio":true,
 *    "dataChannels":true,"decodeVp8":false}
 * 缺省:iceServers 空、sendVideoCodec "none"、其余 false。
 * 创建时按 config 添加发送视频轨/音频轨(PCMU)/
 * recvonly 收发器;SDP 中 sendVideoCodec 排第一
 * (h264/vp8/vp9 全列,允许两端发送 codec 不同);
 * 音频只协商 PCMU。DataChannel 在 create_offer 时建
 * (ll-input 可靠有序 + ll-pointer 无序
 * maxRetransmits=0),answerer 接收对端通道。
 * 可选扩展字段(不传用默认):"udpAddr"/"tcpAddr"
 * 字符串或 null,默认均 "0.0.0.0:0"(UDP 为主、
 * ICE-TCP 兜底),null 关闭该传输;"videoBitrateBps"
 * 为 i420 软编码率。
 * event_cb/media_cb 可为 NULL(对应回调丢弃)。
 * 成功时 *out 为句柄,须 llrtc_peer_free 释放。
 */
int llrtc_peer_create(const char *config_json, llrtc_event_cb event_cb,
                      llrtc_media_cb media_cb, void *userdata,
                      llrtc_peer_t **out);

/* 生成 offer 并设为本地描述。*out_sdp 须 llrtc_string_free。 */
int llrtc_peer_create_offer(llrtc_peer_t *peer, char **out_sdp);
/* 生成 answer 并设为本地描述(须先收到对端 offer)。 */
int llrtc_peer_create_answer(llrtc_peer_t *peer, char **out_sdp);
/* 设置对端 SDP,is_offer 非 0 表示对端 offer。 */
int llrtc_peer_set_remote_description(llrtc_peer_t *peer, const char *sdp,
                                     int is_offer);
/*
 * 加对端 ICE candidate。sdp_mid 可为 NULL/空串;
 * sdp_mline_index=-1 表示无。candidate 为空串视为
 * end-of-candidates,直接成功。
 */
int llrtc_peer_add_ice_candidate(llrtc_peer_t *peer, const char *candidate,
                                 const char *sdp_mid, int sdp_mline_index);

/*
 * 发送一帧编码视频样本。codec 0=h264(Annex-B)
 * 1=vp8 2=vp9,须与 config sendVideoCodec 一致,否则
 * LLRTC_ERR_UNSUPPORTED。duration_ms 为帧时长,
 * 0 按 33ms。协商未完成时返回 LLRTC_ERR_STATE。
 */
int llrtc_peer_send_video(llrtc_peer_t *peer, int codec, const uint8_t *data,
                          size_t len, uint32_t duration_ms);
/*
 * 发送一帧 I420 原始帧(Y+U+V 紧凑平面,宽高须偶数,
 * len >= w*h*3/2),libvpx 软编为 config 的 vp8/vp9
 * 后上轨。sendVideoCodec=h264 或 libvpx 缺失返回
 * LLRTC_ERR_UNSUPPORTED(不假装可用)。
 */
int llrtc_peer_send_video_i420(llrtc_peer_t *peer, const uint8_t *data,
                               size_t len, int width, int height,
                               uint32_t duration_ms);
/*
 * 发送 PCM16 单声道音频,任意采样率;内部重采样到
 * 8kHz 并 mu-law 编码进 PCMU 轨(20ms 一包,余数
 * 凑满下包;count=0 为无操作成功)。
 */
int llrtc_peer_send_audio_pcm16(llrtc_peer_t *peer, const int16_t *samples,
                                size_t count, int sample_rate);
/*
 * 经指定 label 的 DataChannel 发送。通道未开通时
 * 排队,开通后按序发出;通道尚不存在(answerer 未收到
 * 对端通道等)返回 LLRTC_ERR_STATE。
 */
int llrtc_peer_send_data(llrtc_peer_t *peer, const char *label,
                         const uint8_t *data, size_t len);

/*
 * 当前连接状态静态字符串
 * (new/connecting/connected/disconnected/failed/closed),
 * 无需释放;peer 为 NULL 时返回 NULL。
 */
const char *llrtc_peer_connection_state(llrtc_peer_t *peer);
/* 关闭连接(幂等,peer 为 NULL 无操作)。关闭后回调
 * 仍可能短暂到达;llrtc_peer_free 后保证不再回调。 */
void llrtc_peer_close(llrtc_peer_t *peer);
/* 释放 peer(隐含 close,peer 为 NULL 无操作)。等待
 * 回调线程排空退出;不要在本 peer 的回调里调用。 */
void llrtc_peer_free(llrtc_peer_t *peer);
/* 释放 create_offer/create_answer 产出的 SDP 字符串。 */
void llrtc_string_free(char *s);
/*
 * 本线程最近一次失败的明细文本(thread-local,无需
 * 释放;下一次 llrtc 调用后失效)。无失败记录时为空串。
 * 失败后应在同线程立即取。
 */
const char *llrtc_last_error(void);

#ifdef __cplusplus
}
#endif

#endif /* LLRTC_H */
