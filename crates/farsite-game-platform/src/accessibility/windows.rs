//! Windows Accessibility UI provider via UI Automation (`CUIAutomation`).
#![allow(unsafe_code)]

use crate::keymap::{normalize_a11y_role, stable_ui_node_id};
use crate::win_hwnd::find_hwnd_for_pid;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect, UiActionOp, UiNode, UiState};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
    UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId,
    UIA_PaneControlTypeId, UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId,
    UIA_ScrollBarControlTypeId, UIA_SliderControlTypeId, UIA_TabControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_ToolBarControlTypeId,
    UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::core::BSTR;

const MAX_DEPTH: usize = 16;
const MAX_NODES: usize = 512;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, GameDiagnostic> {
        // SAFETY: Standard thread-local COM initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(uia_err(format!("CoInitializeEx failed: {hr:?}")))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn uia_err(message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code: DiagnosticCode::EngineError,
        message: message.into(),
        target: None,
    }
}

#[allow(non_upper_case_globals)]
fn control_type_to_role(ct: UIA_CONTROLTYPE_ID) -> String {
    let raw = match ct {
        UIA_ButtonControlTypeId => "button",
        UIA_EditControlTypeId => "textbox",
        UIA_TextControlTypeId => "label",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_RadioButtonControlTypeId => "radio",
        UIA_SliderControlTypeId => "slider",
        UIA_ComboBoxControlTypeId => "combobox",
        UIA_ListControlTypeId => "list",
        UIA_ListItemControlTypeId => "listitem",
        UIA_MenuControlTypeId | UIA_MenuBarControlTypeId => "menu",
        UIA_MenuItemControlTypeId => "menuitem",
        UIA_TabControlTypeId => "tablist",
        UIA_TabItemControlTypeId => "tab",
        UIA_WindowControlTypeId => "window",
        UIA_GroupControlTypeId | UIA_PaneControlTypeId => "group",
        UIA_ImageControlTypeId => "image",
        UIA_HyperlinkControlTypeId => "link",
        UIA_ProgressBarControlTypeId => "progressbar",
        UIA_ScrollBarControlTypeId => "scrollbar",
        UIA_ToolBarControlTypeId => "toolbar",
        _ => "unknown",
    };
    normalize_a11y_role(raw)
}

fn element_meta(elem: &IUIAutomationElement, parent_id: Option<u64>, idx: usize) -> (u64, String, Option<String>) {
    // SAFETY: `elem` is a valid COM interface pointer from UIA.
    let role = unsafe { elem.CurrentControlType() }
        .map(control_type_to_role)
        .unwrap_or_else(|_| "unknown".into());
    let name = unsafe { elem.CurrentName() }
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let id = stable_ui_node_id(parent_id.unwrap_or(0), &role, name.as_deref(), idx);
    (id, role, name)
}

fn walk_uia(
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
    parent_id: Option<u64>,
    sibling_idx: usize,
    depth: usize,
    out: &mut Vec<UiNode>,
) {
    if depth > MAX_DEPTH || out.len() >= MAX_NODES {
        return;
    }
    let (id, role, name) = element_meta(elem, parent_id, sibling_idx);
    // SAFETY: Standard UIA property getters on a live `IUIAutomationElement`.
    let rect = unsafe { elem.CurrentBoundingRectangle() }.ok().map(|r| Rect {
        x: r.left as f32,
        y: r.top as f32,
        width: (r.right - r.left).max(0) as f32,
        height: (r.bottom - r.top).max(0) as f32,
    });
    let offscreen = unsafe { elem.CurrentIsOffscreen() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let enabled = unsafe { elem.CurrentIsEnabled() }
        .map(|b| b.as_bool())
        .unwrap_or(true);
    let focused = unsafe { elem.CurrentHasKeyboardFocus() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let value = unsafe { elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
        .ok()
        .and_then(|vp| unsafe { vp.CurrentValue() }.ok())
        .map(|b| b.to_string());

    let mut states = Vec::new();
    if offscreen {
        states.push(UiState::Offscreen);
    } else {
        states.push(UiState::Visible);
    }
    if enabled {
        states.push(UiState::Enabled);
    }
    if focused {
        states.push(UiState::Focused);
    }

    let actions = match role.as_str() {
        "button" | "checkbox" | "radio" | "menuitem" | "tab" | "link" => {
            vec!["click".into(), "focus".into()]
        }
        "textbox" => vec!["focus".into(), "set_value".into()],
        _ => vec!["focus".into()],
    };

    out.push(UiNode {
        id,
        parent_id,
        role,
        name,
        value,
        rect,
        states,
        actions,
    });

    // SAFETY: `GetFirstChildElement` / `GetNextSiblingElement` traverse UIA control view.
    let mut child = unsafe { walker.GetFirstChildElement(elem) }.ok();
    let mut idx = 0usize;
    while let Some(c) = child {
        if out.len() >= MAX_NODES {
            break;
        }
        walk_uia(walker, &c, Some(id), idx, depth + 1, out);
        idx += 1;
        child = unsafe { walker.GetNextSiblingElement(&c) }.ok();
    }
}

#[allow(clippy::too_many_arguments)]
fn find_and_act(
    walker: &IUIAutomationTreeWalker,
    elem: &IUIAutomationElement,
    parent_id: Option<u64>,
    sibling_idx: usize,
    depth: usize,
    visited: &mut usize,
    target_id: u64,
    op: &UiActionOp,
) -> Option<Result<(), GameDiagnostic>> {
    if depth > MAX_DEPTH || *visited >= MAX_NODES {
        return None;
    }
    *visited += 1;
    let (id, _, _) = element_meta(elem, parent_id, sibling_idx);
    if id == target_id {
        return Some(perform_uia_op(elem, op));
    }
    let mut child = unsafe { walker.GetFirstChildElement(elem) }.ok();
    let mut idx = 0usize;
    while let Some(c) = child {
        if *visited >= MAX_NODES {
            break;
        }
        if let Some(res) = find_and_act(walker, &c, Some(id), idx, depth + 1, visited, target_id, op) {
            return Some(res);
        }
        idx += 1;
        child = unsafe { walker.GetNextSiblingElement(&c) }.ok();
    }
    None
}

fn perform_uia_op(elem: &IUIAutomationElement, op: &UiActionOp) -> Result<(), GameDiagnostic> {
    match op {
        UiActionOp::Click => {
            // SAFETY: UIA invoke pattern call on matched element.
            let inv = unsafe {
                elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            }
            .map_err(|e| uia_err(format!("element lacks UIA InvokePattern: {e}")))?;
            unsafe { inv.Invoke() }.map_err(|e| uia_err(format!("UIA Invoke failed: {e}")))
        }
        UiActionOp::Focus => {
            // SAFETY: UIA focus request on matched element.
            unsafe { elem.SetFocus() }.map_err(|e| uia_err(format!("UIA SetFocus failed: {e}")))
        }
        UiActionOp::SetValue { value } => {
            // SAFETY: UIA value pattern setter on matched element.
            let vp = unsafe {
                elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            }
            .map_err(|e| uia_err(format!("element lacks UIA ValuePattern: {e}")))?;
            let bstr = BSTR::from(value.as_str());
            unsafe { vp.SetValue(&bstr) }.map_err(|e| uia_err(format!("UIA SetValue failed: {e}")))
        }
    }
}

fn create_uia_root(pid: u32) -> Result<(ComGuard, IUIAutomationTreeWalker, IUIAutomationElement), GameDiagnostic> {
    let guard = ComGuard::init()?;
    let hwnd = find_hwnd_for_pid(pid).ok_or_else(|| GameDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("no top-level window found for pid {pid}"),
        target: None,
    })?;
    // SAFETY: Creates standard Windows `CUIAutomation` COM object.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| uia_err(format!("CoCreateInstance(CUIAutomation) failed: {e}")))?;
    let walker = unsafe { automation.ControlViewWalker() }
        .map_err(|e| uia_err(format!("ControlViewWalker failed: {e}")))?;
    let root = unsafe { automation.ElementFromHandle(hwnd) }
        .map_err(|e| uia_err(format!("ElementFromHandle failed: {e}")))?;
    Ok((guard, walker, root))
}

pub fn read_ui_tree(pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
    let (_guard, walker, root) = create_uia_root(pid)?;
    let mut nodes = Vec::new();
    walk_uia(&walker, &root, None, 0, 0, &mut nodes);
    Ok(nodes)
}

pub fn invoke_ui_action(pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic> {
    let (_guard, walker, root) = create_uia_root(pid)?;
    let mut visited = 0usize;
    find_and_act(&walker, &root, None, 0, 0, &mut visited, ui_id, op).unwrap_or_else(|| {
        Err(GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("UI node {ui_id} not found in UIA tree for pid {pid}"),
            target: None,
        })
    })
}
