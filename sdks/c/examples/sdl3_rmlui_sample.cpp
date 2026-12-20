// Runnable reference sample: SDL3 + RmlUi wired into `farsite-game` in ~5 lines.
// Build: c++ -std=c++17 -DFARSITE_GAME_DEV sdl3_rmlui_sample.cpp -lSDL3 -lRmlCore
#define FARSITE_GAME_DEV

#include <SDL3/SDL.h>
#include <RmlUi/Core.h>
#include "../farsite_game_sdk.h"
#include "../farsite_game_rmlui.h"

static void on_ui_action(uint64_t ui_id, const char* op, const char* val, void* ud) {
    fg_rmlui_dispatch_action(static_cast<Rml::Context*>(ud), ui_id, op, val);
}

int main() {
    SDL_Init(SDL_INIT_VIDEO);
    Rml::Context* rml = Rml::CreateContext("main", Rml::Vector2i(1280, 720));
    fg_init(9911, "SDL3 + RmlUi Sample");
    fg_set_scene("HudDemo");
    fg_set_callbacks(on_ui_action, nullptr, rml);

    uint64_t tick = 0;
    bool running = true;
    while (running) {
        SDL_Event ev;
        while (SDL_PollEvent(&ev)) {
            if (ev.type == SDL_EVENT_QUIT) running = false;
        }
        fg_poll();
        if (!fg_is_paused() || fg_consume_step()) {
            tick++;
            if (rml) rml->Update();
        }
        fg_begin_frame(tick, (double)tick / 60.0);
        fg_register_entity(1, "Hero", "Player", 0.0f, 0.0f, 0.0f, "{\"hp\":100}");
        fg_rmlui_sync_context(rml);
        SDL_Delay(16);
    }
    fg_shutdown();
    SDL_Quit();
    return 0;
}
