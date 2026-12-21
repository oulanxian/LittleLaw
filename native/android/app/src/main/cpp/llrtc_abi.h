// llwebrtc C ABI 契约声明(3.1.0 D 路壳侧兜底)。
//
// 权威头文件是 native/llwebrtc/include/llrtc.h(A 路产出);
// 本文件只在该头尚未落地时提供同名同签名声明,让壳先行
// 编译联调。CMake 把 llwebrtc/include 加入头搜索路径,
// llrtc_jni.cpp 用 __has_include 优先取权威头,本文件随即
// 失效。签名以任务契约推定:A 头落地后须逐项核对本文件
// 与之是否一致,不一致时改壳不改契约。
//
// 契约要点:
// - config_json:{"iceServers":[...],"sendVideoCodec":
//   "h264|vp8","recvVideo":bool,"sendAudio":bool,
//   "recvAudio":bool,"dataChannels":bool,"decodeVp8":bool}
// - event_cb 回调 JSON:iceCandidate{candidate,sdpMid,
//   sdpMLineIndex}/iceComplete/connectionState{state:
//   new|connecting|connected|disconnected|failed|closed}/
//   dataChannel{label:ll-input|ll-pointer,dataBase64}/
//   track{kind,codec}/error{message}
// - media_cb kind:0=编码样本(codec 0=h264/1=vp8/2=vp9),
//   1=音频 PCM16 16k 单声道,2=I420 原始帧(width/height
//   有效;decodeVp8=true 时紧随同帧 kind=0 之后给出)
// - 返回 0=成功,非 0 失败原因见 llrtc_last_error();
// - offer/answer 产出的 SDP 字符串用 llrtc_string_free 释放。
#pragma once

#include <cstddef>
#include <cstdint>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct llrtc_peer llrtc_peer_t;

typedef void (*llrtc_event_cb)(void* userdata, const char* event_json);
typedef void (*llrtc_media_cb)(void* userdata, int kind, int codec,
                               int keyframe, int width, int height,
                               int64_t timestamp_ms, const uint8_t* data,
                               size_t len);

int llrtc_peer_create(const char* config_json, llrtc_event_cb event_cb,
                      llrtc_media_cb media_cb, void* userdata,
                      llrtc_peer_t** out_peer);
int llrtc_peer_create_offer(llrtc_peer_t* peer, char** out_sdp);
int llrtc_peer_create_answer(llrtc_peer_t* peer, char** out_sdp);
int llrtc_peer_set_remote_description(llrtc_peer_t* peer, const char* sdp,
                                      int is_offer);
int llrtc_peer_add_ice_candidate(llrtc_peer_t* peer, const char* candidate,
                                 const char* sdp_mid, int sdp_mline_index);
int llrtc_peer_send_video(llrtc_peer_t* peer, int codec,
                          const uint8_t* data, size_t len,
                          uint32_t duration_ms);
int llrtc_peer_send_video_i420(llrtc_peer_t* peer, const uint8_t* data,
                               size_t len, int width, int height,
                               uint32_t duration_ms);
int llrtc_peer_send_audio_pcm16(llrtc_peer_t* peer, const int16_t* samples,
                                size_t sample_count, int sample_rate);
int llrtc_peer_send_data(llrtc_peer_t* peer, const char* label,
                         const uint8_t* data, size_t len);
void llrtc_peer_close(llrtc_peer_t* peer);
void llrtc_peer_free(llrtc_peer_t* peer);
void llrtc_string_free(char* s);
const char* llrtc_last_error(void);

#ifdef __cplusplus
}  // extern "C"
#endif
