// Runnable reference sample: SDL3 + Dear ImGui wired into `farsite-game` in ~5 lines.
// Build: c++ -std=c++17 -DFARSITE_GAME_DEV -DIMGUI_ENABLE_TEST_ENGINE sdl3_imgui_sample.cpp -lSDL3 -limgui
#define FARSITE_GAME_DEV
#define IMGUI_ENABLE_TEST_ENGINE

#include <SDL3/SDL.h>
#include <imgui.h>
#include "../farsite_game_sdk.h"
#include "../farsite_game_imgui.h"

int main() {
    SDL_Init(SDL_INIT_VIDEO);
    fg_init(9911, "SDL3 + ImGui Sample");
    fg_set_scene("MainMenu");

    uint64_t tick = 0;
    float hero_x = 0.0f;
    bool running = true;
    while (running) {
        SDL_Event ev;
        while (SDL_PollEvent(&ev)) {
            if (ev.type == SDL_EVENT_QUIT) running = false;
        }
        fg_poll();
        if (!fg_is_paused() || fg_consume_step()) {
            tick++;
            hero_x += 0.1f;
        }
        fg_begin_frame(tick, (double)tick / 60.0);
        fg_register_entity(1, "Hero", "Player", hero_x, 0.0f, 0.0f, "{\"hp\":100}");
        // Any ImGui::Button / ImGui::InputText submitted here auto-populates WorldSnapshot.ui
        // via ImGuiTestEngineHook_ItemAdd / ImGuiTestEngineHook_ItemInfo!
        fg_set_perf(60.0f, 16.6f);
        SDL_Delay(16);
    }
    fg_shutdown();
    SDL_Quit();
    return 0;
}
