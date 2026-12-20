//! Cross-OS virtual key translation, mouse button parsing, accessibility role normalization,
//! and deterministic UI node hashing.

/// Normalized mouse button identifier shared by OS input providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "lmb" | "primary" | "1" => Some(Self::Left),
            "right" | "rmb" | "secondary" | "2" => Some(Self::Right),
            "middle" | "mmb" | "3" => Some(Self::Middle),
            _ => None,
        }
    }
}

/// Stable 64-bit FNV-1a UI node ID derived from parent hash, role, name, and sibling index.
pub fn stable_ui_node_id(parent_id: u64, role: &str, name: Option<&str>, index: usize) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ parent_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in role.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    if let Some(n) = name {
        for b in n.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash ^= index as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    if hash == 0 { 1 } else { hash }
}

/// Normalize platform-specific accessibility roles (macOS AX*, Windows UIA, AT-SPI2)
/// into the canonical `farsite-game` UI role taxonomy.
pub fn normalize_a11y_role(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("AX")
        .or_else(|| trimmed.strip_prefix("UIA_"))
        .unwrap_or(trimmed)
        .trim_end_matches("ControlTypeId")
        .to_ascii_lowercase();
    match stripped.as_str() {
        "button" | "pushbutton" | "push-button" => "button".into(),
        "textfield" | "textarea" | "edit" | "text" | "entry" => "textbox".into(),
        "statictext" | "label" => "label".into(),
        "checkbox" | "check-box" | "togglebutton" => "checkbox".into(),
        "radiobutton" | "radio-button" => "radio".into(),
        "slider" | "valueindicator" => "slider".into(),
        "combobox" | "popupbutton" | "dropdown" => "combobox".into(),
        "list" | "outline" | "table" => "list".into(),
        "listitem" | "row" | "cell" => "listitem".into(),
        "menu" | "menubar" => "menu".into(),
        "menuitem" | "menu-item" => "menuitem".into(),
        "tab" | "tabitem" => "tab".into(),
        "tabgroup" | "tablist" => "tablist".into(),
        "window" | "frame" | "dialog" | "sheet" => "window".into(),
        "group" | "pane" | "panel" | "scrollarea" | "splitgroup" => "group".into(),
        "image" => "image".into(),
        "link" | "hyperlink" => "link".into(),
        "progressindicator" | "progressbar" => "progressbar".into(),
        "scrollbar" => "scrollbar".into(),
        "toolbar" => "toolbar".into(),
        "" => "unknown".into(),
        other => other.to_string(),
    }
}

/// Translate a canonical key name (`"W"`, `"Space"`, `"Enter"`, `"Left"`, `"F1"`, etc.)
/// into a macOS Carbon virtual key code (`CGKeyCode`).
pub fn key_to_macos_vk(key: &str) -> Option<u16> {
    if key == " " {
        return Some(0x31);
    }
    let k = key.trim().to_ascii_lowercase();
    let code = match k.as_str() {
        "a" => 0x00,
        "s" => 0x01,
        "d" => 0x02,
        "f" => 0x03,
        "h" => 0x04,
        "g" => 0x05,
        "z" => 0x06,
        "x" => 0x07,
        "c" => 0x08,
        "v" => 0x09,
        "b" => 0x0b,
        "q" => 0x0c,
        "w" => 0x0d,
        "e" => 0x0e,
        "r" => 0x0f,
        "y" => 0x10,
        "t" => 0x11,
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        "=" | "equal" => 0x18,
        "9" => 0x19,
        "7" => 0x1a,
        "-" | "minus" => 0x1b,
        "8" => 0x1c,
        "0" => 0x1d,
        "]" => 0x1e,
        "o" => 0x1f,
        "u" => 0x20,
        "[" => 0x21,
        "i" => 0x22,
        "p" => 0x23,
        "enter" | "return" => 0x24,
        "l" => 0x25,
        "j" => 0x26,
        "'" => 0x27,
        "k" => 0x28,
        ";" => 0x29,
        "\\" => 0x2a,
        "," => 0x2b,
        "/" => 0x2c,
        "n" => 0x2d,
        "m" => 0x2e,
        "." => 0x2f,
        "tab" => 0x30,
        "space" | " " => 0x31,
        "`" | "grave" => 0x32,
        "backspace" | "back" => 0x33,
        "esc" | "escape" => 0x35,
        "meta" | "cmd" | "command" | "super" | "win" => 0x37,
        "shift" | "lshift" => 0x38,
        "alt" | "option" | "lalt" => 0x3a,
        "ctrl" | "control" | "lctrl" => 0x3b,
        "rshift" => 0x3c,
        "ralt" => 0x3d,
        "rctrl" => 0x3e,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f3" => 0x63,
        "f8" => 0x64,
        "f9" => 0x65,
        "f11" => 0x67,
        "f10" => 0x6d,
        "f12" => 0x6f,
        "delete" | "del" => 0x75,
        "f4" => 0x76,
        "f2" => 0x78,
        "f1" => 0x7a,
        "left" | "arrowleft" => 0x7b,
        "right" | "arrowright" => 0x7c,
        "down" | "arrowdown" => 0x7d,
        "up" | "arrowup" => 0x7e,
        _ => return None,
    };
    Some(code)
}

/// Translate a canonical key name into a Win32 Virtual-Key code (`VK_*`).
pub fn key_to_windows_vk(key: &str) -> Option<u16> {
    if key == " " {
        return Some(0x20);
    }
    let k = key.trim().to_ascii_lowercase();
    if k.len() == 1 {
        let b = k.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(u16::from(b.to_ascii_uppercase()));
        }
        if b.is_ascii_digit() {
            return Some(u16::from(b));
        }
    }
    let code = match k.as_str() {
        "backspace" | "back" => 0x08,
        "tab" => 0x09,
        "enter" | "return" => 0x0d,
        "shift" | "lshift" => 0x10,
        "ctrl" | "control" | "lctrl" => 0x11,
        "alt" | "option" | "lalt" => 0x12,
        "esc" | "escape" => 0x1b,
        "space" | " " => 0x20,
        "left" | "arrowleft" => 0x25,
        "up" | "arrowup" => 0x26,
        "right" | "arrowright" => 0x27,
        "down" | "arrowdown" => 0x28,
        "delete" | "del" => 0x2e,
        "meta" | "cmd" | "command" | "super" | "win" => 0x5b,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7a,
        "f12" => 0x7b,
        "rshift" => 0xa1,
        "rctrl" => 0xa3,
        "ralt" => 0xa5,
        ";" => 0xba,
        "=" | "equal" => 0xbb,
        "," => 0xbc,
        "-" | "minus" => 0xbd,
        "." => 0xbe,
        "/" => 0xbf,
        "`" | "grave" => 0xc0,
        "[" => 0xdb,
        "\\" => 0xdc,
        "]" => 0xdd,
        "'" => 0xde,
        _ => return None,
    };
    Some(code)
}

/// Translate a canonical key name into a Linux `input-event-codes.h` `KEY_*` evdev code.
pub fn key_to_linux_evdev(key: &str) -> Option<u16> {
    if key == " " {
        return Some(57);
    }
    let k = key.trim().to_ascii_lowercase();
    let code = match k.as_str() {
        "esc" | "escape" => 1,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "-" | "minus" => 12,
        "=" | "equal" => 13,
        "backspace" | "back" => 14,
        "tab" => 15,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "[" => 26,
        "]" => 27,
        "enter" | "return" => 28,
        "ctrl" | "control" | "lctrl" => 29,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        ";" => 39,
        "'" => 40,
        "`" | "grave" => 41,
        "shift" | "lshift" => 42,
        "\\" => 43,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "," => 51,
        "." => 52,
        "/" => 53,
        "rshift" => 54,
        "alt" | "option" | "lalt" => 56,
        "space" | " " => 57,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "rctrl" => 97,
        "ralt" => 100,
        "up" | "arrowup" => 103,
        "left" | "arrowleft" => 105,
        "right" | "arrowright" => 106,
        "down" | "arrowdown" => 108,
        "delete" | "del" => 111,
        "meta" | "cmd" | "command" | "super" | "win" => 125,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymaps_cover_wasd_arrows_and_modifiers_across_all_three_oses() {
        for key in ["W", "A", "S", "D", "Space", "Enter", "Escape", "Left", "F5", "Shift", "Ctrl"] {
            assert!(key_to_macos_vk(key).is_some(), "macos missing {key}");
            assert!(key_to_windows_vk(key).is_some(), "windows missing {key}");
            assert!(key_to_linux_evdev(key).is_some(), "linux missing {key}");
        }
        assert_eq!(key_to_windows_vk("w"), Some(0x57));
        assert_eq!(key_to_macos_vk("w"), Some(0x0d));
        assert_eq!(key_to_linux_evdev("w"), Some(17));
        assert_eq!(key_to_windows_vk("nonexistent"), None);
    }

    #[test]
    fn a11y_role_normalization_and_stable_ids_are_consistent() {
        assert_eq!(normalize_a11y_role("AXButton"), "button");
        assert_eq!(normalize_a11y_role("UIA_EditControlTypeId"), "textbox");
        assert_eq!(normalize_a11y_role("push-button"), "button");
        assert_eq!(normalize_a11y_role("AXStaticText"), "label");
        assert_eq!(MouseButton::parse("rmb"), Some(MouseButton::Right));
        let id1 = stable_ui_node_id(0, "button", Some("Play"), 0);
        let id2 = stable_ui_node_id(0, "button", Some("Play"), 0);
        let id3 = stable_ui_node_id(0, "button", Some("Quit"), 1);
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }
}
