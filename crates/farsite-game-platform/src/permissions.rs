//! Per-OS permission probes, OS/version detection, and remediation guidance for
//! `farsite-game doctor` and interactive `farsite-game setup`.
#![allow(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Detected host OS metadata used to tailor per-OS / per-version setup steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsEnvironment {
    pub os: String,
    pub version: String,
    pub major_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_app: Option<String>,
}

/// Result of a single host OS permission / capability check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStatus {
    Granted,
    Denied,
    Optional,
    NotApplicable,
}

/// Structured host permission check with OS-version-specific remediation steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionCheck {
    pub id: String,
    pub label: String,
    pub status: PermissionStatus,
    pub required_for: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_command: Option<String>,
}

/// Detect host OS, version, display session type, and invoking terminal application.
pub fn detect_os_environment() -> OsEnvironment {
    let os = std::env::consts::OS.to_string();
    let (version, major_version) = detect_os_version();
    let session_type = detect_session_type();
    let terminal_app = detect_terminal_app();
    OsEnvironment {
        os,
        version,
        major_version,
        session_type,
        terminal_app,
    }
}

/// Run all host OS permission probes and produce OS-version-tailored setup instructions.
pub fn check_os_permissions() -> (OsEnvironment, Vec<PermissionCheck>) {
    let env = detect_os_environment();
    let checks = probe_for_current_os(&env);
    (env, checks)
}

/// Fast live re-probe of a single permission ID (used while polling in `farsite-game setup`).
pub fn recheck_permission(id: &str) -> PermissionStatus {
    let (_, checks) = check_os_permissions();
    checks
        .into_iter()
        .find(|c| c.id == id)
        .map(|c| c.status)
        .unwrap_or(PermissionStatus::NotApplicable)
}

/// Open an OS settings deep link (e.g. `x-apple.systempreferences:...` on macOS).
pub fn open_settings_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg(url)
            .status()
            .map_err(|e| format!("failed to launch System Settings via open: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("open returned exit status {status}"))
        }
    }
    #[cfg(target_os = "windows")]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .status()
            .map_err(|e| format!("failed to open Windows Settings URL: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("start returned exit status {status}"))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::process::Command::new("xdg-open")
            .arg(url)
            .status()
            .map_err(|e| format!("failed to launch settings via xdg-open: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("xdg-open returned exit status {status}"))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = url;
        Err("opening OS settings is unsupported on this platform".into())
    }
}

fn detect_terminal_app() -> Option<String> {
    let raw = std::env::var("TERM_PROGRAM")
        .ok()
        .or_else(|| std::env::var("LC_TERMINAL").ok())
        .or_else(|| {
            if std::env::var_os("WT_SESSION").is_some() {
                Some("Windows Terminal".into())
            } else {
                None
            }
        })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "apple_terminal" => "Terminal",
        "iterm.app" | "iterm2" => "iTerm2",
        "vscode" => "Visual Studio Code",
        "ghostty" => "Ghostty",
        "warpterminal" | "warp" => "Warp",
        "wezterm" => "WezTerm",
        "alacritty" => "Alacritty",
        "kitty" => "kitty",
        "cursor" => "Cursor",
        "zed" => "Zed",
        _ => trimmed,
    };
    Some(normalized.to_string())
}

fn detect_session_type() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some("aqua".into())
    }
    #[cfg(target_os = "windows")]
    {
        Some("win32".into())
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(st) = std::env::var("XDG_SESSION_TYPE")
            && !st.trim().is_empty()
        {
            return Some(st.trim().to_ascii_lowercase());
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Some("wayland".into())
        } else if std::env::var_os("DISPLAY").is_some() {
            Some("x11".into())
        } else {
            Some("headless".into())
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

fn detect_os_version() -> (String, Option<u32>) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            && out.status.success()
        {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let major = ver.split('.').next().and_then(|s| s.parse::<u32>().ok());
            if !ver.is_empty() {
                return (ver, major);
            }
        }
        ("unknown".into(), None)
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
            let mut pretty = None;
            let mut version_id = None;
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
                    pretty = Some(v.trim_matches('"').to_string());
                } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
                    version_id = Some(v.trim_matches('"').to_string());
                }
            }
            let major = version_id
                .as_deref()
                .and_then(|v| v.split('.').next())
                .and_then(|s| s.parse::<u32>().ok());
            if let Some(p) = pretty {
                return (p, major);
            }
        }
        ("Linux".into(), None)
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = std::process::Command::new("cmd")
            .args(["/C", "ver"])
            .output()
            && out.status.success()
        {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let major = raw
                .split("Version ")
                .nth(1)
                .and_then(|s| s.split('.').next())
                .and_then(|n| n.parse::<u32>().ok());
            if !raw.is_empty() {
                return (raw, major);
            }
        }
        ("Windows".into(), Some(10))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        ("unknown".into(), None)
    }
}

#[cfg(target_os = "macos")]
mod macos_probe {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    pub fn accessibility_trusted() -> bool {
        // SAFETY: side-effect-free macOS TCC query taking no pointers.
        unsafe { AXIsProcessTrusted() }
    }

    pub fn screen_recording_granted() -> bool {
        // SAFETY: side-effect-free macOS TCC preflight taking no pointers.
        unsafe { CGPreflightScreenCaptureAccess() }
    }
}

#[cfg(target_os = "macos")]
fn probe_for_current_os(env: &OsEnvironment) -> Vec<PermissionCheck> {
    let app = env
        .terminal_app
        .as_deref()
        .unwrap_or("your terminal app");
    let modern_settings = env.major_version.is_none_or(|m| m >= 13);

    let ax_ok = macos_probe::accessibility_trusted();
    let ax_url = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
    let ax_steps = if modern_settings {
        vec![
            format!("Open System Settings -> Privacy & Security -> Accessibility (macOS {}).", env.version),
            format!("Toggle ON \"{app}\" (click '+' to add it if it is not listed)."),
            "If you just added it, restart the terminal or re-run `farsite-game doctor` to verify.".into(),
        ]
    } else {
        vec![
            format!("Open System Preferences -> Security & Privacy -> Privacy -> Accessibility (macOS {}).", env.version),
            "Click the lock icon in the bottom-left to make changes.".into(),
            format!("Check the box next to \"{app}\"."),
        ]
    };

    let sr_ok = macos_probe::screen_recording_granted();
    let sr_url = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
    let sr_steps = if modern_settings {
        vec![
            format!("Open System Settings -> Privacy & Security -> Screen & System Audio Recording (macOS {}).", env.version),
            format!("Toggle ON \"{app}\" (or click '+' to add it)."),
            "Note: macOS 14.2+ CoreAudio per-process audio taps also use System Audio Recording and silently return zeros when denied.".into(),
            "macOS may prompt to quit & reopen the terminal before screen/audio capture takes effect.".into(),
        ]
    } else {
        vec![
            format!("Open System Preferences -> Security & Privacy -> Privacy -> Screen Recording (macOS {}).", env.version),
            "Click the lock icon, then check the box next to your terminal app.".into(),
            format!("Quit and reopen \"{app}\" so the permission activates."),
        ]
    };

    let pad_socket = std::env::var("FARSITE_MACOS_GAMEPAD_SOCKET")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s.trim()).exists());
    let pad_check = PermissionCheck {
        id: "virtual_gamepad".into(),
        label: "Virtual Gamepad (macOS IOHIDUserDevice / broker)".into(),
        status: if pad_socket.is_some() {
            PermissionStatus::Granted
        } else {
            PermissionStatus::Optional
        },
        required_for: "OS-level gamepad emulation outside Unreal/Unity/SDK native paths".into(),
        detail: if let Some(ref s) = pad_socket {
            format!("broker socket active at {s}")
        } else {
            "not required for Unreal (Input.+key), Unity (InputSystem), or SDK games; set FARSITE_MACOS_GAMEPAD_SOCKET or sign with com.apple.developer.hid.virtual.device for OS-level HID".into()
        },
        settings_url: None,
        steps: vec![
            "For Unreal, Unity, and custom SDK games, gamepad input already works natively without macOS HID entitlements.".into(),
            "For raw OS HID gamepad emulation, point FARSITE_MACOS_GAMEPAD_SOCKET to a signed IOHIDUserDevice broker.".into(),
        ],
        fix_command: None,
    };

    vec![
        PermissionCheck {
            id: "accessibility".into(),
            label: "macOS Accessibility (TCC)".into(),
            status: if ax_ok {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Denied
            },
            required_for: "OS keyboard/mouse input fallback & OS Accessibility UI fallback".into(),
            detail: if ax_ok {
                format!("AXIsProcessTrusted() == true for {app}")
            } else {
                format!("AXIsProcessTrusted() == false for {app} (engine-native Godot/Unity/Unreal/SDK inspection still works)")
            },
            settings_url: Some(ax_url.into()),
            steps: ax_steps,
            fix_command: Some(format!("open \"{ax_url}\"")),
        },
        PermissionCheck {
            id: "screen_recording".into(),
            label: "macOS Screen & System Audio Recording (TCC)".into(),
            status: if sr_ok {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Denied
            },
            required_for: "OS compositor shot/filmstrip fallback & macOS 14.2+ per-process audio loopback (returns silent zeros if denied)".into(),
            detail: if sr_ok {
                format!("CGPreflightScreenCaptureAccess() == true for {app}")
            } else {
                format!("CGPreflightScreenCaptureAccess() == false for {app} (audio loopback fallback will read silence until granted)")
            },
            settings_url: Some(sr_url.into()),
            steps: sr_steps,
            fix_command: Some(format!("open \"{sr_url}\"")),
        },
        pad_check,
    ]
}

#[cfg(target_os = "linux")]
fn probe_for_current_os(env: &OsEnvironment) -> Vec<PermissionCheck> {
    let session = env.session_type.as_deref().unwrap_or("unknown");
    let has_dbus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some();
    let at_spi_ok = has_dbus
        && (std::env::var("GTK_MODULES")
            .ok()
            .is_some_and(|v| v.contains("atk-bridge"))
            || std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "toolkit-accessibility"])
                .output()
                .ok()
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true"));

    let uinput_writable = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok();

    let compositor_ok = match session {
        "x11" => std::env::var_os("DISPLAY").is_some(),
        "wayland" => std::env::var_os("WAYLAND_DISPLAY").is_some(),
        _ => false,
    };

    let has_bin = |name: &str| {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
    };
    let audio_loopback_ok = has_bin("pw-record") || (has_bin("pactl") && has_bin("parec"));

    vec![
        PermissionCheck {
            id: "at_spi".into(),
            label: "Linux AT-SPI2 Accessibility Bus".into(),
            status: if at_spi_ok {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Optional
            },
            required_for: "OS Accessibility UI fallback (engine-native Godot/Unity/Unreal/SDK UI works without it)".into(),
            detail: if at_spi_ok {
                format!("AT-SPI2 enabled on {session} ({})", env.version)
            } else {
                format!("AT-SPI2 not confirmed active on {session} ({})", env.version)
            },
            settings_url: None,
            steps: vec![
                "Enable toolkit accessibility for GNOME/GTK sessions:".into(),
                "  gsettings set org.gnome.desktop.interface toolkit-accessibility true".into(),
                "Or export GTK_MODULES=gail:atk-bridge and QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1 before launching the game.".into(),
            ],
            fix_command: Some("gsettings set org.gnome.desktop.interface toolkit-accessibility true".into()),
        },
        PermissionCheck {
            id: "uinput".into(),
            label: "Linux /dev/uinput (Virtual Keyboard/Mouse/Gamepad)".into(),
            status: if uinput_writable {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Denied
            },
            required_for: "OS keyboard/mouse and native Linux virtual gamepad injection".into(),
            detail: if uinput_writable {
                "/dev/uinput is writable by current user".into()
            } else if Path::new("/dev/uinput").exists() {
                "/dev/uinput exists but is not writable by current user".into()
            } else {
                "/dev/uinput device node not found (load uinput kernel module)".into()
            },
            settings_url: None,
            steps: vec![
                "Add your user to the `input` group and grant /dev/uinput group write access:".into(),
                "  sudo usermod -aG input \"$USER\"".into(),
                "  echo 'KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\"' | sudo tee /etc/udev/rules.d/99-farsite-uinput.rules".into(),
                "  sudo udevadm control --reload-rules && sudo udevadm trigger".into(),
                "Log out and back in so the `input` group takes effect.".into(),
            ],
            fix_command: Some("sudo usermod -aG input \"$USER\" && echo 'KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\"' | sudo tee /etc/udev/rules.d/99-farsite-uinput.rules && sudo udevadm control --reload-rules && sudo udevadm trigger".into()),
        },
        PermissionCheck {
            id: "screen_recording".into(),
            label: "Linux Display Capture (X11 / Wayland Portal)".into(),
            status: if compositor_ok {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Optional
            },
            required_for: "OS compositor shot/filmstrip fallback".into(),
            detail: if compositor_ok {
                format!("display session '{session}' active")
            } else {
                "no active DISPLAY or WAYLAND_DISPLAY found (use engine-native capture in headless CI)".into()
            },
            settings_url: None,
            steps: vec![
                "On X11, ensure DISPLAY is set; on Wayland, approve the xdg-desktop-portal ScreenCast prompt when requested.".into(),
            ],
            fix_command: None,
        },
        PermissionCheck {
            id: "audio_loopback".into(),
            label: "Linux Per-Process Audio Loopback (PipeWire / PulseAudio)".into(),
            status: if audio_loopback_ok {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Optional
            },
            required_for: "OS per-process audio metering & WAV capture fallback".into(),
            detail: if audio_loopback_ok {
                "pw-record or pactl+parec found on PATH".into()
            } else {
                "neither pw-record nor pactl+parec detected (install pipewire-audio-client-libraries or pulseaudio-utils)".into()
            },
            settings_url: None,
            steps: vec![
                "Install PipeWire (`pw-record`) or PulseAudio (`pactl` + `parec`) CLI tools for per-process audio capture.".into(),
            ],
            fix_command: None,
        },
    ]
}

#[cfg(target_os = "windows")]
fn probe_for_current_os(env: &OsEnvironment) -> Vec<PermissionCheck> {
    let elevated = is_windows_elevated();
    let has_vigem = Path::new(r"C:\Windows\System32\ViGEmClient.dll").is_file()
        || std::env::var_os("PATH").is_some_and(|p| {
            std::env::split_paths(&p).any(|d| d.join("ViGEmClient.dll").is_file())
        });

    vec![
        PermissionCheck {
            id: "accessibility".into(),
            label: "Windows UI Automation (UIA)".into(),
            status: PermissionStatus::Granted,
            required_for: "OS Accessibility UI fallback".into(),
            detail: format!("built-in on {}; requires matching elevation (UIPI) if the game runs as Administrator", env.version),
            settings_url: None,
            steps: vec![
                "No Windows Settings toggle is required for UI Automation.".into(),
                "If a game runs as Administrator, launch your terminal as Administrator too so UIPI allows SendInput/UIA.".into(),
            ],
            fix_command: None,
        },
        PermissionCheck {
            id: "screen_recording".into(),
            label: "Windows Graphics Capture / PrintWindow".into(),
            status: PermissionStatus::Granted,
            required_for: "OS compositor shot/filmstrip fallback".into(),
            detail: format!("built-in on {}", env.version),
            settings_url: None,
            steps: vec!["No Windows Settings toggle is required for window capture.".into()],
            fix_command: None,
        },
        PermissionCheck {
            id: "virtual_gamepad".into(),
            label: "Windows Virtual Gamepad (WinRT InputInjector / ViGEmBus)".into(),
            status: if elevated || has_vigem {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Optional
            },
            required_for: "OS-level virtual gamepad outside Unreal/Unity/SDK native paths".into(),
            detail: if elevated {
                "running elevated (built-in WinRT InputInjector available)".into()
            } else if has_vigem {
                "ViGEmClient.dll found on host".into()
            } else {
                "not elevated and ViGEmClient.dll not detected (Unreal/Unity/SDK gamepad paths work without either)".into()
            },
            settings_url: None,
            steps: vec![
                "Option A (zero installs): Run your terminal as Administrator to use Windows' built-in WinRT InputInjector.".into(),
                "Option B (unelevated): Install ViGEmBus or use engine-native gamepad input (Unreal, Unity, SDK).".into(),
            ],
            fix_command: Some("winget install Nefarius.ViGEmBus".into()),
        },
    ]
}

#[cfg(target_os = "windows")]
fn is_windows_elevated() -> bool {
    // Check if current process can query elevation via `net session` (zero extra Win32 Security feature needed).
    std::process::Command::new("cmd")
        .args(["/C", "net session >nul 2>&1"])
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn probe_for_current_os(_env: &OsEnvironment) -> Vec<PermissionCheck> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_permission_probe_returns_structured_environment_and_checks() {
        let (env, checks) = check_os_permissions();
        assert!(!env.os.is_empty());
        assert!(!env.version.is_empty());
        assert!(!checks.is_empty());
        for check in &checks {
            assert!(!check.id.is_empty());
            assert!(!check.steps.is_empty());
        }
    }
}
