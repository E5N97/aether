// Aether client core — C API (implemented in Rust, client/core/src/ffi.rs).
// Callbacks run on the session's network thread; frame data is valid only during the callback.
#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct AetherSession AetherSession;

typedef struct AetherFrame {
    const uint8_t *data;   // one Annex-B access unit
    size_t len;
    uint32_t frame_id;
    uint8_t codec;         // 0 H.264, 1 HEVC, 2 AV1
    bool keyframe;
    uint64_t capture_us;   // host clock
    uint64_t encode_us;    // host clock
} AetherFrame;

typedef struct AetherStats {
    uint32_t rtt_us;
    uint32_t width;
    uint32_t height;
    uint32_t stream_fps;
    uint64_t frames;
    uint64_t bytes;
    uint64_t datagrams;
    uint64_t recovered_frames;
    uint64_t dropped_frames;
    uint64_t keyframe_requests;
    uint64_t late;
    uint64_t parity_unused;
    uint64_t duplicate;
    uint64_t sim_dropped;
} AetherStats;

enum {
    AETHER_EVENT_CONNECTED = 1,  // text: host certificate SHA-256 (hex)
    AETHER_EVENT_VIDEO = 2,      // text: codec name; stats: width/height/stream_fps
    AETHER_EVENT_STATS = 3,      // once a second
    AETHER_EVENT_CLOSED = 4,     // text: reason (final event)
    AETHER_EVENT_ERROR = 5,      // text: error (final event)
};

typedef void (*AetherFrameCallback)(void *ctx, const AetherFrame *frame);
typedef void (*AetherEventCallback)(void *ctx, int32_t kind, const char *text, const AetherStats *stats);

// addr: "host", "host:port", "100.x.y.z" (port defaults to 9777). Never blocks.
AetherSession *aether_connect(const char *addr, uint32_t display, const char *device_name, void *ctx,
                              AetherFrameCallback on_frame, AetherEventCallback on_event);
void aether_request_keyframe(AetherSession *session);
// Blocks until the network thread exits; no callbacks after it returns. Not from a callback.
void aether_disconnect(AetherSession *session);
// Is the host online? Blocks up to timeout_ms. Returns RTT in microseconds, or -1. Safe mid-session.
int64_t aether_probe(const char *addr, uint32_t timeout_ms);

#ifdef __cplusplus
}
#endif
