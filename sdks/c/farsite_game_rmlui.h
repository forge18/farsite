/*
 * farsite_game_rmlui.h — 1-line RmlUi DOM adapter for `farsite-game`.
 *
 * Call `fg_rmlui_sync_context(rml_context)` once per frame in dev builds to expose the full
 * RmlUi HTML/CSS element tree (GetBox(), GetAbsoluteOffset(), tags, IDs, text) to `farsite-game`
 * and dispatch semantic `click`/`focus`/`set_value` events via Rml::Element::DispatchEvent().
 *
 * Safety: Elements are indexed in a per-frame handle table and validated against `ctx` before
 * dispatch, eliminating raw-pointer casts / use-after-free on stale or forged RPC IDs.
 */
#ifndef FARSITE_GAME_RMLUI_H
#define FARSITE_GAME_RMLUI_H

#include "farsite_game_sdk.h"

#ifdef FARSITE_GAME_DEV
#include <RmlUi/Core/Context.h>
#include <RmlUi/Core/Element.h>
#include <RmlUi/Core/ElementDocument.h>
#include <RmlUi/Core/ElementText.h>
#include <RmlUi/Core/Elements/ElementFormControlInput.h>
#include <RmlUi/Core/Elements/ElementFormControlSelect.h>
#include <RmlUi/Core/Elements/ElementFormControlTextArea.h>
#include <cstring>

struct FgRmlSlot {
    uint64_t id;
    Rml::Element* element;
};

struct FgRmlRegistry {
    FgRmlSlot slots[FG_MAX_UI];
    size_t count = 0;
};

inline FgRmlRegistry g_fg_rml;

inline uint64_t fg_rmlui_stable_id(uint64_t parent_id, const Rml::String& tag, const Rml::String& id_attr, int sibling_idx) {
    uint64_t h = 0xcbf29ce484222325ULL ^ (parent_id * 0x9e3779b97f4a7c15ULL);
    for (unsigned char c : tag) { h ^= c; h *= 0x0100000001b3ULL; }
    h ^= 0xffULL; h *= 0x0100000001b3ULL;
    for (unsigned char c : id_attr) { h ^= c; h *= 0x0100000001b3ULL; }
    h ^= (uint64_t)(unsigned int)sibling_idx;
    h *= 0x0100000001b3ULL;
    return h ? h : 1ULL;
}

inline const char* fg_rmlui_role(const Rml::String& tag) {
    if (tag == "button") return "button";
    if (tag == "input" || tag == "textarea") return "textbox";
    if (tag == "select") return "combobox";
    if (tag == "progress") return "progressbar";
    if (tag == "p" || tag == "span" || tag == "h1" || tag == "h2" || tag == "label") return "label";
    return "group";
}

inline Rml::String fg_rmlui_label(Rml::Element* el) {
    if (!el->GetId().empty()) return el->GetId();
    Rml::String attr_name = el->GetAttribute<Rml::String>("name", "");
    if (!attr_name.empty()) return attr_name;
    for (int i = 0; i < el->GetNumChildren(); ++i) {
        if (auto* txt = rmlui_dynamic_cast<Rml::ElementText*>(el->GetChild(i))) {
            return txt->GetText();
        }
    }
    return el->GetTagName();
}

inline void fg_rmlui_walk(Rml::Element* el, uint64_t parent_id, int sibling_idx) {
    if (!el || g_fg_rml.count >= FG_MAX_UI) return;
    uint64_t id = fg_rmlui_stable_id(parent_id, el->GetTagName(), el->GetId(), sibling_idx);
    g_fg_rml.slots[g_fg_rml.count++] = FgRmlSlot{ id, el };

    Rml::Vector2f offset = el->GetAbsoluteOffset(Rml::BoxArea::Border);
    Rml::Vector2f size = el->GetBox().GetSize(Rml::BoxArea::Border);
    FgRect rect{ offset.x, offset.y, size.x, size.y };
    Rml::String label = fg_rmlui_label(el);
    bool visible = el->IsVisible();
    bool enabled = !el->HasAttribute("disabled");
    fg_register_ui(
        id,
        fg_rmlui_role(el->GetTagName()),
        label.c_str(),
        el->GetAttribute<Rml::String>("value", "").c_str(),
        rect,
        visible,
        enabled
    );
    for (int i = 0; i < el->GetNumChildren(); ++i) {
        fg_rmlui_walk(el->GetChild(i), id, i);
    }
}

inline void fg_rmlui_sync_context(Rml::Context* ctx) {
    g_fg_rml.count = 0;
    if (!ctx) return;
    for (int i = 0; i < ctx->GetNumDocuments(); ++i) {
        fg_rmlui_walk(ctx->GetDocument(i), 0, i);
    }
}

inline bool fg_rmlui_contains_element(Rml::Element* root, const Rml::Element* target) {
    if (!root || !target) return false;
    if (root == target) return true;
    for (int i = 0; i < root->GetNumChildren(); ++i) {
        if (fg_rmlui_contains_element(root->GetChild(i), target)) return true;
    }
    return false;
}

inline bool fg_rmlui_dispatch_action(
    Rml::Context* ctx, uint64_t ui_id, const char* op, const char* value
) {
    if (!ctx || !op) return false;
    Rml::Element* el = nullptr;
    for (size_t i = 0; i < g_fg_rml.count; ++i) {
        if (g_fg_rml.slots[i].id == ui_id) {
            el = g_fg_rml.slots[i].element;
            break;
        }
    }
    if (!el) return false;
    bool live_in_ctx = false;
    for (int i = 0; i < ctx->GetNumDocuments(); ++i) {
        if (fg_rmlui_contains_element(ctx->GetDocument(i), el)) {
            live_in_ctx = true;
            break;
        }
    }
    if (!live_in_ctx) return false;

    Rml::Dictionary params;
    if (std::strcmp(op, "click") == 0) {
        el->DispatchEvent(Rml::EventId::Click, params);
        return true;
    }
    if (std::strcmp(op, "focus") == 0) {
        el->Focus();
        return true;
    }
    if (std::strcmp(op, "set_value") == 0 && value) {
        if (auto* input = rmlui_dynamic_cast<Rml::ElementFormControlInput*>(el)) {
            input->SetValue(value);
            return true;
        }
        if (auto* ta = rmlui_dynamic_cast<Rml::ElementFormControlTextArea*>(el)) {
            ta->SetValue(value);
            return true;
        }
        if (auto* sel = rmlui_dynamic_cast<Rml::ElementFormControlSelect*>(el)) {
            sel->SetValue(value);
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
