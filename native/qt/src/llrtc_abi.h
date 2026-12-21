#pragma once
// llwebrtc C ABI 契约声明(3.1.0 D 路壳侧兜底)。
// 权威头文件是 native/llwebrtc/include/llrtc.h(A 路产出);
// CMake 把该目录加入头搜索路径,llrtc_peer.cpp 用
// __has_include 优先取权威头,本文件只在权威头缺失时
// 提供同名同签名声明。签名与权威头逐项对齐,勿改。
#include <cstddef>
#include <cstdint>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct llrtc_peer llrtc_peer_t;
typedef void (*llrtc_event_cb)(void *userdata, const char *event_json);
typedef void (*llrtc_media_cb)(void *userdata, int kind, int codec,
                               int keyframe, int width, int height,
                               int64_t timestamp_ms, const uint8_t *data,
                               size_t len);

int llrtc_peer_create(const char *config_json, llrtc_event_cb event_cb,
                      llrtc_media_cb media_cb, void *userdata,
                      llrtc_peer_t **out);
int llrtc_peer_create_offer(llrtc_peer_t *peer, char **out_sdp);
int llrtc_peer_create_answer(llrtc_peer_t *peer, char **out_sdp);
int llrtc_peer_set_remote_description(llrtc_peer_t *peer, const char *sdp,
                                      int is_offer);
int llrtc_peer_add_ice_candidate(llrtc_peer_t *peer, const char *candidate,
                                 const char *sdp_mid, int sdp_mline_index);
int llrtc_peer_send_video(llrtc_peer_t *peer, int codec,
                          const uint8_t *data, size_t len,
                          uint32_t duration_ms);
int llrtc_peer_send_video_i420(llrtc_peer_t *peer, const uint8_t *data,
                               size_t len, int width, int height,
                               uint32_t duration_ms);
int llrtc_peer_send_audio_pcm16(llrtc_peer_t *peer, const int16_t *samples,
                                size_t count, int sample_rate);
int llrtc_peer_send_data(llrtc_peer_t *peer, const char *label,
                         const uint8_t *data, size_t len);
const char *llrtc_peer_connection_state(llrtc_peer_t *peer);
void llrtc_peer_close(llrtc_peer_t *peer);
void llrtc_peer_free(llrtc_peer_t *peer);
void llrtc_string_free(char *s);
const char *llrtc_last_error(void);

#ifdef __cplusplus
}
#endif
