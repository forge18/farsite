/*
 * farsite_game_sdk.h — Engine-agnostic, zero-dependency single-header C/C++ dev SDK.
 *
 * Compile with -DFARSITE_GAME_DEV to enable a local loopback JSON-RPC endpoint (default 127.0.0.1:9911)
 * that feeds directly into `farsite-game --engine sdk attach sdk://127.0.0.1:9911`.
 * Without FARSITE_GAME_DEV, every API compiles down to an empty inline no-op for release builds.
 *
 * Multi-TU builds:
 *   - C++17+: state `g_fg` is automatically shared across all TUs (`inline FgState g_fg`).
 *   - C multi-TU: define `FARSITE_GAME_SDK_EXTERN` in headers and `FARSITE_GAME_SDK_IMPLEMENTATION`
 *     in exactly one `.c` file. Single-TU C files work with zero extra defines.
 *   - Shared library / LuaJIT FFI: compile one `.c` file with `-DFARSITE_GAME_DEV -DFARSITE_GAME_SDK_EXPORT_ABI`.
 */
#ifndef FARSITE_GAME_SDK_H
#define FARSITE_GAME_SDK_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FgRect {
    float x, y, width, height;
} FgRect;

typedef void (*FgUiActionCb)(uint64_t ui_id, const char* op, const char* value, void* user_data);
typedef void (*FgSetPropCb)(uint64_t entity_id, const char* key, const char* value_json, void* user_data);
typedef void (*FgInvokeCb)(const char* target, const char* method, const char* args_json, char* out_json, size_t out_cap, void* user_data);
typedef void (*FgRaycastCb)(float x, float y, char* out_hits_json, size_t out_cap, void* user_data);
typedef bool (*FgCaptureFrameCb)(char* out_payload_json, size_t out_cap, void* user_data);
typedef void (*FgSendInputCb)(const char* event_json, void* user_data);
typedef bool (*FgAudioCaptureCb)(uint64_t duration_ms, char* out_json, size_t out_cap, void* user_data);
typedef void (*FgAudioMuteCb)(bool muted, void* user_data);
typedef void (*FgSetDebugDrawCb)(const char* mode, void* user_data);
typedef bool (*FgCaptureBuffersCb)(const char* kinds_json, char* out_json, size_t out_cap, void* user_data);

#ifdef FARSITE_GAME_SDK_EXPORT_ABI
  #ifdef _WIN32
    #define FG_API __declspec(dllexport)
  #else
    #define FG_API __attribute__((visibility("default")))
  #endif
#else
  #define FG_API static inline
#endif

#ifndef FARSITE_GAME_DEV

FG_API bool fg_init(uint16_t port, const char* title) { (void)port; (void)title; return true; }
FG_API void fg_shutdown(void) {}
FG_API void fg_set_scene(const char* name) { (void)name; }
FG_API void fg_begin_frame(uint64_t tick, double sim_time_secs) { (void)tick; (void)sim_time_secs; }
FG_API void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json) {
    (void)id; (void)name; (void)kind; (void)x; (void)y; (void)z; (void)props_json;
}
FG_API void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled) {
    (void)id; (void)role; (void)name; (void)value; (void)rect; (void)visible; (void)enabled;
}
FG_API void fg_log(const char* level, const char* message) { (void)level; (void)message; }
FG_API void fg_set_perf(float fps, float frame_time_ms) { (void)fps; (void)frame_time_ms; }
FG_API void fg_set_camera(const char* camera_json) { (void)camera_json; }
FG_API void fg_set_audio(const char* audio_json) { (void)audio_json; }
FG_API void fg_set_metadata(const char* language, const char* framework, const char* ui) {
    (void)language; (void)framework; (void)ui;
}
FG_API void fg_set_hint(const char* capability, const char* hint) {
    (void)capability; (void)hint;
}
FG_API void fg_on_ui_action(FgUiActionCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_set_prop(FgSetPropCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_invoke(FgInvokeCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_raycast(FgRaycastCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_capture_frame(FgCaptureFrameCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_send_input(FgSendInputCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_audio_capture(FgAudioCaptureCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_audio_mute(FgAudioMuteCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_set_debug_draw(FgSetDebugDrawCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_on_capture_buffers(FgCaptureBuffersCb cb, void* user_data) { (void)cb; (void)user_data; }
FG_API void fg_meter_pcm_f32(const float* samples, size_t count, const char* source, bool muted) {
    (void)samples; (void)count; (void)source; (void)muted;
}
static inline unsigned long fg_current_pid(void);

FG_API bool fg_temp_frame_path(const char* tag, const char* ext, char* out, size_t cap) {
    (void)tag; (void)ext; (void)out; (void)cap; return false;
}
FG_API double fg_effective_dt(double raw_dt) { return raw_dt; }
FG_API void fg_set_callbacks(FgUiActionCb ui_cb, FgSetPropCb prop_cb, void* user_data) {
    (void)ui_cb; (void)prop_cb; (void)user_data;
}
FG_API void fg_set_ext_callbacks(FgInvokeCb invoke_cb, FgRaycastCb raycast_cb, FgCaptureFrameCb capture_cb, void* user_data) {
    (void)invoke_cb; (void)raycast_cb; (void)capture_cb; (void)user_data;
}
FG_API void fg_set_input_callback(FgSendInputCb input_cb, void* user_data) {
    (void)input_cb; (void)user_data;
}
FG_API void fg_set_media_callbacks(FgAudioCaptureCb audio_cb, FgSetDebugDrawCb debug_draw_cb, FgCaptureBuffersCb buffers_cb, void* user_data) {
    (void)audio_cb; (void)debug_draw_cb; (void)buffers_cb; (void)user_data;
}
FG_API void fg_poll(void) {}
FG_API bool fg_is_paused(void) { return false; }
FG_API bool fg_consume_step(void) { return false; }
FG_API float fg_time_scale(void) { return 1.0f; }

#else /* FARSITE_GAME_DEV */

#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
  #include <winsock2.h>
  #include <ws2tcpip.h>
  typedef SOCKET fg_socket_t;
  #define FG_INVALID_SOCK INVALID_SOCKET
  #define fg_close_sock closesocket
#else
  #include <arpa/inet.h>
  #include <fcntl.h>
  #include <netinet/in.h>
  #include <sys/select.h>
  #include <sys/socket.h>
  #include <unistd.h>
  typedef int fg_socket_t;
  #define FG_INVALID_SOCK (-1)
  #define fg_close_sock close
#endif

#define FG_MAX_ENTITIES 256
#define FG_MAX_UI 256
#define FG_MAX_LOGS 64
#define FG_MAX_HINTS 12
#define FG_RX_BUF_CAP 16384
#define FG_MAX_CLIENTS 4

typedef struct {
    uint64_t id;
    char name[64];
    char kind[64];
    float x, y, z;
    char props_json[512];
} FgEntitySlot;

typedef struct {
    uint64_t id;
    char role[32];
    char name[96];
    char value[96];
    FgRect rect;
    bool visible;
    bool enabled;
} FgUiSlot;

typedef struct {
    char level[16];
    char message[256];
} FgLogSlot;

typedef struct {
    char capability[32];
    char hint[256];
} FgHintSlot;

typedef struct {
    volatile uint32_t seq;
    float rms_db;
    float peak_db;
    bool silent;
    bool clipping;
    bool muted;
    char source[32];
} FgStagedAudio;

typedef struct {
    fg_socket_t fd;
    char rx_buf[FG_RX_BUF_CAP];
    size_t rx_len;
} FgClientSlot;

typedef struct {
    bool initialized;
    fg_socket_t listen_fd;
    FgClientSlot clients[FG_MAX_CLIENTS];
    char title[64];
    char scene[64];
    char language[32];
    char framework[32];
    char ui_middleware[32];
    char temp_dir[256];
    uint64_t tick;
    double sim_time;
    bool paused;
    float time_scale;
    uint32_t pending_steps;
    float fps;
    float frame_time_ms;
    char camera_json[1024];
    char audio_json[2048];
    bool audio_muted;
    FgEntitySlot entities[FG_MAX_ENTITIES];
    size_t entity_count;
    FgUiSlot ui[FG_MAX_UI];
    size_t ui_count;
    FgLogSlot logs[FG_MAX_LOGS];
    size_t log_count;
    FgHintSlot hints[FG_MAX_HINTS];
    size_t hint_count;
    FgStagedAudio staged_audio;
    uint32_t drained_audio_seq;
    FgUiActionCb ui_cb;
    void* ui_ud;
    FgSetPropCb prop_cb;
    void* prop_ud;
    FgInvokeCb invoke_cb;
    void* invoke_ud;
    FgRaycastCb raycast_cb;
    void* raycast_ud;
    FgCaptureFrameCb capture_cb;
    void* capture_ud;
    FgSendInputCb input_cb;
    void* input_ud;
    FgAudioCaptureCb audio_capture_cb;
    void* audio_capture_ud;
    FgAudioMuteCb audio_mute_cb;
    void* audio_mute_ud;
    FgSetDebugDrawCb debug_draw_cb;
    void* debug_draw_ud;
    FgCaptureBuffersCb capture_buffers_cb;
    void* capture_buffers_ud;
} FgState;

#if (defined(__cplusplus) && __cplusplus >= 201703L) || (defined(_MSVC_LANG) && _MSVC_LANG >= 201703L)
inline FgState g_fg;
#elif defined(FARSITE_GAME_SDK_IMPLEMENTATION) || defined(FARSITE_GAME_SDK_EXPORT_ABI)
FgState g_fg;
#elif defined(FARSITE_GAME_SDK_EXTERN)
extern FgState g_fg;
#else
static FgState g_fg;
#endif

static inline void fg_set_nonblocking(fg_socket_t fd) {
#ifdef _WIN32
    u_long mode = 1;
    ioctlsocket(fd, FIONBIO, &mode);
#else
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) fcntl(fd, F_SETFL, flags | O_NONBLOCK);
  #ifdef SO_NOSIGPIPE
    int nosig = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &nosig, sizeof(nosig));
  #endif
#endif
}

static inline bool fg_sock_would_block(void) {
#ifdef _WIN32
    int e = WSAGetLastError();
    return e == WSAEWOULDBLOCK;
#else
    return errno == EAGAIN || errno == EWOULDBLOCK;
#endif
}

FG_API bool fg_init(uint16_t port, const char* title) {
#ifdef _WIN32
    WSADATA wsa;
    WSAStartup(MAKEWORD(2, 2), &wsa);
#endif
    memset(&g_fg, 0, sizeof(g_fg));
    g_fg.listen_fd = FG_INVALID_SOCK;
    for (size_t i = 0; i < FG_MAX_CLIENTS; ++i) {
        g_fg.clients[i].fd = FG_INVALID_SOCK;
    }
    g_fg.tick = 1;
    g_fg.time_scale = 1.0f;
    g_fg.fps = 60.0f;
    g_fg.frame_time_ms = 16.6f;
    snprintf(g_fg.title, sizeof(g_fg.title), "%s", title ? title : "CustomGame");
    snprintf(g_fg.scene, sizeof(g_fg.scene), "%s", "Main");
    g_fg.listen_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (g_fg.listen_fd == FG_INVALID_SOCK) return false;
    int opt = 1;
    setsockopt(g_fg.listen_fd, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(port ? port : 9911);
    if (bind(g_fg.listen_fd, (struct sockaddr*)&addr, sizeof(addr)) != 0 || listen(g_fg.listen_fd, 4) != 0) {
        fg_close_sock(g_fg.listen_fd);
        g_fg.listen_fd = FG_INVALID_SOCK;
        return false;
    }
    fg_set_nonblocking(g_fg.listen_fd);
    g_fg.initialized = true;
    return true;
}

FG_API void fg_shutdown(void) {
    if (!g_fg.initialized) return;
    for (size_t i = 0; i < FG_MAX_CLIENTS; ++i) {
        if (g_fg.clients[i].fd != FG_INVALID_SOCK) {
            fg_close_sock(g_fg.clients[i].fd);
            g_fg.clients[i].fd = FG_INVALID_SOCK;
            g_fg.clients[i].rx_len = 0;
        }
    }
    if (g_fg.listen_fd != FG_INVALID_SOCK) { fg_close_sock(g_fg.listen_fd); g_fg.listen_fd = FG_INVALID_SOCK; }
    g_fg.initialized = false;
}

FG_API void fg_set_scene(const char* name) {
    snprintf(g_fg.scene, sizeof(g_fg.scene), "%s", name ? name : "Main");
}

FG_API void fg_begin_frame(uint64_t tick, double sim_time_secs) {
    g_fg.tick = tick;
    g_fg.sim_time = sim_time_secs;
    g_fg.entity_count = 0;
    g_fg.ui_count = 0;
}

FG_API void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json) {
    if (g_fg.entity_count >= FG_MAX_ENTITIES) return;
    FgEntitySlot* e = &g_fg.entities[g_fg.entity_count++];
    e->id = id;
    snprintf(e->name, sizeof(e->name), "%s", name ? name : "Entity");
    snprintf(e->kind, sizeof(e->kind), "%s", kind ? kind : "Entity");
    e->x = x; e->y = y; e->z = z;
    if (props_json && props_json[0] && strlen(props_json) < sizeof(e->props_json)) {
        memcpy(e->props_json, props_json, strlen(props_json) + 1);
    } else {
        snprintf(e->props_json, sizeof(e->props_json), "{}");
    }
}

FG_API void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled) {
    if (g_fg.ui_count >= FG_MAX_UI) return;
    FgUiSlot* u = &g_fg.ui[g_fg.ui_count++];
    u->id = id;
    snprintf(u->role, sizeof(u->role), "%s", role ? role : "unknown");
    snprintf(u->name, sizeof(u->name), "%s", name ? name : "");
    snprintf(u->value, sizeof(u->value), "%s", value ? value : "");
    u->rect = rect; u->visible = visible; u->enabled = enabled;
}

FG_API void fg_log(const char* level, const char* message) {
    if (g_fg.log_count >= FG_MAX_LOGS) return;
    FgLogSlot* l = &g_fg.logs[g_fg.log_count++];
    snprintf(l->level, sizeof(l->level), "%s", level ? level : "info");
    snprintf(l->message, sizeof(l->message), "%s", message ? message : "");
}

FG_API void fg_set_perf(float fps, float frame_time_ms) {
    g_fg.fps = fps;
    g_fg.frame_time_ms = frame_time_ms;
}

FG_API void fg_set_camera(const char* camera_json) {
    if (camera_json && camera_json[0] && strlen(camera_json) < sizeof(g_fg.camera_json)) {
        memcpy(g_fg.camera_json, camera_json, strlen(camera_json) + 1);
    } else {
        g_fg.camera_json[0] = '\0';
    }
}

FG_API void fg_set_audio(const char* audio_json) {
    if (audio_json && audio_json[0] && strlen(audio_json) < sizeof(g_fg.audio_json)) {
        memcpy(g_fg.audio_json, audio_json, strlen(audio_json) + 1);
    } else {
        g_fg.audio_json[0] = '\0';
    }
}

FG_API void fg_set_metadata(const char* language, const char* framework, const char* ui) {
    if (language && language[0]) {
        snprintf(g_fg.language, sizeof(g_fg.language), "%s", language);
    }
    if (framework && framework[0]) {
        snprintf(g_fg.framework, sizeof(g_fg.framework), "%s", framework);
    }
    if (ui && ui[0]) {
        snprintf(g_fg.ui_middleware, sizeof(g_fg.ui_middleware), "%s", ui);
    }
}

FG_API void fg_set_hint(const char* capability, const char* hint) {
    if (!capability || !capability[0] || !hint || !hint[0]) return;
    for (size_t i = 0; i < g_fg.hint_count; ++i) {
        if (strcmp(g_fg.hints[i].capability, capability) == 0) {
            snprintf(g_fg.hints[i].hint, sizeof(g_fg.hints[i].hint), "%s", hint);
            return;
        }
    }
    if (g_fg.hint_count < FG_MAX_HINTS) {
        FgHintSlot* s = &g_fg.hints[g_fg.hint_count++];
        snprintf(s->capability, sizeof(s->capability), "%s", capability);
        snprintf(s->hint, sizeof(s->hint), "%s", hint);
    }
}

FG_API void fg_on_ui_action(FgUiActionCb cb, void* user_data) { g_fg.ui_cb = cb; g_fg.ui_ud = user_data; }
FG_API void fg_on_set_prop(FgSetPropCb cb, void* user_data) { g_fg.prop_cb = cb; g_fg.prop_ud = user_data; }
FG_API void fg_on_invoke(FgInvokeCb cb, void* user_data) { g_fg.invoke_cb = cb; g_fg.invoke_ud = user_data; }
FG_API void fg_on_raycast(FgRaycastCb cb, void* user_data) { g_fg.raycast_cb = cb; g_fg.raycast_ud = user_data; }
FG_API void fg_on_capture_frame(FgCaptureFrameCb cb, void* user_data) { g_fg.capture_cb = cb; g_fg.capture_ud = user_data; }
FG_API void fg_on_send_input(FgSendInputCb cb, void* user_data) { g_fg.input_cb = cb; g_fg.input_ud = user_data; }
FG_API void fg_on_audio_capture(FgAudioCaptureCb cb, void* user_data) { g_fg.audio_capture_cb = cb; g_fg.audio_capture_ud = user_data; }
FG_API void fg_on_audio_mute(FgAudioMuteCb cb, void* user_data) { g_fg.audio_mute_cb = cb; g_fg.audio_mute_ud = user_data; }
FG_API void fg_on_set_debug_draw(FgSetDebugDrawCb cb, void* user_data) { g_fg.debug_draw_cb = cb; g_fg.debug_draw_ud = user_data; }
FG_API void fg_on_capture_buffers(FgCaptureBuffersCb cb, void* user_data) { g_fg.capture_buffers_cb = cb; g_fg.capture_buffers_ud = user_data; }

FG_API void fg_set_callbacks(FgUiActionCb ui_cb, FgSetPropCb prop_cb, void* user_data) {
    fg_on_ui_action(ui_cb, user_data);
    fg_on_set_prop(prop_cb, user_data);
}

FG_API void fg_set_ext_callbacks(FgInvokeCb invoke_cb, FgRaycastCb raycast_cb, FgCaptureFrameCb capture_cb, void* user_data) {
    fg_on_invoke(invoke_cb, user_data);
    fg_on_raycast(raycast_cb, user_data);
    fg_on_capture_frame(capture_cb, user_data);
}

FG_API void fg_set_input_callback(FgSendInputCb input_cb, void* user_data) {
    fg_on_send_input(input_cb, user_data);
}

FG_API void fg_set_media_callbacks(FgAudioCaptureCb audio_cb, FgSetDebugDrawCb debug_draw_cb, FgCaptureBuffersCb buffers_cb, void* user_data) {
    fg_on_audio_capture(audio_cb, user_data);
    fg_on_set_debug_draw(debug_draw_cb, user_data);
    fg_on_capture_buffers(buffers_cb, user_data);
}

/* Safe to call from an OS audio thread: stages scalars under a seqlock; drained on main thread in fg_poll(). */
FG_API void fg_meter_pcm_f32(const float* samples, size_t count, const char* source, bool muted) {
    if (!samples || count == 0) return;
    double sum_sq = 0.0;
    float peak = 0.0f;
    for (size_t i = 0; i < count; ++i) {
        float s = samples[i];
        float a = fabsf(s);
        if (a > peak) peak = a;
        sum_sq += (double)s * (double)s;
    }
    float rms = (float)sqrt(sum_sq / (double)count);
    float rms_db = (rms > 1e-6f) ? (20.0f * log10f(rms)) : -120.0f;
    float peak_db = (peak > 1e-6f) ? (20.0f * log10f(peak)) : -120.0f;
    uint32_t s = g_fg.staged_audio.seq;
    g_fg.staged_audio.seq = s + 1; /* odd = write in progress */
    g_fg.staged_audio.rms_db = rms_db;
    g_fg.staged_audio.peak_db = peak_db;
    g_fg.staged_audio.silent = rms_db < -60.0f;
    g_fg.staged_audio.clipping = peak >= 0.999f;
    g_fg.staged_audio.muted = muted;
    snprintf(g_fg.staged_audio.source, sizeof(g_fg.staged_audio.source), "%s", source ? source : "sdk");
    g_fg.staged_audio.seq = s + 2; /* even = stable */
}

static inline void fg_drain_staged_audio(void) {
    uint32_t s1 = g_fg.staged_audio.seq;
    if ((s1 & 1u) != 0 || s1 == 0 || s1 == g_fg.drained_audio_seq) return;
    float rms_db = g_fg.staged_audio.rms_db;
    float peak_db = g_fg.staged_audio.peak_db;
    bool silent = g_fg.staged_audio.silent;
    bool clipping = g_fg.staged_audio.clipping;
    bool muted = g_fg.staged_audio.muted;
    char src[32];
    memcpy(src, g_fg.staged_audio.source, sizeof(src));
    src[sizeof(src) - 1] = '\0';
    if (g_fg.staged_audio.seq != s1) return; /* writer overlapped; retry next frame */
    g_fg.drained_audio_seq = s1;
    char json[256];
    snprintf(json, sizeof(json),
        "{\"active_sources\":%d,\"rms_db\":%.2f,\"peak_db\":%.2f,\"silent\":%s,\"clipping\":%s,\"muted\":%s,\"source\":\"%s\"}",
        silent ? 0 : 1, rms_db, peak_db,
        silent ? "true" : "false", clipping ? "true" : "false", muted ? "true" : "false", src);
    fg_set_audio(json);
}

static inline unsigned long fg_current_pid(void);

FG_API bool fg_temp_frame_path(const char* tag, const char* ext, char* out, size_t cap) {
    if (!out || cap < 32) return false;
#ifdef _WIN32
    const char* base = getenv("TEMP");
    if (!base || !base[0]) base = getenv("TMP");
    if (!base || !base[0]) base = ".";
    size_t blen = strlen(base);
    bool has_sep = (blen > 0 && (base[blen - 1] == '/' || base[blen - 1] == '\\'));
    int n = snprintf(out, cap, "%s%s" "farsite_%s_%lu.%s",
        base, has_sep ? "" : "\\",
        (tag && tag[0]) ? tag : "frame",
        (unsigned long)fg_current_pid(),
        (ext && ext[0]) ? ext : "png");
    return n > 0 && (size_t)n < cap;
#else
    /* Create a private 0700 per-process directory once via mkdtemp() to prevent shared /tmp symlink races. */
    if (!g_fg.temp_dir[0]) {
        const char* base = getenv("TMPDIR");
        if (!base || !base[0]) base = "/tmp";
        size_t blen = strlen(base);
        bool has_sep = (blen > 0 && base[blen - 1] == '/');
        char tmpl[256];
        int tn = snprintf(tmpl, sizeof(tmpl), "%s%sfarsite_XXXXXX", base, has_sep ? "" : "/");
        if (tn <= 0 || (size_t)tn >= sizeof(tmpl)) return false;
        if (!mkdtemp(tmpl)) return false;
        snprintf(g_fg.temp_dir, sizeof(g_fg.temp_dir), "%s", tmpl);
    }
    int n = snprintf(out, cap, "%s/%s.%s",
        g_fg.temp_dir,
        (tag && tag[0]) ? tag : "frame",
        (ext && ext[0]) ? ext : "png");
    return n > 0 && (size_t)n < cap;
#endif
}

FG_API double fg_effective_dt(double raw_dt) {
    if (g_fg.paused) {
        if (g_fg.pending_steps > 0) {
            g_fg.pending_steps--;
            return raw_dt;
        }
        return 0.0;
    }
    return raw_dt * (double)g_fg.time_scale;
}

static inline unsigned long fg_current_pid(void) {
#ifdef _WIN32
    return (unsigned long)GetCurrentProcessId();
#else
    return (unsigned long)getpid();
#endif
}

FG_API bool fg_is_paused(void) { return g_fg.paused; }
FG_API float fg_time_scale(void) { return g_fg.time_scale; }
FG_API bool fg_consume_step(void) {
    if (g_fg.pending_steps > 0) { g_fg.pending_steps--; return true; }
    return false;
}

static inline float fg_finite_f(float v, float fallback) {
    return isfinite(v) ? v : fallback;
}

static inline double fg_finite_d(double v, double fallback) {
    return isfinite(v) ? v : fallback;
}

static inline bool fg_wait_writable(fg_socket_t fd, int timeout_ms) {
#ifndef _WIN32
    if (fd < 0 || fd >= FD_SETSIZE) return false;
#endif
    fd_set wfds;
    FD_ZERO(&wfds);
    FD_SET(fd, &wfds);
    struct timeval tv;
    tv.tv_sec = timeout_ms / 1000;
    tv.tv_usec = (timeout_ms % 1000) * 1000;
#ifdef _WIN32
    int ready = select(0, NULL, &wfds, NULL, &tv);
#else
    int ready = select(fd + 1, NULL, &wfds, NULL, &tv);
#endif
    return ready > 0;
}

static inline bool fg_send_all(fg_socket_t fd, const char* data, size_t len) {
    size_t sent = 0;
    int waits = 0;
#ifdef MSG_NOSIGNAL
    int flags = MSG_NOSIGNAL;
#else
    int flags = 0;
#endif
    while (sent < len) {
        int n = (int)send(fd, data + sent, (int)(len - sent), flags);
        if (n > 0) {
            sent += (size_t)n;
            waits = 0;
        } else if (n < 0 && fg_sock_would_block() && waits < 5) {
            if (!fg_wait_writable(fd, 10)) return false;
            waits++;
        } else {
            return false;
        }
    }
    return true;
}

static inline void fg_drop_client(FgClientSlot* slot) {
    if (slot->fd != FG_INVALID_SOCK) {
        fg_close_sock(slot->fd);
        slot->fd = FG_INVALID_SOCK;
    }
    slot->rx_len = 0;
}

static inline bool fg_send_str(FgClientSlot* slot, const char* s) {
    if (!s || slot->fd == FG_INVALID_SOCK) return false;
    if (!fg_send_all(slot->fd, s, strlen(s))) {
        fg_drop_client(slot);
        return false;
    }
    return true;
}

static inline void fg_escape_json(const char* src, char* dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    size_t w = 0;
    if (src) {
        for (const unsigned char* p = (const unsigned char*)src; *p && w + 6 < dst_cap; ++p) {
            if (*p == '"' || *p == '\\') { dst[w++] = '\\'; dst[w++] = (char)*p; }
            else if (*p == '\n') { dst[w++] = '\\'; dst[w++] = 'n'; }
            else if (*p == '\r') { dst[w++] = '\\'; dst[w++] = 'r'; }
            else if (*p == '\t') { dst[w++] = '\\'; dst[w++] = 't'; }
            else if (*p < 0x20) { /* skip control bytes */ }
            else { dst[w++] = (char)*p; }
        }
    }
    dst[w] = '\0';
}

/* Locate a key ONLY at depth 1 of the JSON object `obj_start` (avoids nested key hijacking). */
static inline const char* fg_find_obj_field(const char* obj_start, const char* key) {
    if (!obj_start || !key) return NULL;
    const char* p = obj_start;
    while (*p && *p != '{') ++p;
    if (*p != '{') return NULL;
    ++p;
    int depth = 1;
    size_t key_len = strlen(key);
    while (*p && depth > 0) {
        while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n' || *p == ',') ++p;
        if (*p == '}') break;
        if (depth == 1 && *p == '"') {
            const char* kstart = p + 1;
            const char* kend = kstart;
            while (*kend && *kend != '"') {
                if (*kend == '\\' && kend[1]) kend += 2;
                else ++kend;
            }
            if (*kend != '"') return NULL;
            const char* after = kend + 1;
            while (*after == ' ' || *after == '\t') ++after;
            if (*after == ':') {
                ++after;
                while (*after == ' ' || *after == '\t') ++after;
                if ((size_t)(kend - kstart) == key_len && memcmp(kstart, key, key_len) == 0) {
                    return after;
                }
                p = after;
                /* Skip this field's value at depth 1. */
                int vdepth = 0;
                bool in_str = false;
                while (*p) {
                    if (in_str) {
                        if (*p == '\\' && p[1]) { p += 2; continue; }
                        if (*p == '"') in_str = false;
                        ++p;
                        continue;
                    }
                    if (*p == '"') { in_str = true; ++p; continue; }
                    if (*p == '{' || *p == '[') { vdepth++; ++p; continue; }
                    if (*p == '}' || *p == ']') {
                        if (vdepth == 0) break;
                        vdepth--;
                        ++p;
                        continue;
                    }
                    if (*p == ',' && vdepth == 0) { ++p; break; }
                    ++p;
                }
                continue;
            }
        }
        if (*p == '{' || *p == '[') depth++;
        else if (*p == '}' || *p == ']') depth--;
        ++p;
    }
    return NULL;
}

static inline int fg_hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return 10 + (c - 'a');
    if (c >= 'A' && c <= 'F') return 10 + (c - 'A');
    return -1;
}

static inline bool fg_parse_json_str_at(const char* p, char* out, size_t out_cap) {
    if (!p || *p != '"' || !out || out_cap == 0) return false;
    ++p;
    size_t w = 0;
    while (*p && *p != '"') {
        if (*p == '\\' && p[1]) {
            ++p;
            if (*p == 'n') { if (w + 1 >= out_cap) { out[0] = '\0'; return false; } out[w++] = '\n'; ++p; }
            else if (*p == 'r') { if (w + 1 >= out_cap) { out[0] = '\0'; return false; } out[w++] = '\r'; ++p; }
            else if (*p == 't') { if (w + 1 >= out_cap) { out[0] = '\0'; return false; } out[w++] = '\t'; ++p; }
            else if (*p == 'b') { if (w + 1 >= out_cap) { out[0] = '\0'; return false; } out[w++] = '\b'; ++p; }
            else if (*p == 'f') { if (w + 1 >= out_cap) { out[0] = '\0'; return false; } out[w++] = '\f'; ++p; }
            else if (*p == 'u' && p[1] && p[2] && p[3] && p[4]) {
                int h0 = fg_hex_val(p[1]), h1 = fg_hex_val(p[2]), h2 = fg_hex_val(p[3]), h3 = fg_hex_val(p[4]);
                if (h0 < 0 || h1 < 0 || h2 < 0 || h3 < 0) { out[0] = '\0'; return false; }
                unsigned int cp = (unsigned int)((h0 << 12) | (h1 << 8) | (h2 << 4) | h3);
                p += 5;
                if (cp < 0x80) {
                    if (w + 1 >= out_cap) { out[0] = '\0'; return false; }
                    out[w++] = (char)cp;
                } else if (cp < 0x800) {
                    if (w + 2 >= out_cap) { out[0] = '\0'; return false; }
                    out[w++] = (char)(0xC0 | (cp >> 6));
                    out[w++] = (char)(0x80 | (cp & 0x3F));
                } else {
                    if (w + 3 >= out_cap) { out[0] = '\0'; return false; }
                    out[w++] = (char)(0xE0 | (cp >> 12));
                    out[w++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                    out[w++] = (char)(0x80 | (cp & 0x3F));
                }
            } else {
                if (w + 1 >= out_cap) { out[0] = '\0'; return false; }
                out[w++] = *p++;
            }
        } else {
            if (w + 1 >= out_cap) { out[0] = '\0'; return false; }
            out[w++] = *p++;
        }
    }
    if (*p != '"') { out[0] = '\0'; return false; }
    out[w] = '\0';
    return true;
}

static inline bool fg_extract_obj_str(const char* obj, const char* key, char* out, size_t out_cap) {
    return fg_parse_json_str_at(fg_find_obj_field(obj, key), out, out_cap);
}

static inline bool fg_extract_obj_raw(const char* obj, const char* key, char* out, size_t out_cap) {
    const char* p = fg_find_obj_field(obj, key);
    if (!p || !out || out_cap == 0) return false;
    size_t w = 0;
    int depth = 0;
    bool in_str = false;
    while (*p && w + 1 < out_cap) {
        char c = *p;
        if (in_str) {
            out[w++] = c;
            if (c == '\\' && p[1] && w + 1 < out_cap) { out[w++] = *++p; }
            else if (c == '"') in_str = false;
            ++p;
            continue;
        }
        if (c == '"') { in_str = true; out[w++] = c; ++p; continue; }
        if (c == '{' || c == '[') depth++;
        else if (c == '}' || c == ']') {
            if (depth == 0) break;
            depth--;
        } else if (c == ',' && depth == 0) {
            break;
        }
        out[w++] = c;
        ++p;
    }
    out[w] = '\0';
    /* Reject truncated container values so we never emit broken JSON. */
    if (in_str || depth != 0) { out[0] = '\0'; return false; }
    return w > 0;
}

static inline uint64_t fg_extract_obj_u64(const char* obj, const char* key, uint64_t fallback) {
    const char* p = fg_find_obj_field(obj, key);
    if (!p || *p == '-') return fallback;
    return (uint64_t)strtoull(p, NULL, 10);
}

static inline float fg_extract_obj_f32(const char* obj, const char* key, float fallback) {
    const char* p = fg_find_obj_field(obj, key);
    if (!p) return fallback;
    return strtof(p, NULL);
}

static inline bool fg_handle_rpc_line(FgClientSlot* slot, const char* line) {
    unsigned long long req_id = (unsigned long long)fg_extract_obj_u64(line, "id", 1);
    const char* params = fg_find_obj_field(line, "params");
    if (!params) params = "{}";
    char method[64] = {0};
    fg_extract_obj_str(line, "method", method, sizeof(method));

    if (strcmp(method, "handshake") == 0) {
        char esc_title[160], esc_lang[64], esc_fw[64], esc_ui[64];
        fg_escape_json(g_fg.title, esc_title, sizeof(esc_title));
        fg_escape_json(g_fg.language[0] ? g_fg.language : "c", esc_lang, sizeof(esc_lang));
        fg_escape_json(g_fg.framework, esc_fw, sizeof(esc_fw));
        fg_escape_json(g_fg.ui_middleware, esc_ui, sizeof(esc_ui));
        char meta[256];
        snprintf(meta, sizeof(meta), ",\"language\":\"%s\"%s%s%s%s%s%s",
            esc_lang,
            esc_fw[0] ? ",\"framework\":\"" : "", esc_fw[0] ? esc_fw : "", esc_fw[0] ? "\"" : "",
            esc_ui[0] ? ",\"ui\":\"" : "", esc_ui[0] ? esc_ui : "", esc_ui[0] ? "\"" : "");
        char hints_buf[2048];
        size_t hpos = 0;
        hints_buf[0] = '\0';
        if (g_fg.hint_count > 0) {
            int w = snprintf(hints_buf, sizeof(hints_buf), ",\"hints\":{");
            if (w > 0 && (size_t)w < sizeof(hints_buf) - 2) {
                hpos = (size_t)w;
                size_t emitted = 0;
                for (size_t i = 0; i < g_fg.hint_count; ++i) {
                    char ek[64], ev[384];
                    fg_escape_json(g_fg.hints[i].capability, ek, sizeof(ek));
                    fg_escape_json(g_fg.hints[i].hint, ev, sizeof(ev));
                    size_t rem = sizeof(hints_buf) - hpos;
                    if (rem <= 2) break;
                    int nw = snprintf(hints_buf + hpos, rem - 1,
                        "%s\"%s\":\"%s\"", emitted > 0 ? "," : "", ek, ev);
                    if (nw < 0 || (size_t)nw >= rem - 1) {
                        hints_buf[hpos] = '\0';
                        break;
                    }
                    hpos += (size_t)nw;
                    emitted++;
                }
                hints_buf[hpos++] = '}';
                hints_buf[hpos] = '\0';
            }
        }
        char buf[3072];
        snprintf(buf, sizeof(buf),
            "{\"id\":%llu,\"result\":{\"title\":\"%s\",\"pid\":%lu%s%s,\"capabilities\":{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"%s\",\"renderer\":\"%s\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"deep_buffers\":%s,\"invoke\":true,\"single_step\":true}}}\n",
            req_id, esc_title, fg_current_pid(), meta, hints_buf, g_fg.input_cb ? "sdk" : "core_default",
            g_fg.capture_cb ? "sdk" : "core_default",
            g_fg.capture_buffers_cb ? "true" : "false");
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "snapshot") == 0) {
        char esc_scene[160];
        fg_escape_json(g_fg.scene, esc_scene, sizeof(esc_scene));
        char head[512];
        snprintf(head, sizeof(head),
            "{\"id\":%llu,\"result\":{\"scene\":\"%s\",\"clock\":{\"tick\":%llu,\"sim_time_secs\":%.3f,\"paused\":%s,\"time_scale\":%.3f},\"perf\":{\"fps\":%.2f,\"frame_time_ms\":%.2f},\"entities\":[",
            req_id, esc_scene, (unsigned long long)g_fg.tick, fg_finite_d(g_fg.sim_time, 0.0),
            g_fg.paused ? "true" : "false", fg_finite_f(g_fg.time_scale, 1.0f),
            fg_finite_f(g_fg.fps, 60.0f), fg_finite_f(g_fg.frame_time_ms, 16.6f));
        if (!fg_send_str(slot, head)) return false;
        for (size_t i = 0; i < g_fg.entity_count; ++i) {
            FgEntitySlot* e = &g_fg.entities[i];
            char en[160], ek[160], item[2048];
            fg_escape_json(e->name, en, sizeof(en));
            fg_escape_json(e->kind, ek, sizeof(ek));
            snprintf(item, sizeof(item),
                "%s{\"id\":%llu,\"name\":\"%s\",\"kind\":\"%s\",\"path\":\"/%s\",\"active\":true,\"in_frustum\":true,\"transform\":{\"position\":{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}},\"properties\":%s}",
                i ? "," : "", (unsigned long long)e->id, en, ek, en,
                fg_finite_f(e->x, 0.0f), fg_finite_f(e->y, 0.0f), fg_finite_f(e->z, 0.0f), e->props_json);
            if (!fg_send_str(slot, item)) return false;
        }
        if (!fg_send_str(slot, "],\"ui\":[")) return false;
        for (size_t i = 0; i < g_fg.ui_count; ++i) {
            FgUiSlot* u = &g_fg.ui[i];
            char ur[80], un[200], uv[200], item[1024];
            fg_escape_json(u->role, ur, sizeof(ur));
            fg_escape_json(u->name, un, sizeof(un));
            fg_escape_json(u->value, uv, sizeof(uv));
            snprintf(item, sizeof(item),
                "%s{\"id\":%llu,\"role\":\"%s\",\"name\":\"%s\",\"value\":\"%s\",\"rect\":{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f},\"states\":[%s%s],\"actions\":[\"click\",\"focus\",\"set_value\"]}",
                i ? "," : "", (unsigned long long)u->id, ur, un, uv,
                fg_finite_f(u->rect.x, 0.0f), fg_finite_f(u->rect.y, 0.0f),
                fg_finite_f(u->rect.width, 0.0f), fg_finite_f(u->rect.height, 0.0f),
                u->visible ? "\"visible\"" : "\"offscreen\"",
                u->enabled ? ",\"enabled\"" : "");
            if (!fg_send_str(slot, item)) return false;
        }
        if (!fg_send_str(slot, "],\"logs\":[")) return false;
        for (size_t i = 0; i < g_fg.log_count; ++i) {
            char ll[40], lm[520], item[768];
            fg_escape_json(g_fg.logs[i].level, ll, sizeof(ll));
            fg_escape_json(g_fg.logs[i].message, lm, sizeof(lm));
            snprintf(item, sizeof(item), "%s{\"level\":\"%s\",\"message\":\"%s\"}", i ? "," : "", ll, lm);
            if (!fg_send_str(slot, item)) return false;
        }
        if (!fg_send_str(slot, "]")) return false;
        if (g_fg.camera_json[0]) {
            if (!fg_send_str(slot, ",\"camera\":")) return false;
            if (!fg_send_str(slot, g_fg.camera_json)) return false;
        }
        if (g_fg.audio_json[0]) {
            if (!fg_send_str(slot, ",\"audio\":")) return false;
            if (!fg_send_str(slot, g_fg.audio_json)) return false;
        }
        if (!fg_send_str(slot, "}}\n")) return false;
        g_fg.log_count = 0;
        return true;
    } else if (strcmp(method, "audio_set_muted") == 0) {
        const char* mp = fg_find_obj_field(params, "muted");
        bool muted = mp && strncmp(mp, "true", 4) == 0;
        g_fg.audio_muted = muted;
        if (g_fg.audio_mute_cb) g_fg.audio_mute_cb(muted, g_fg.audio_mute_ud);
        snprintf(g_fg.audio_json, sizeof(g_fg.audio_json),
            "{\"active_sources\":[],\"silent\":%s,\"clipping\":false,\"muted\":%s,\"source\":\"sdk\"}",
            muted ? "true" : "false", muted ? "true" : "false");
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"muted\":%s}}\n", req_id, muted ? "true" : "false");
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "send_input") == 0) {
        if (!g_fg.input_cb) {
            char buf[192];
            snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
            return fg_send_str(slot, buf);
        }
        char ev_raw[1024] = "{}";
        if (!fg_extract_obj_raw(params, "event", ev_raw, sizeof(ev_raw))) {
            snprintf(ev_raw, sizeof(ev_raw), "{}");
        }
        g_fg.input_cb(ev_raw, g_fg.input_ud);
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"ok\":true}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "audio_capture") == 0) {
        if (!g_fg.audio_capture_cb) {
            char buf[192];
            snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
            return fg_send_str(slot, buf);
        }
        uint64_t dur = fg_extract_obj_u64(params, "duration_ms", 500);
        char out_json[8192] = "";
        if (g_fg.audio_capture_cb(dur, out_json, sizeof(out_json), g_fg.audio_capture_ud) && out_json[0]) {
            char hdr[64];
            snprintf(hdr, sizeof(hdr), "{\"id\":%llu,\"result\":", req_id);
            return fg_send_str(slot, hdr) && fg_send_str(slot, out_json) && fg_send_str(slot, "}\n");
        }
        char buf[192];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "set_debug_draw") == 0) {
        if (!g_fg.debug_draw_cb) {
            char buf[192];
            snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
            return fg_send_str(slot, buf);
        }
        char mode[64] = "normal";
        fg_extract_obj_str(params, "mode", mode, sizeof(mode));
        g_fg.debug_draw_cb(mode, g_fg.debug_draw_ud);
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"ok\":true}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "capture_buffers") == 0) {
        if (!g_fg.capture_buffers_cb) {
            char buf[192];
            snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
            return fg_send_str(slot, buf);
        }
        char kinds_raw[512] = "[]";
        if (!fg_extract_obj_raw(params, "kinds", kinds_raw, sizeof(kinds_raw))) {
            snprintf(kinds_raw, sizeof(kinds_raw), "[]");
        }
        char out_json[8192] = "";
        if (g_fg.capture_buffers_cb(kinds_raw, out_json, sizeof(out_json), g_fg.capture_buffers_ud) && out_json[0]) {
            char hdr[64];
            snprintf(hdr, sizeof(hdr), "{\"id\":%llu,\"result\":", req_id);
            return fg_send_str(slot, hdr) && fg_send_str(slot, out_json) && fg_send_str(slot, "}\n");
        }
        char buf[192];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "get_props") == 0) {
        uint64_t eid = fg_extract_obj_u64(params, "id", 0);
        const char* props = "{}";
        for (size_t i = 0; i < g_fg.entity_count; ++i) {
            if (g_fg.entities[i].id == eid) { props = g_fg.entities[i].props_json; break; }
        }
        char buf[768];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":%s}\n", req_id, props);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "set_prop") == 0) {
        uint64_t eid = fg_extract_obj_u64(params, "id", 0);
        char key[128] = {0};
        char val_raw[512] = {0};
        if (!fg_extract_obj_str(params, "key", key, sizeof(key)) ||
            !fg_extract_obj_raw(params, "value", val_raw, sizeof(val_raw))) {
            char err[192];
            snprintf(err, sizeof(err), "{\"id\":%llu,\"error\":{\"code\":-32602,\"message\":\"invalid or truncated set_prop params\"}}\n", req_id);
            return fg_send_str(slot, err);
        }
        if (g_fg.prop_cb) {
            g_fg.prop_cb(eid, key, val_raw, g_fg.prop_ud);
        }
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"ok\":true}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "ui_action") == 0) {
        uint64_t target_id = fg_extract_obj_u64(params, "id", 0);
        char op_name[32] = "click";
        char val_str[192] = "";
        const char* op_obj = fg_find_obj_field(params, "op");
        if (op_obj) {
            fg_extract_obj_str(op_obj, "op", op_name, sizeof(op_name));
            fg_extract_obj_str(op_obj, "value", val_str, sizeof(val_str));
        }
        if (strcmp(op_name, "set_value") == 0) {
            for (size_t i = 0; i < g_fg.ui_count; ++i) {
                if (g_fg.ui[i].id == target_id) {
                    snprintf(g_fg.ui[i].value, sizeof(g_fg.ui[i].value), "%s", val_str);
                    break;
                }
            }
        }
        if (g_fg.ui_cb) g_fg.ui_cb(target_id, op_name, val_str, g_fg.ui_ud);
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"ok\":true}}\n", req_id);
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "clock_op") == 0) {
        const char* op_obj = fg_find_obj_field(params, "op");
        char op_name[32] = {0};
        if (op_obj) fg_extract_obj_str(op_obj, "op", op_name, sizeof(op_name));
        if (strcmp(op_name, "pause") == 0) g_fg.paused = true;
        else if (strcmp(op_name, "resume") == 0) g_fg.paused = false;
        else if (strcmp(op_name, "step") == 0) {
            uint64_t raw_frames = fg_extract_obj_u64(op_obj, "frames", 1);
            if (raw_frames == 0) raw_frames = 1;
            uint32_t frames = raw_frames > UINT32_MAX ? UINT32_MAX : (uint32_t)raw_frames;
            if (UINT32_MAX - g_fg.pending_steps < frames) g_fg.pending_steps = UINT32_MAX;
            else g_fg.pending_steps += frames;
            g_fg.tick += frames;
        } else if (strcmp(op_name, "time_scale") == 0) {
            float sc = fg_extract_obj_f32(op_obj, "scale", g_fg.time_scale);
            if (isfinite(sc)) g_fg.time_scale = sc;
        }
        char buf[256];
        snprintf(buf, sizeof(buf),
            "{\"id\":%llu,\"result\":{\"tick\":%llu,\"sim_time_secs\":%.3f,\"paused\":%s,\"time_scale\":%.3f}}\n",
            req_id, (unsigned long long)g_fg.tick, fg_finite_d(g_fg.sim_time, 0.0),
            g_fg.paused ? "true" : "false", fg_finite_f(g_fg.time_scale, 1.0f));
        return fg_send_str(slot, buf);
    } else if (strcmp(method, "invoke") == 0) {
        char target[128] = {0}, imethod[128] = {0}, args_raw[1024] = "[]";
        fg_extract_obj_str(params, "target", target, sizeof(target));
        fg_extract_obj_str(params, "method", imethod, sizeof(imethod));
        if (!fg_extract_obj_raw(params, "args", args_raw, sizeof(args_raw))) {
            snprintf(args_raw, sizeof(args_raw), "[]");
        }
        if (g_fg.invoke_cb) {
            char out_json[1024] = "{\"ok\":true}";
            g_fg.invoke_cb(target, imethod, args_raw, out_json, sizeof(out_json), g_fg.invoke_ud);
            char head[64];
            snprintf(head, sizeof(head), "{\"id\":%llu,\"result\":", req_id);
            return fg_send_str(slot, head) && fg_send_str(slot, out_json) && fg_send_str(slot, "}\n");
        } else {
            char et[260], em[260], head[640];
            fg_escape_json(target, et, sizeof(et));
            fg_escape_json(imethod, em, sizeof(em));
            snprintf(head, sizeof(head), "{\"id\":%llu,\"result\":{\"invoked\":\"%s\",\"target\":\"%s\",\"args\":", req_id, em, et);
            return fg_send_str(slot, head) && fg_send_str(slot, args_raw) && fg_send_str(slot, "}}\n");
        }
    } else if (strcmp(method, "raycast") == 0) {
        char hits_json[2048] = "[]";
        if (g_fg.raycast_cb) {
            float x = fg_finite_f(fg_extract_obj_f32(params, "x", 0.0f), 0.0f);
            float y = fg_finite_f(fg_extract_obj_f32(params, "y", 0.0f), 0.0f);
            g_fg.raycast_cb(x, y, hits_json, sizeof(hits_json), g_fg.raycast_ud);
        }
        char head[64];
        snprintf(head, sizeof(head), "{\"id\":%llu,\"result\":", req_id);
        return fg_send_str(slot, head) && fg_send_str(slot, hits_json) && fg_send_str(slot, "}\n");
    } else if (strcmp(method, "capture_frame") == 0) {
        char payload_json[1024] = {0};
        if (g_fg.capture_cb && g_fg.capture_cb(payload_json, sizeof(payload_json), g_fg.capture_ud)) {
            char head[64];
            snprintf(head, sizeof(head), "{\"id\":%llu,\"result\":", req_id);
            return fg_send_str(slot, head) && fg_send_str(slot, payload_json) && fg_send_str(slot, "}\n");
        } else {
            char buf[192];
            snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32000,\"message\":\"capture_frame unsupported\"}}\n", req_id);
            return fg_send_str(slot, buf);
        }
    } else {
        char buf[192];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n", req_id);
        return fg_send_str(slot, buf);
    }
}

FG_API void fg_poll(void) {
    if (!g_fg.initialized || g_fg.listen_fd == FG_INVALID_SOCK) return;
    fg_drain_staged_audio();
    /* Accept pending clients into free slots (allows targets() probes alongside live sessions). */
    for (;;) {
        size_t free_idx = FG_MAX_CLIENTS;
        for (size_t i = 0; i < FG_MAX_CLIENTS; ++i) {
            if (g_fg.clients[i].fd == FG_INVALID_SOCK) { free_idx = i; break; }
        }
        if (free_idx == FG_MAX_CLIENTS) break;
        fg_socket_t c = accept(g_fg.listen_fd, NULL, NULL);
        if (c == FG_INVALID_SOCK) break;
        fg_set_nonblocking(c);
        g_fg.clients[free_idx].fd = c;
        g_fg.clients[free_idx].rx_len = 0;
    }

    for (size_t i = 0; i < FG_MAX_CLIENTS; ++i) {
        FgClientSlot* slot = &g_fg.clients[i];
        if (slot->fd == FG_INVALID_SOCK) continue;
        for (;;) {
            size_t avail = (FG_RX_BUF_CAP - 1) - slot->rx_len;
            if (avail == 0) {
                fg_drop_client(slot);
                break;
            }
            int n = (int)recv(slot->fd, slot->rx_buf + slot->rx_len, (int)avail, 0);
            if (n > 0) {
                slot->rx_len += (size_t)n;
                slot->rx_buf[slot->rx_len] = '\0';
                char* start = slot->rx_buf;
                char* nl = NULL;
                bool ok = true;
                while ((nl = strchr(start, '\n')) != NULL) {
                    *nl = '\0';
                    if (nl > start && *(nl - 1) == '\r') *(nl - 1) = '\0';
                    if (*start != '\0') {
                        if (!fg_handle_rpc_line(slot, start)) { ok = false; break; }
                    }
                    start = nl + 1;
                }
                if (!ok || slot->fd == FG_INVALID_SOCK) break;
                size_t remaining = (size_t)(slot->rx_buf + slot->rx_len - start);
                if (remaining > 0 && start != slot->rx_buf) {
                    memmove(slot->rx_buf, start, remaining);
                }
                slot->rx_len = remaining;
                slot->rx_buf[slot->rx_len] = '\0';
            } else if (n == 0) {
                fg_drop_client(slot);
                break;
            } else {
                if (!fg_sock_would_block()) {
                    fg_drop_client(slot);
                }
                break;
            }
        }
    }
}

#endif /* FARSITE_GAME_DEV */

#ifdef __cplusplus
}
#endif
#endif /* FARSITE_GAME_SDK_H */
