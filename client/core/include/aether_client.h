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
    AETHER_EVENT_CONNECTED = 1,  // text: host key fingerprint (SHA-256 of its public key, hex)
    AETHER_EVENT_VIDEO = 2,      // text: codec name; stats: width/height/stream_fps
    AETHER_EVENT_STATS = 3,      // once a second
    AETHER_EVENT_CLOSED = 4,     // text: reason (final event)
    AETHER_EVENT_ERROR = 5,      // text: error (final event)
    AETHER_EVENT_PAIRING = 6,    // text: pairing code "123 456"; the PC is asking someone to approve this device
    AETHER_EVENT_HOST_CHANGED = 7, // text: fingerprint the host presented, not the pinned one (final event)
    AETHER_EVENT_WINDOWS_CURSOR = 8, // text: "1" while Windows paints the cursor into the video (window drag), "0" after
    AETHER_EVENT_TEXT_FOCUS = 10,      // "editable caret_only secure[ x y width height]": what has the focus, and its caret (0..1 of the stream)
    // Files were copied on the computer. text: the offer's number, then a line per file:
    // "size<tab>modified (Unix seconds)<tab>name". Fetch them with aether_files_fetch.
    AETHER_EVENT_FILES_OFFER = 12,
    AETHER_EVENT_LOCK_SCREEN = 14,     // "locked refused", each 0 or 1 (after aether_watch_lock_screen)
    AETHER_EVENT_RUMBLE = 13,          // "index strong weak": a game shakes a controller (motors 0..1)
    AETHER_EVENT_STALLED = 11,         // "1": nothing arrives from the host any more (it may recover); "0": it is back
    AETHER_EVENT_POINTER_TOP_EDGE = 9, // the captured pointer was pushed past the top of the PC screen: release it
};

typedef void (*AetherFrameCallback)(void *ctx, const AetherFrame *frame);
typedef void (*AetherEventCallback)(void *ctx, int32_t kind, const char *text, const AetherStats *stats);

typedef struct AetherOptions {
    uint32_t display;       // host display index
    uint32_t width;         // 0 = host display as it is
    uint32_t height;
    uint32_t refresh_hz;
    bool virtual_display;   // host creates a display at width x height @ refresh_hz
    bool only_display;      // host turns its physical monitors off while streaming
    bool full_chroma;       // 4:4:4 colour from hosts whose info has "full_chroma": true; this device decodes it
    uint32_t scale;         // how big things are on that display, in percent (Windows' "Scale"); 0 = as set there
    const char *host_pin;   // host fingerprint saved at pairing (64 hex chars), NULL if not paired yet
} AetherOptions;

// Device identity (mutual TLS). Generate a key once, keep it in the Keychain, and set it at every
// launch before connecting or probing. aether_generate_identity returns the key length (0 = failed;
// 256 bytes is plenty). aether_set_identity writes the device fingerprint (65 bytes with NUL) if
// fingerprint is not NULL; false if the key cannot be loaded.
size_t aether_generate_identity(uint8_t *out, size_t cap);
bool aether_set_identity(const uint8_t *key, size_t len, char *fingerprint, size_t fingerprint_len);

// addr: "host", "host:port", "100.x.y.z", "fd7a::1", "[fd7a::1]:9777" (port defaults to 9777).
// options may be NULL. Never blocks.
AetherSession *aether_connect(const char *addr, const AetherOptions *options, const char *device_name, void *ctx,
                              AetherFrameCallback on_frame, AetherEventCallback on_event);
void aether_request_keyframe(AetherSession *session);

// false while the app is in the background (no GPU work allowed there): video is dropped, audio
// keeps playing. true on return asks for a keyframe and shows video from it.
void aether_set_video_active(AetherSession *session, bool active);

// Audio: 48 kHz stereo signed 16-bit, interleaved; `frames` sample frames (normally 240 = 5 ms),
// so `pcm` holds frames * 2 samples, valid only during the callback. `seq` increments by one per
// frame (a gap = lost frames); `capture_us` is the host clock. Runs on the network thread with the
// ctx given to aether_connect. Set it right after aether_connect (thread-safe); NULL = off.
typedef void (*AetherAudioCallback)(void *ctx, uint32_t seq, uint64_t capture_us, const int16_t *pcm, size_t frames);
void aether_set_audio_callback(AetherSession *s, AetherAudioCallback cb);

// Shared clipboard. Items are "text/plain" (UTF-8), "image/png" (and maybe "text/html").
enum {
    AETHER_CLIPBOARD_CONTENT = 1,  // the PC's clipboard: count items
    AETHER_CLIPBOARD_ACK = 2,      // the PC's clipboard now holds our `seq` (count 0)
    AETHER_CLIPBOARD_FAILED = 3,   // the host could not set it (count 0)
};
// Item i: mimes[i] (NUL-terminated), data[i] of lens[i] bytes; valid only during the callback.
// Runs on the network thread with the ctx given to aether_connect. NULL = off.
typedef void (*AetherClipboardCallback)(void *ctx, int32_t kind, uint64_t seq, const char *const *mimes,
                                        const uint8_t *const *data, const size_t *lens, size_t count);
void aether_set_clipboard_callback(AetherSession *s, AetherClipboardCallback cb);
// Share the clipboard or not. The host sends nothing until it is on, then its current clipboard.
void aether_set_clipboard_enabled(AetherSession *s, bool enabled);
// Send the device's clipboard (copied before returning; own stream, never delays input). The
// host answers AETHER_CLIPBOARD_ACK/FAILED with `seq`. false: nothing sent (empty or > 32 MiB).
bool aether_send_clipboard(AetherSession *s, uint64_t seq, const char *const *mimes, const uint8_t *const *data,
                           const size_t *lens, size_t count);

// One second of client statistics (ms unless noted); the host logs them per session.
typedef struct AetherClientStats {
    float host_ms, host_p95_ms;       // capture -> encoded on the PC
    float network_ms;                 // encoded -> received (one way)
    float decode_ms, decode_p95_ms;
    float queue_ms, queue_p95_ms;     // decoded -> handed to the display
    float render_ms, render_p95_ms;   // handed to the display -> on glass
    float total_ms, total_p95_ms;     // capture -> on glass
    float rtt_ms, rtt_var_ms;
    float fps, mbps, loss_percent, audio_buffer_ms;
    uint32_t width, height, refresh_hz, audio_underruns;
    uint64_t frames_delivered, frames_dropped, frames_recovered;
    const char *path;                 // "LAN", "Tailscale", ... (may be NULL)
    float network_p95_ms;
} AetherClientStats;
void aether_send_stats(AetherSession *session, const AetherClientStats *stats);

// true: the iPad locked its pointer (no iPad cursor), so the host draws the PC cursor into the video.
void aether_set_host_cursor(AetherSession *session, bool host_draws);

// Ctrl+Alt+Del on the PC (Windows' secure attention sequence; the host calls SendSAS).
void aether_send_secure_attention(AetherSession *session);

// How big things are on the display made for this device, in percent, from now on. Only for hosts
// whose info has "live_scale": true (older ones close the session on it).
void aether_set_scale(AetherSession *session, uint32_t percent);

// The computer's lock screen: tell me when it comes and goes (AETHER_EVENT_LOCK_SCREEN, the first at
// once), and type the PIN or password there, and nowhere else. Only for hosts whose info has
// "sign_in": true (older ones close the session on it).
void aether_watch_lock_screen(AetherSession *session);
void aether_sign_in(AetherSession *session, const char *secret);

// After a tap: is a text field focused now? Only for hosts whose info has "text_focus": true (older
// ones close the session on it).
void aether_ask_text_focus(AetherSession *session);
// While typing: where is the caret now? Only for hosts whose info has "caret": true.
void aether_ask_caret(AetherSession *session);

// Input. Keys are USB HID usages (page 0x07); modifiers: shift 1, ctrl 2, alt 4, cmd 8, caps 16.
void aether_send_key(AetherSession *session, uint32_t hid_usage, bool down, uint32_t modifiers);
// Types UTF-8 text as characters. Only hosts whose info has "text_input": true understand it.
void aether_send_text(AetherSession *session, const char *text);
void aether_send_pointer(AetherSession *session, float x, float y);          // 0..1 of the stream
void aether_send_pointer_delta(AetherSession *session, float dx, float dy);  // relative, pixels
void aether_send_button(AetherSession *session, uint32_t button, bool down);  // 0 L 1 R 2 M 3 back 4 fwd
void aether_send_scroll(AetherSession *session, float dx, float dy, bool precise);  // points
void aether_send_scroll_momentum(AetherSession *session, float dx, float dy);       // points, after lift-off
void aether_send_scroll_end(AetherSession *session);   // the fingers lifted, and no momentum follows
// Two fingers closing or opening on a trackpad. phase: 0 begin, 1 move, 2 end, 3 cancel; magnification:
// what the size grows by since the last call. Hosts that don't know it skip it.
void aether_send_pinch(AetherSession *session, int32_t phase, float magnification);
// A pencil sample (hosts whose info says "pen"). phase: 0 begin, 1 move, 2 end, 3 cancel; angles in radians.
void aether_send_pencil(AetherSession *session, int32_t phase, bool hovering, float x, float y, float pressure,
                        float altitude, float azimuth, float roll, float hover_z);
// A finger as on a touch screen (hosts whose info has "touch"). id: the same while it is down; phase as above.
void aether_send_touch(AetherSession *session, uint32_t id, int32_t phase, float x, float y);
// A controller's whole state (hosts whose info has "gamepads"): XInput's button bits, sticks -1..1, triggers 0..1.
void aether_send_gamepad(AetherSession *session, uint32_t index, uint32_t buttons, float lx, float ly, float rx, float ry,
                         float lt, float rt, bool gone);

// Blocks until the network thread exits; no callbacks after it returns. Not from a callback.
void aether_disconnect(AetherSession *session);
// Is the host online? Blocks up to timeout_ms. Returns RTT in microseconds, -1 (no answer) or -2 (the
// host presented a key other than host_pin, its fingerprint saved at pairing; NULL if not paired yet).
// Safe mid-session. If info is not NULL, receives the host's details as JSON:
// {"name","os","virtual_display","paired","session_device" (device streaming now, "" = none),"fingerprint","addresses":[{"ip","kind":"tailscale"|"lan","interface","mac"}]}
// A host that has not paired this device sends only "name" (and "paired": false). On -2: {"fingerprint"}.
int64_t aether_probe(const char *addr, const char *host_pin, uint32_t timeout_ms, char *info, size_t info_len);

// End whatever session the host is running ("End session" on the PC's card), so its own monitors
// come back. This device must be paired. Blocking. 0: `out` holds the host's answer ("session
// ended", "no session was running"); -1: `out` holds the error.
int32_t aether_end_session(const char *addr, const char *host_pin, const char *device_name, uint32_t timeout_ms, char *out, size_t out_len);

// Files, on a connection of their own that gives way to the stream. A lost connection only makes a
// transfer wait. State: 1 running, 2 waiting for the connection, 3 done (text: the name on the
// computer, or the path of a fetched file), 4 failed (text: why), 5 cancelled.
typedef struct AetherFiles AetherFiles;
typedef void (*AetherFilesCallback)(void *ctx, uint64_t id, int32_t state, uint64_t done, uint64_t total, const char *text);
AetherFiles *aether_files_open(const char *addr, const char *host_pin, const char *device_name, void *ctx, AetherFilesCallback cb);
// Into the computer's Downloads folder, as `name`.
void aether_files_send(AetherFiles *files, uint64_t id, const char *path, const char *name);
// File `index` of an offer (AETHER_EVENT_FILES_OFFER), into the folder `dir`.
void aether_files_fetch(AetherFiles *files, uint64_t id, uint64_t offer, uint32_t index, uint64_t size, int64_t modified,
                        const char *name, const char *dir);
void aether_files_cancel(AetherFiles *files, uint64_t id);
// No callback runs after it returns. Not from a callback.
void aether_files_close(AetherFiles *files);
#ifdef __cplusplus
}
#endif
