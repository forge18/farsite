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

    explicit Sdk(uint16_t port = 9911, std::string title = "CustomGame")
        : active_(fg_init(port, title.c_str())) {
        fg_set_callbacks(&Sdk::ui_trampoline, &Sdk::prop_trampoline, this);
    }

    ~Sdk() {
        if (active_) {
            fg_set_callbacks(nullptr, nullptr, nullptr);
            fg_shutdown();
        }
    }

    Sdk(const Sdk&) = delete;
    Sdk& operator=(const Sdk&) = delete;

    bool is_active() const noexcept { return active_; }

    void set_scene(std::string_view scene) {
        std::string s(scene);
        fg_set_scene(s.c_str());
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
        std::string n(name);
        std::string k(kind);
        std::string p(props_json);
        fg_register_entity(id, n.c_str(), k.c_str(), pos.x, pos.y, pos.z, p.c_str());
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
        std::string r(role);
        std::string n(name);
        std::string v(value);
        fg_register_ui(id, r.c_str(), n.c_str(), v.c_str(), FgRect{rect.x, rect.y, rect.width, rect.height}, visible, enabled);
    }

    void log(std::string_view level, std::string_view message) {
        std::string l(level);
        std::string m(message);
        fg_log(l.c_str(), m.c_str());
    }

    void set_perf(float fps, float frame_time_ms) { fg_set_perf(fps, frame_time_ms); }

    void on_ui_action(UiActionHandler handler) { ui_handler_ = std::move(handler); }
    void on_set_prop(SetPropHandler handler) { prop_handler_ = std::move(handler); }

    void poll() { fg_poll(); }
    bool is_paused() const noexcept { return fg_is_paused(); }
    bool consume_step() noexcept { return fg_consume_step(); }

private:
    static void ui_trampoline(uint64_t ui_id, const char* op, const char* val, void* ud) {
        auto* self = static_cast<Sdk*>(ud);
        if (self && self->ui_handler_) {
            self->ui_handler_(ui_id, op ? op : "", val ? val : "");
        }
    }

    static void prop_trampoline(uint64_t id, const char* key, const char* val_json, void* ud) {
        auto* self = static_cast<Sdk*>(ud);
        if (self && self->prop_handler_) {
            self->prop_handler_(id, key ? key : "", val_json ? val_json : "");
        }
    }

    bool active_ = false;
    UiActionHandler ui_handler_;
    SetPropHandler prop_handler_;
};

} // namespace farsite::game

#endif /* FARSITE_GAME_SDK_HPP */
