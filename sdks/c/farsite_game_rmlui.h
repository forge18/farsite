/*
 * farsite_game_rmlui.h — 1-line RmlUi DOM adapter for `farsite-game`.
 *
 * Call `fg_rmlui_sync_context(rml_context)` once per frame in dev builds to expose the full
 * RmlUi HTML/CSS element tree (GetBox(), GetAbsoluteOffset(), tags, IDs, text) to `farsite-game`
 * and dispatch semantic `click`/`focus`/`set_value` events via Rml::Element::DispatchEvent().
 */
#ifndef FARSITE_GAME_RMLUI_H
#define FARSITE_GAME_RMLUI_H

#include "farsite_game_sdk.h"

#ifdef FARSITE_GAME_DEV
#include <RmlUi/Core/Context.h>
#include <RmlUi/Core/Element.h>
#include <RmlUi/Core/ElementDocument.h>
#include <RmlUi/Core/Elements/ElementFormControlInput.h>

inline uint64_t fg_rmlui_hash(const Rml::Element* el) {
    return (uint64_t)(uintptr_t)el;
}

inline const char* fg_rmlui_role(const Rml::String& tag) {
    if (tag == "button") return "button";
    if (tag == "input" || tag == "textarea") return "textbox";
    if (tag == "select") return "combobox";
    if (tag == "progress") return "progressbar";
    if (tag == "p" || tag == "span" || tag == "h1" || tag == "h2" || tag == "label") return "label";
    return "group";
}

inline void fg_rmlui_walk(Rml::Element* el) {
    if (!el) return;
    Rml::Vector2f offset = el->GetAbsoluteOffset(Rml::BoxArea::Border);
    Rml::Vector2f size = el->GetBox().GetSize(Rml::BoxArea::Border);
    FgRect rect{ offset.x, offset.y, size.x, size.y };
    Rml::String label = !el->GetId().empty() ? el->GetId() : el->GetInnerRML();
    bool visible = el->IsVisible();
    bool enabled = !el->HasAttribute("disabled");
    fg_register_ui(
        fg_rmlui_hash(el),
        fg_rmlui_role(el->GetTagName()),
        label.c_str(),
        el->GetAttribute<Rml::String>("value", "").c_str(),
        rect,
        visible,
        enabled
    );
    for (int i = 0; i < el->GetNumChildren(); ++i) {
        fg_rmlui_walk(el->GetChild(i));
    }
}

inline void fg_rmlui_sync_context(Rml::Context* ctx) {
    if (!ctx) return;
    for (int i = 0; i < ctx->GetNumDocuments(); ++i) {
        fg_rmlui_walk(ctx->GetDocument(i));
    }
}

inline bool fg_rmlui_dispatch_action(
    Rml::Context* ctx, uint64_t ui_id, const char* op, const char* value
) {
    if (!ctx) return false;
    auto* el = reinterpret_cast<Rml::Element*>((uintptr_t)ui_id);
    if (!el) return false;
    Rml::Dictionary params;
    if (strcmp(op, "click") == 0) {
        el->DispatchEvent(Rml::EventId::Click, params);
        return true;
    }
    if (strcmp(op, "focus") == 0) {
        el->Focus();
        return true;
    }
    if (strcmp(op, "set_value") == 0 && value) {
        if (auto* input = rmlui_dynamic_cast<Rml::ElementFormControlInput*>(el)) {
            input->SetValue(value);
            return true;
        }
    }
    return false;
}

#else
namespace Rml { class Context; }
inline void fg_rmlui_sync_context(Rml::Context*) {}
inline bool fg_rmlui_dispatch_action(Rml::Context*, uint64_t, const char*, const char*) { return false; }
#endif

#endif /* FARSITE_GAME_RMLUI_H */
