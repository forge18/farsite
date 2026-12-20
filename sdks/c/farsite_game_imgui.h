/*
 * farsite_game_imgui.h — Zero-widget-code Dear ImGui module for `farsite-game`.
 *
 * Enable Dear ImGui's official test-engine hooks in imconfig.h (or build flags):
 *   #define IMGUI_ENABLE_TEST_ENGINE
 *   #define FARSITE_GAME_DEV
 *
 * Include this header in one C++ translation unit after <imgui.h> and <imgui_internal.h>.
 * Every ImGui widget automatically registers its ImGuiID, ImRect, label, and status flags
 * into `farsite_game_sdk.h` with zero changes to game UI code.
 */
#ifndef FARSITE_GAME_IMGUI_H
#define FARSITE_GAME_IMGUI_H

#include "farsite_game_sdk.h"

#if defined(FARSITE_GAME_DEV) && defined(IMGUI_ENABLE_TEST_ENGINE)

#include <imgui.h>
#include <imgui_internal.h>

inline void fg_imgui_strip_id(const char* label, char* out, size_t cap) {
    size_t i = 0;
    while (label && label[i] && i + 1 < cap) {
        if (label[i] == '#' && label[i + 1] == '#') break;
        out[i] = label[i];
        ++i;
    }
    out[i] = '\0';
}

/* Official Dear ImGui hook fired on every widget submission (ImGui::Button, Slider, InputText, etc.).
 * Non-inline so the single C++ TU that includes this header exports strong symbols for imgui.cpp. */
void ImGuiTestEngineHook_ItemAdd(
    ImGuiContext* ctx, ImGuiID id, const ImRect& bb, const ImGuiLastItemData* item_data
) {
    (void)ctx;
    bool visible = !bb.IsInverted() && bb.GetWidth() > 0.0f && bb.GetHeight() > 0.0f;
    bool enabled = !item_data || (item_data->InFlags & ImGuiItemFlags_Disabled) == 0;
    FgRect r{ bb.Min.x, bb.Min.y, bb.GetWidth(), bb.GetHeight() };
    fg_register_ui((uint64_t)id, "widget", "", "", r, visible, enabled);
}

/* Official Dear ImGui hook fired with human-readable widget label & status flags. */
void ImGuiTestEngineHook_ItemInfo(
    ImGuiContext* ctx, ImGuiID id, const char* label, ImGuiItemStatusFlags flags
) {
    (void)ctx;
    char clean[96];
    fg_imgui_strip_id(label, clean, sizeof(clean));
    const char* role = (flags & ImGuiItemStatusFlags_Checkable) ? "checkbox"
                     : (flags & ImGuiItemStatusFlags_Inputable) ? "textbox"
                     : "button";
    for (size_t i = 0; i < g_fg.ui_count; ++i) {
        if (g_fg.ui[i].id == (uint64_t)id) {
            snprintf(g_fg.ui[i].role, sizeof(g_fg.ui[i].role), "%s", role);
            snprintf(g_fg.ui[i].name, sizeof(g_fg.ui[i].name), "%s", clean);
            return;
        }
    }
    FgRect zero{ 0.0f, 0.0f, 0.0f, 0.0f };
    fg_register_ui((uint64_t)id, role, clean, "", zero, true, true);
}

void ImGuiTestEngineHook_IdInfo(ImGuiContext*, ImGuiID, ImGuiDataType, const void*) {}
void ImGuiTestEngineHook_Log(ImGuiContext*, const char* fmt, ...) { (void)fmt; }

#elif defined(IMGUI_ENABLE_TEST_ENGINE)

#include <imgui.h>
#include <imgui_internal.h>

void ImGuiTestEngineHook_ItemAdd(ImGuiContext*, ImGuiID, const ImRect&, const ImGuiLastItemData*) {}
void ImGuiTestEngineHook_ItemInfo(ImGuiContext*, ImGuiID, const char*, ImGuiItemStatusFlags) {}
void ImGuiTestEngineHook_IdInfo(ImGuiContext*, ImGuiID, ImGuiDataType, const void*) {}
void ImGuiTestEngineHook_Log(ImGuiContext*, const char*, ...) {}

#endif /* FARSITE_GAME_DEV && IMGUI_ENABLE_TEST_ENGINE */
#endif /* FARSITE_GAME_IMGUI_H */
