/*
 * farsite_game_sdk.hpp — Engine-agnostic, zero-dependency C++17 dev SDK binding for `farsite-game`.
 *
 * Wraps `../c/farsite_game_sdk.h` with RAII lifecycle, `std::string_view`, and `std::function`
 * callbacks. Compile with `-DFARSITE_GAME_DEV` in dev builds; compiles to no-ops in release.
 */
#ifndef FARSITE_GAME_SDK_HPP
#define FARSITE_GAME_SDK_HPP

#include "../c/farsite_game_sdk.h"

#include <cstdint>
#include <cstdio>
#include <functional>
#include <string>
#include <string_view>

namespace farsite::game {

struct Rect {
    float x = 0.0f;
    float y = 0.0f;
    float width = 0.0f;
    float height = 0.0f;
};

struct Vec3 {
    float x = 0.0f;
    float y = 0.0f;
    float z = 0.0f;
};

class Sdk {
public:
    using UiActionHandler = std::function<void(uint64_t ui_id, std::string_view op, std::string_view value)>;
    using SetPropHandler = std::function<void(uint64_t entity_id, std::string_view key, std::string_view value_json)>;
    using InvokeHandler = std::function<std::string(std::string_view target, std::string_view method, std::string_view args_json)>;
    using RaycastHandler = std::function<std::string(float x, float y)>;
    using CaptureFrameHandler = std::function<std::string()>;
    using SendInputHandler = std::function<void(std::string_view event_json)>;
    using AudioCaptureHandler = std::function<std::string(uint64_t duration_ms)>;
    using AudioMuteHandler = std::function<void(bool muted)>;
    using SetDebugDrawHandler = std::function<void(std::string_view mode)>;
    using CaptureBuffersHandler = std::function<std::string(std::string_view kinds_json)>;

    explicit Sdk(uint16_t port = 9911, std::string_view title = "CustomGame") {
#ifdef FARSITE_GAME_DEV
        std::string t(title);
        active_ = fg_init(port, t.c_str());
        if (active_) {
            fg_set_metadata("cpp", nullptr, nullptr);
            fg_on_ui_action(&Sdk::ui_trampoline, this);
            fg_on_set_prop(&Sdk::prop_trampoline, this);
        }
#else
        (void)port;
        (void)title;
        active_ = true;
#endif
    }

    ~Sdk() {
        if (active_) {
            fg_set_callbacks(nullptr, nullptr, nullptr);
            fg_set_ext_callbacks(nullptr, nullptr, nullptr, nullptr);
            fg_set_input_callback(nullptr, nullptr);
            fg_on_audio_mute(nullptr, nullptr);
            fg_set_media_callbacks(nullptr, nullptr, nullptr, nullptr);
            fg_shutdown();
        }
    }

    Sdk(const Sdk&) = delete;
    Sdk& operator=(const Sdk&) = delete;

    bool is_active() const noexcept { return active_; }

    void set_scene(std::string_view scene) {
#ifdef FARSITE_GAME_DEV
        std::string s(scene);
        fg_set_scene(s.c_str());
#else
        (void)scene;
#endif
    }

    void begin_frame(uint64_t tick, double sim_time_secs) {
        fg_begin_frame(tick, sim_time_secs);
    }

    void register_entity(
        uint64_t id,
        std::string_view name,
        std::string_view kind,
        Vec3 pos,
        std::string_view props_json = "{}"
    ) {
#ifdef FARSITE_GAME_DEV
        std::string n(name);
        std::string k(kind);
        std::string p(props_json);
        fg_register_entity(id, n.c_str(), k.c_str(), pos.x, pos.y, pos.z, p.c_str());
#else
        (void)id; (void)name; (void)kind; (void)pos; (void)props_json;
#endif
    }

    void register_ui(
        uint64_t id,
        std::string_view role,
        std::string_view name,
        Rect rect,
        std::string_view value = "",
        bool visible = true,
        bool enabled = true
    ) {
#ifdef FARSITE_GAME_DEV
        std::string r(role);
        std::string n(name);
        std::string v(value);
        fg_register_ui(id, r.c_str(), n.c_str(), v.c_str(), FgRect{rect.x, rect.y, rect.width, rect.height}, visible, enabled);
#else
        (void)id; (void)role; (void)name; (void)rect; (void)value; (void)visible; (void)enabled;
#endif
    }

    void log(std::string_view level, std::string_view message) {
#ifdef FARSITE_GAME_DEV
        std::string l(level);
        std::string m(message);
        fg_log(l.c_str(), m.c_str());
#else
        (void)level; (void)message;
#endif
    }

    void set_perf(float fps, float frame_time_ms) { fg_set_perf(fps, frame_time_ms); }

    void set_camera(std::string_view camera_json) {
#ifdef FARSITE_GAME_DEV
        std::string c(camera_json);
        fg_set_camera(c.c_str());
#else
        (void)camera_json;
#endif
    }

    void set_audio(std::string_view audio_json) {
#ifdef FARSITE_GAME_DEV
        std::string a(audio_json);
        fg_set_audio(a.c_str());
#else
        (void)audio_json;
#endif
    }

    void set_metadata(std::string_view language, std::string_view framework = "", std::string_view ui = "") {
#ifdef FARSITE_GAME_DEV
        std::string l(language), f(framework), u(ui);
        fg_set_metadata(l.empty() ? nullptr : l.c_str(), f.empty() ? nullptr : f.c_str(), u.empty() ? nullptr : u.c_str());
#else
        (void)language; (void)framework; (void)ui;
#endif
    }

    void set_hint(std::string_view capability, std::string_view hint) {
#ifdef FARSITE_GAME_DEV
        std::string c(capability), h(hint);
        fg_set_hint(c.c_str(), h.c_str());
#else
        (void)capability; (void)hint;
#endif
    }

    void on_audio_mute(AudioMuteHandler handler) {
        audio_mute_handler_ = std::move(handler);
        if (active_) fg_on_audio_mute(audio_mute_handler_ ? &Sdk::audio_mute_trampoline : nullptr, this);
    }

    void on_ui_action(UiActionHandler handler) { ui_handler_ = std::move(handler); }
    void on_set_prop(SetPropHandler handler) { prop_handler_ = std::move(handler); }

    void on_invoke(InvokeHandler handler) {
        invoke_handler_ = std::move(handler);
        sync_ext_callbacks();
    }

    void on_raycast(RaycastHandler handler) {
        raycast_handler_ = std::move(handler);
        sync_ext_callbacks();
    }

    void on_capture_frame(CaptureFrameHandler handler) {
        capture_handler_ = std::move(handler);
        sync_ext_callbacks();
    }

    void on_send_input(SendInputHandler handler) {
        input_handler_ = std::move(handler);
        if (active_) {
            fg_set_input_callback(input_handler_ ? &Sdk::input_trampoline : nullptr, this);
        }
    }

    void on_audio_capture(AudioCaptureHandler handler) {
        audio_capture_handler_ = std::move(handler);
        sync_media_callbacks();
    }

    void on_set_debug_draw(SetDebugDrawHandler handler) {
        debug_draw_handler_ = std::move(handler);
        sync_media_callbacks();
    }

    void on_capture_buffers(CaptureBuffersHandler handler) {
        capture_buffers_handler_ = std::move(handler);
        sync_media_callbacks();
    }

    void poll() { fg_poll(); }
    bool is_paused() const noexcept { return fg_is_paused(); }
    bool consume_step() noexcept { return fg_consume_step(); }
    float time_scale() const noexcept { return fg_time_scale(); }
    double effective_dt(double raw_dt) noexcept { return fg_effective_dt(raw_dt); }

private:
    void sync_ext_callbacks() {
        if (!active_) return;
        fg_set_ext_callbacks(
            invoke_handler_ ? &Sdk::invoke_trampoline : nullptr,
            raycast_handler_ ? &Sdk::raycast_trampoline : nullptr,
            capture_handler_ ? &Sdk::capture_trampoline : nullptr,
            this
        );
    }

    void sync_media_callbacks() {
        if (!active_) return;
        fg_set_media_callbacks(
            audio_capture_handler_ ? &Sdk::audio_capture_trampoline : nullptr,
            debug_draw_handler_ ? &Sdk::debug_draw_trampoline : nullptr,
            capture_buffers_handler_ ? &Sdk::capture_buffers_trampoline : nullptr,
            this
        );
    }

    static void audio_mute_trampoline(bool muted, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->audio_mute_handler_) self->audio_mute_handler_(muted);
        } catch (...) {
        }
    }

    static void ui_trampoline(uint64_t ui_id, const char* op, const char* val, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->ui_handler_) {
                self->ui_handler_(ui_id, op ? op : "", val ? val : "");
            }
        } catch (...) {
        }
    }

    static void prop_trampoline(uint64_t id, const char* key, const char* val_json, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->prop_handler_) {
                self->prop_handler_(id, key ? key : "", val_json ? val_json : "");
            }
        } catch (...) {
        }
    }

    static void invoke_trampoline(const char* target, const char* method, const char* args_json, char* out, size_t cap, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->invoke_handler_) {
                std::string res = self->invoke_handler_(target ? target : "", method ? method : "", args_json ? args_json : "[]");
                if (res.empty()) {
                    std::snprintf(out, cap, "null");
                } else if (res.size() < cap) {
                    std::snprintf(out, cap, "%s", res.c_str());
                } else {
                    std::snprintf(out, cap, "{\"error\":\"response too large\"}");
                }
            }
        } catch (...) {
            std::snprintf(out, cap, "{\"error\":\"invoke callback threw exception\"}");
        }
    }

    static void raycast_trampoline(float x, float y, char* out, size_t cap, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->raycast_handler_) {
                std::string res = self->raycast_handler_(x, y);
                if (!res.empty() && res.size() < cap) {
                    std::snprintf(out, cap, "%s", res.c_str());
                } else {
                    std::snprintf(out, cap, "[]");
                }
            }
        } catch (...) {
            std::snprintf(out, cap, "[]");
        }
    }

    static bool capture_trampoline(char* out, size_t cap, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->capture_handler_) {
                std::string res = self->capture_handler_();
                if (!res.empty() && res.size() < cap) {
                    std::snprintf(out, cap, "%s", res.c_str());
                    return true;
                }
            }
        } catch (...) {
        }
        return false;
    }

    static void input_trampoline(const char* event_json, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->input_handler_) {
                self->input_handler_(event_json ? event_json : "{}");
            }
        } catch (...) {
        }
    }

    static bool audio_capture_trampoline(uint64_t duration_ms, char* out, size_t cap, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->audio_capture_handler_) {
                std::string res = self->audio_capture_handler_(duration_ms);
                if (!res.empty() && res.size() < cap) {
                    std::snprintf(out, cap, "%s", res.c_str());
                    return true;
                }
            }
        } catch (...) {
        }
        return false;
    }

    static void debug_draw_trampoline(const char* mode, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->debug_draw_handler_) {
                self->debug_draw_handler_(mode ? mode : "normal");
            }
        } catch (...) {
        }
    }

    static bool capture_buffers_trampoline(const char* kinds_json, char* out, size_t cap, void* ud) noexcept {
        try {
            auto* self = static_cast<Sdk*>(ud);
            if (self && self->capture_buffers_handler_) {
                std::string res = self->capture_buffers_handler_(kinds_json ? kinds_json : "[]");
                if (!res.empty() && res.size() < cap) {
                    std::snprintf(out, cap, "%s", res.c_str());
                    return true;
                }
            }
        } catch (...) {
        }
        return false;
    }

    bool active_ = false;
    UiActionHandler ui_handler_;
    SetPropHandler prop_handler_;
    InvokeHandler invoke_handler_;
    RaycastHandler raycast_handler_;
    CaptureFrameHandler capture_handler_;
    SendInputHandler input_handler_;
    AudioCaptureHandler audio_capture_handler_;
    AudioMuteHandler audio_mute_handler_;
    SetDebugDrawHandler debug_draw_handler_;
    CaptureBuffersHandler capture_buffers_handler_;
};

} // namespace farsite::game

#endif /* FARSITE_GAME_SDK_HPP */
