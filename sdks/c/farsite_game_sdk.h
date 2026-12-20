/*
 * farsite_game_sdk.h — Engine-agnostic, zero-dependency single-header C/C++ dev SDK.
 *
 * Compile with -DFARSITE_GAME_DEV to enable a local loopback JSON-RPC endpoint (default 127.0.0.1:9911)
 * that feeds directly into `farsite-game --engine sdk attach sdk://127.0.0.1:9911`.
 * Without FARSITE_GAME_DEV, every API compiles down to an empty inline no-op for release builds.
 */
#ifndef FARSITE_GAME_SDK_H
#define FARSITE_GAME_SDK_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FgRect {
    float x, y, width, height;
} FgRect;

typedef void (*FgUiActionCb)(uint64_t ui_id, const char* op, const char* value, void* user_data);
typedef void (*FgSetPropCb)(uint64_t entity_id, const char* key, const char* value_json, void* user_data);

#ifndef FARSITE_GAME_DEV

static inline bool fg_init(uint16_t port, const char* title) { (void)port; (void)title; return true; }
static inline void fg_shutdown(void) {}
static inline void fg_set_scene(const char* name) { (void)name; }
static inline void fg_begin_frame(uint64_t tick, double sim_time_secs) { (void)tick; (void)sim_time_secs; }
static inline void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json) {
    (void)id; (void)name; (void)kind; (void)x; (void)y; (void)z; (void)props_json;
}
static inline void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled) {
    (void)id; (void)role; (void)name; (void)value; (void)rect; (void)visible; (void)enabled;
}
static inline void fg_log(const char* level, const char* message) { (void)level; (void)message; }
static inline void fg_set_perf(float fps, float frame_time_ms) { (void)fps; (void)frame_time_ms; }
static inline void fg_set_callbacks(FgUiActionCb ui_cb, FgSetPropCb prop_cb, void* user_data) {
    (void)ui_cb; (void)prop_cb; (void)user_data;
}
static inline void fg_poll(void) {}
static inline bool fg_is_paused(void) { return false; }
static inline bool fg_consume_step(void) { return false; }

#else /* FARSITE_GAME_DEV */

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
  #include <sys/socket.h>
  #include <unistd.h>
  typedef int fg_socket_t;
  #define FG_INVALID_SOCK (-1)
  #define fg_close_sock close
#endif

#define FG_MAX_ENTITIES 256
#define FG_MAX_UI 256
#define FG_MAX_LOGS 64

typedef struct {
    uint64_t id;
    char name[64];
    char kind[64];
    float x, y, z;
    char props_json[256];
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
    fg_socket_t listen_fd;
    fg_socket_t client_fd;
    char title[64];
    char scene[64];
    uint64_t tick;
    double sim_time;
    bool paused;
    uint32_t pending_steps;
    float fps;
    float frame_time_ms;
    FgEntitySlot entities[FG_MAX_ENTITIES];
    size_t entity_count;
    FgUiSlot ui[FG_MAX_UI];
    size_t ui_count;
    FgLogSlot logs[FG_MAX_LOGS];
    size_t log_count;
    FgUiActionCb ui_cb;
    FgSetPropCb prop_cb;
    void* user_data;
} FgState;

static FgState g_fg = { FG_INVALID_SOCK, FG_INVALID_SOCK, "CustomGame", "Main", 1, 0.0, false, 0, 60.0f, 16.6f };

static inline void fg_set_nonblocking(fg_socket_t fd) {
#ifdef _WIN32
    u_long mode = 1;
    ioctlsocket(fd, FIONBIO, &mode);
#else
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) fcntl(fd, F_SETFL, flags | O_NONBLOCK);
#endif
}

static inline bool fg_init(uint16_t port, const char* title) {
#ifdef _WIN32
    WSADATA wsa;
    WSAStartup(MAKEWORD(2, 2), &wsa);
#endif
    snprintf(g_fg.title, sizeof(g_fg.title), "%s", title ? title : "CustomGame");
    g_fg.listen_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (g_fg.listen_fd == FG_INVALID_SOCK) return false;
    int opt = 1;
    setsockopt(g_fg.listen_fd, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(port ? port : 9911);
    if (bind(g_fg.listen_fd, (struct sockaddr*)&addr, sizeof(addr)) != 0 || listen(g_fg.listen_fd, 2) != 0) {
        fg_close_sock(g_fg.listen_fd);
        g_fg.listen_fd = FG_INVALID_SOCK;
        return false;
    }
    fg_set_nonblocking(g_fg.listen_fd);
    return true;
}

static inline void fg_shutdown(void) {
    if (g_fg.client_fd != FG_INVALID_SOCK) { fg_close_sock(g_fg.client_fd); g_fg.client_fd = FG_INVALID_SOCK; }
    if (g_fg.listen_fd != FG_INVALID_SOCK) { fg_close_sock(g_fg.listen_fd); g_fg.listen_fd = FG_INVALID_SOCK; }
}

static inline void fg_set_scene(const char* name) {
    snprintf(g_fg.scene, sizeof(g_fg.scene), "%s", name ? name : "Main");
}

static inline void fg_begin_frame(uint64_t tick, double sim_time_secs) {
    g_fg.tick = tick;
    g_fg.sim_time = sim_time_secs;
    g_fg.entity_count = 0;
    g_fg.ui_count = 0;
}

static inline void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json) {
    if (g_fg.entity_count >= FG_MAX_ENTITIES) return;
    FgEntitySlot* e = &g_fg.entities[g_fg.entity_count++];
    e->id = id;
    snprintf(e->name, sizeof(e->name), "%s", name ? name : "Entity");
    snprintf(e->kind, sizeof(e->kind), "%s", kind ? kind : "Entity");
    e->x = x; e->y = y; e->z = z;
    snprintf(e->props_json, sizeof(e->props_json), "%s", props_json ? props_json : "{}");
}

static inline void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled) {
    if (g_fg.ui_count >= FG_MAX_UI) return;
    FgUiSlot* u = &g_fg.ui[g_fg.ui_count++];
    u->id = id;
    snprintf(u->role, sizeof(u->role), "%s", role ? role : "unknown");
    snprintf(u->name, sizeof(u->name), "%s", name ? name : "");
    snprintf(u->value, sizeof(u->value), "%s", value ? value : "");
    u->rect = rect; u->visible = visible; u->enabled = enabled;
}

static inline void fg_log(const char* level, const char* message) {
    if (g_fg.log_count >= FG_MAX_LOGS) return;
    FgLogSlot* l = &g_fg.logs[g_fg.log_count++];
    snprintf(l->level, sizeof(l->level), "%s", level ? level : "info");
    snprintf(l->message, sizeof(l->message), "%s", message ? message : "");
}

static inline void fg_set_perf(float fps, float frame_time_ms) {
    g_fg.fps = fps;
    g_fg.frame_time_ms = frame_time_ms;
}

static inline void fg_set_callbacks(FgUiActionCb ui_cb, FgSetPropCb prop_cb, void* user_data) {
    g_fg.ui_cb = ui_cb;
    g_fg.prop_cb = prop_cb;
    g_fg.user_data = user_data;
}

static inline bool fg_is_paused(void) { return g_fg.paused; }
static inline bool fg_consume_step(void) {
    if (g_fg.pending_steps > 0) { g_fg.pending_steps--; return true; }
    return false;
}

static inline void fg_send_str(fg_socket_t fd, const char* s) {
    send(fd, s, (int)strlen(s), 0);
}

static inline void fg_handle_rpc_line(fg_socket_t fd, const char* line) {
    unsigned long long req_id = 1;
    const char* id_pos = strstr(line, "\"id\":");
    if (id_pos) req_id = strtoull(id_pos + 5, NULL, 10);

    if (strstr(line, "\"handshake\"")) {
        char buf[512];
        snprintf(buf, sizeof(buf),
            "{\"id\":%llu,\"result\":{\"title\":\"%s\",\"capabilities\":{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"core_default\",\"renderer\":\"core_default\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"single_step\":true}}}\n",
            req_id, g_fg.title);
        fg_send_str(fd, buf);
    } else if (strstr(line, "\"snapshot\"")) {
        char head[512];
        snprintf(head, sizeof(head),
            "{\"id\":%llu,\"result\":{\"scene\":\"%s\",\"clock\":{\"tick\":%llu,\"sim_time_secs\":%.3f,\"paused\":%s,\"time_scale\":1.0},\"perf\":{\"fps\":%.2f,\"frame_time_ms\":%.2f},\"entities\":[",
            req_id, g_fg.scene, (unsigned long long)g_fg.tick, g_fg.sim_time,
            g_fg.paused ? "true" : "false", g_fg.fps, g_fg.frame_time_ms);
        fg_send_str(fd, head);
        for (size_t i = 0; i < g_fg.entity_count; ++i) {
            FgEntitySlot* e = &g_fg.entities[i];
            char item[768];
            snprintf(item, sizeof(item),
                "%s{\"id\":%llu,\"name\":\"%s\",\"kind\":\"%s\",\"path\":\"/%s\",\"active\":true,\"in_frustum\":true,\"transform\":{\"position\":{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}},\"properties\":%s}",
                i ? "," : "", (unsigned long long)e->id, e->name, e->kind, e->name, e->x, e->y, e->z, e->props_json);
            fg_send_str(fd, item);
        }
        fg_send_str(fd, "],\"ui\":[");
        for (size_t i = 0; i < g_fg.ui_count; ++i) {
            FgUiSlot* u = &g_fg.ui[i];
            char item[512];
            snprintf(item, sizeof(item),
                "%s{\"id\":%llu,\"role\":\"%s\",\"name\":\"%s\",\"value\":\"%s\",\"rect\":{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f},\"states\":[%s%s],\"actions\":[\"click\",\"focus\"]}",
                i ? "," : "", (unsigned long long)u->id, u->role, u->name, u->value,
                u->rect.x, u->rect.y, u->rect.width, u->rect.height,
                u->visible ? "\"visible\"" : "\"offscreen\"",
                u->enabled ? ",\"enabled\"" : "");
            fg_send_str(fd, item);
        }
        fg_send_str(fd, "],\"logs\":[");
        for (size_t i = 0; i < g_fg.log_count; ++i) {
            char item[320];
            snprintf(item, sizeof(item), "%s{\"level\":\"%s\",\"message\":\"%s\"}",
                i ? "," : "", g_fg.logs[i].level, g_fg.logs[i].message);
            fg_send_str(fd, item);
        }
        g_fg.log_count = 0;
        fg_send_str(fd, "]}}\n");
    } else if (strstr(line, "\"clock_op\"")) {
        if (strstr(line, "\"pause\"")) g_fg.paused = true;
        else if (strstr(line, "\"resume\"")) g_fg.paused = false;
        else if (strstr(line, "\"step\"")) { g_fg.pending_steps += 1; g_fg.tick += 1; }
        char buf[256];
        snprintf(buf, sizeof(buf),
            "{\"id\":%llu,\"result\":{\"tick\":%llu,\"sim_time_secs\":%.3f,\"paused\":%s,\"time_scale\":1.0}}\n",
            req_id, (unsigned long long)g_fg.tick, g_fg.sim_time, g_fg.paused ? "true" : "false");
        fg_send_str(fd, buf);
    } else {
        if (strstr(line, "\"ui_action\"") && g_fg.ui_cb) {
            const char* idp = strstr(line, "\"params\":{\"id\":");
            uint64_t target_id = idp ? strtoull(idp + 15, NULL, 10) : 0;
            g_fg.ui_cb(target_id, "click", "", g_fg.user_data);
        }
        char buf[128];
        snprintf(buf, sizeof(buf), "{\"id\":%llu,\"result\":{\"ok\":true}}\n", req_id);
        fg_send_str(fd, buf);
    }
}

static inline void fg_poll(void) {
    if (g_fg.listen_fd == FG_INVALID_SOCK) return;
    if (g_fg.client_fd == FG_INVALID_SOCK) {
        fg_socket_t c = accept(g_fg.listen_fd, NULL, NULL);
        if (c != FG_INVALID_SOCK) {
            fg_set_nonblocking(c);
            g_fg.client_fd = c;
        }
    }
    if (g_fg.client_fd == FG_INVALID_SOCK) return;
    char buf[4096];
    int n = (int)recv(g_fg.client_fd, buf, sizeof(buf) - 1, 0);
    if (n > 0) {
        buf[n] = '\0';
        char* save = NULL;
        for (char* line = strtok_r(buf, "\n", &save); line; line = strtok_r(NULL, "\n", &save)) {
            fg_handle_rpc_line(g_fg.client_fd, line);
        }
    } else if (n == 0) {
        fg_close_sock(g_fg.client_fd);
        g_fg.client_fd = FG_INVALID_SOCK;
    }
}

#endif /* FARSITE_GAME_DEV */

#ifdef __cplusplus
}
#endif
#endif /* FARSITE_GAME_SDK_H */
