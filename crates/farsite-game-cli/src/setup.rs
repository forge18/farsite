//! `farsite-game doctor` (diagnostic check) and `farsite-game setup` (guided per-OS
//! interactive walkthrough for OS permissions and engine dev configurations).

use crate::project_detection::detect_project;
use farsite_game_platform::{
    OsEnvironment, PermissionCheck, PermissionStatus, check_os_permissions, open_settings_url,
    recheck_permission,
};
use serde::Serialize;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct EngineInstallCheck {
    pub engine: &'static str,
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    pub hint: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectConfigCheck {
    pub engine: String,
    pub path: String,
    pub ready: bool,
    pub issues: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub os: OsEnvironment,
    pub permissions: Vec<PermissionCheck>,
    pub engines: Vec<EngineInstallCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectConfigCheck>,
    pub all_permissions_granted: bool,
}

/// Run `farsite-game doctor`: inspect OS permissions, installed engines, and optional project config.
pub fn run_doctor(project: Option<&Path>, json_out: bool) -> (String, i32) {
    let report = collect_doctor_report(project);
    if json_out {
        let out = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
        return (out, 0);
    }
    (format_doctor_report(&report), 0)
}

/// Run `farsite-game setup`: guided interactive per-OS walkthrough for permissions & engine config.
pub fn run_setup(
    project: Option<&Path>,
    auto_open: bool,
    non_interactive: bool,
    json_out: bool,
) -> (String, i32) {
    if json_out {
        return run_doctor(project, true);
    }
    let interactive = !non_interactive && io::stdin().is_terminal();
    let (env, mut checks) = check_os_permissions();

    if !interactive {
        let report = DoctorReport {
            all_permissions_granted: checks.iter().all(|c| c.status != PermissionStatus::Denied),
            os: env,
            permissions: checks,
            engines: detect_installed_engines(),
            project: project.map(inspect_project_config),
        };
        return (format_doctor_report(&report), 0);
    }

    let mut stdout = io::stdout();
    let stdin = io::stdin();
    let app = env.terminal_app.as_deref().unwrap_or("your terminal app");
    let _ = writeln!(
        stdout,
        "farsite-game setup — {} {} (session: {}, terminal: {})\n",
        env.os,
        env.version,
        env.session_type.as_deref().unwrap_or("unknown"),
        app
    );
    let _ = writeln!(
        stdout,
        "Note: Engine-native inspection (Godot, Unity SDB, Unreal RemoteControl, SDKs) works\nwithout OS permissions. Permissions below unlock OS-level input & screen capture fallbacks.\n"
    );

    for check in &mut checks {
        if check.status == PermissionStatus::Granted {
            let _ = writeln!(stdout, "[OK]       {} — {}", check.label, check.detail);
            continue;
        }
        if check.status == PermissionStatus::Optional {
            let _ = writeln!(stdout, "[OPTIONAL] {} — {}", check.label, check.detail);
            continue;
        }

        let _ = writeln!(stdout, "\n[ACTION]   {}", check.label);
        let _ = writeln!(stdout, "           Needed for: {}", check.required_for);
        for (i, step) in check.steps.iter().enumerate() {
            let _ = writeln!(stdout, "           {}. {step}", i + 1);
        }
        if let Some(ref cmd) = check.fix_command {
            let _ = writeln!(stdout, "           Command: {cmd}");
        }

        if auto_open && let Some(ref url) = check.settings_url {
            match open_settings_url(url) {
                Ok(()) => {
                    let _ = writeln!(stdout, "           Opened OS settings pane.");
                }
                Err(e) => {
                    let _ = writeln!(
                        stdout,
                        "           Could not open settings automatically: {e}"
                    );
                }
            }
        }

        loop {
            if check.settings_url.is_some() {
                let _ = write!(
                    stdout,
                    "           Choose [o] open settings, [r] re-check, [s] skip (default: r): "
                );
            } else {
                let _ = write!(
                    stdout,
                    "           Choose [r] re-check, [s] skip (default: s): "
                );
            }
            let _ = stdout.flush();

            let mut line = String::new();
            if stdin.read_line(&mut line).is_err() {
                break;
            }
            let choice = line.trim().to_ascii_lowercase();
            match choice.as_str() {
                "o" | "open" => {
                    if let Some(ref url) = check.settings_url {
                        match open_settings_url(url) {
                            Ok(()) => {
                                let _ = writeln!(
                                    stdout,
                                    "           Opened settings pane. Toggle it on, then press Enter to re-check."
                                );
                            }
                            Err(e) => {
                                let _ = writeln!(stdout, "           Failed to open settings: {e}");
                            }
                        }
                    }
                }
                "s" | "skip" => {
                    let _ = writeln!(stdout, "           Skipped for now.");
                    break;
                }
                "" if check.settings_url.is_none() => {
                    let _ = writeln!(stdout, "           Skipped for now.");
                    break;
                }
                _ => {
                    let next = recheck_permission(&check.id);
                    check.status = next;
                    if next == PermissionStatus::Granted {
                        let _ = writeln!(stdout, "           [OK] {} is now granted!", check.label);
                        break;
                    }
                    let _ = writeln!(
                        stdout,
                        "           Still not detected (some OS changes require restarting \"{app}\"). Press 's' to skip or 'r' to re-check."
                    );
                }
            }
        }
    }

    let report = DoctorReport {
        all_permissions_granted: checks.iter().all(|c| c.status != PermissionStatus::Denied),
        os: env,
        permissions: checks,
        engines: detect_installed_engines(),
        project: project.map(inspect_project_config),
    };
    let _ = writeln!(stdout, "\n--- Summary ---");
    (format_doctor_report(&report), 0)
}

pub fn collect_doctor_report(project: Option<&Path>) -> DoctorReport {
    let (os, permissions) = check_os_permissions();
    let all_permissions_granted = permissions
        .iter()
        .all(|c| c.status != PermissionStatus::Denied);
    DoctorReport {
        os,
        permissions,
        engines: detect_installed_engines(),
        project: project.map(inspect_project_config),
        all_permissions_granted,
    }
}

fn format_doctor_report(report: &DoctorReport) -> String {
    let mut out = String::new();
    let app = report.os.terminal_app.as_deref().unwrap_or("unknown");
    out.push_str(&format!(
        "Host: {} {} (session={}, terminal={})\n\nOS Permissions:\n",
        report.os.os,
        report.os.version,
        report.os.session_type.as_deref().unwrap_or("unknown"),
        app
    ));
    for c in &report.permissions {
        let tag = match c.status {
            PermissionStatus::Granted => "[OK]      ",
            PermissionStatus::Denied => "[ACTION]  ",
            PermissionStatus::Optional => "[OPTIONAL]",
            PermissionStatus::NotApplicable => "[N/A]     ",
        };
        out.push_str(&format!("  {tag} {} — {}\n", c.label, c.detail));
        if c.status == PermissionStatus::Denied {
            for (idx, step) in c.steps.iter().enumerate() {
                out.push_str(&format!("             {}. {step}\n", idx + 1));
            }
            if let Some(ref cmd) = c.fix_command {
                out.push_str(&format!("             Run: {cmd}\n"));
            }
        }
    }

    out.push_str("\nDetected Game Engines:\n");
    for e in &report.engines {
        if let Some(ref p) = e.binary_path {
            out.push_str(&format!("  [OK]       {:<7} {}\n", e.engine, p));
        } else {
            out.push_str(&format!("  [MISSING]  {:<7} ({})\n", e.engine, e.hint));
        }
    }

    if let Some(ref proj) = report.project {
        out.push_str(&format!(
            "\nProject Check ({} — {}):\n",
            proj.engine, proj.path
        ));
        if proj.ready {
            out.push_str("  [OK]       Dev protocol config looks ready.\n");
        } else {
            for issue in &proj.issues {
                out.push_str(&format!("  [ACTION]   {issue}\n"));
            }
            if let Some(ref snippet) = proj.fix_snippet {
                out.push_str("\n  Recommended config:\n");
                for line in snippet.lines() {
                    out.push_str(&format!("    {line}\n"));
                }
            }
        }
    }

    if !report.all_permissions_granted {
        out.push_str("\nTip: Run `farsite-game setup` for a guided walkthrough, or `farsite-game setup --open` to jump straight to OS Settings.\n");
    }
    out
}

fn detect_installed_engines() -> Vec<EngineInstallCheck> {
    let godot = find_godot_binary();
    let unity = find_unity_binary();
    let unreal = find_unreal_binary();
    vec![
        EngineInstallCheck {
            engine: "godot",
            found: godot.is_some(),
            binary_path: godot.map(|p| p.display().to_string()),
            hint: "install Godot 4.0+ or set GODOT_BIN",
        },
        EngineInstallCheck {
            engine: "unity",
            found: unity.is_some(),
            binary_path: unity.map(|p| p.display().to_string()),
            hint: "install Unity 2022.3 LTS / Unity 6 or set UNITY_BIN",
        },
        EngineInstallCheck {
            engine: "unreal",
            found: unreal.is_some(),
            binary_path: unreal.map(|p| p.display().to_string()),
            hint: "install Unreal Engine 5.0+ or set UE_EDITOR_BIN",
        },
    ]
}

fn find_godot_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("GODOT_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["godot", "godot4", "godot.exe", "godot4.exe"] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for app in [
            "/Applications/Godot.app/Contents/MacOS/Godot",
            "/Applications/Godot_mono.app/Contents/MacOS/Godot",
        ] {
            let p = PathBuf::from(app);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn find_unity_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("UNITY_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Applications/Unity/Hub/Editor") {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("Unity.app/Contents/MacOS/Unity"))
                .filter(|p| p.is_file())
                .collect();
            vers.sort();
            if let Some(latest) = vers.pop() {
                return Some(latest);
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Unity\Hub\Editor") {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join(r"Editor\Unity.exe"))
                .filter(|p| p.is_file())
                .collect();
            vers.sort();
            if let Some(latest) = vers.pop() {
                return Some(latest);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME")
            && let Ok(entries) = std::fs::read_dir(PathBuf::from(home).join("Unity/Hub/Editor"))
        {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("Editor/Unity"))
                .filter(|p| p.is_file())
                .collect();
            vers.sort();
            if let Some(latest) = vers.pop() {
                return Some(latest);
            }
        }
    }
    None
}

fn find_unreal_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("UE_EDITOR_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Users/Shared/Epic Games") {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| {
                    e.path()
                        .join("Engine/Binaries/Mac/UnrealEditor.app/Contents/MacOS/UnrealEditor")
                })
                .filter(|p| p.is_file())
                .collect();
            vers.sort();
            if let Some(latest) = vers.pop() {
                return Some(latest);
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Epic Games") {
            let mut vers: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join(r"Engine\Binaries\Win64\UnrealEditor.exe"))
                .filter(|p| p.is_file())
                .collect();
            vers.sort();
            if let Some(latest) = vers.pop() {
                return Some(latest);
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("UnrealEditor");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Identify a game project and inspect its dev-protocol configuration where supported.
pub fn inspect_project_config(path: &Path) -> ProjectConfigCheck {
    let resolved = path.to_path_buf();

    // Unreal Engine (.uproject file or directory containing one)
    let uproject = if resolved.extension().and_then(|e| e.to_str()) == Some("uproject") {
        Some(resolved.clone())
    } else if resolved.is_dir() {
        std::fs::read_dir(&resolved).ok().and_then(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .find(|p| p.extension().and_then(|ext| ext.to_str()) == Some("uproject"))
        })
    } else {
        None
    };

    if let Some(uproj) = uproject {
        let proj_dir = uproj.parent().unwrap_or(Path::new("."));
        let mut issues = Vec::new();
        let uproj_text = std::fs::read_to_string(&uproj).unwrap_or_default();
        if !uproj_text.contains("\"RemoteControl\"") {
            issues.push(
                "Enable the built-in \"RemoteControl\" plugin in your .uproject file.".into(),
            );
        }
        let rc_ini = proj_dir.join("Config/DefaultRemoteControl.ini");
        let ini_text = std::fs::read_to_string(&rc_ini).unwrap_or_default();
        if !ini_text.contains("bAllowAnyRemoteFunctionCall=True") {
            issues.push(format!(
                "UE 5.6+ requires bAllowAnyRemoteFunctionCall=True in {}",
                rc_ini.display()
            ));
        }
        if !ini_text.contains("bAllowConsoleCommandRemoteExecution=True") {
            issues.push(format!(
                "Add bRestrictServerAccess=True and bAllowConsoleCommandRemoteExecution=True in {} for HighResShot/slomo/viewmode.",
                rc_ini.display()
            ));
        }
        let fix_snippet = if issues.is_empty() {
            None
        } else {
            Some(
                "Config/DefaultRemoteControl.ini:\n\
[/Script/RemoteControlCommon.RemoteControlSettings]\n\
bAutoStartWebServer=True\n\
RemoteControlHttpServerPort=30010\n\
bAllowAnyRemoteFunctionCall=True\n\
bRestrictServerAccess=True\n\
bAllowConsoleCommandRemoteExecution=True\n\
AllowlistedClients=(LowerBound=(ClassA=127,ClassB=0,ClassC=0,ClassD=1),UpperBound=(ClassA=127,ClassB=0,ClassC=0,ClassD=1))"
                    .into(),
            )
        };
        return ProjectConfigCheck {
            engine: "unreal".into(),
            path: uproj.display().to_string(),
            ready: issues.is_empty(),
            issues,
            fix_snippet,
        };
    }

    // Godot 4 (project.godot)
    let godot_proj = if resolved.file_name().and_then(|n| n.to_str()) == Some("project.godot") {
        Some(resolved.clone())
    } else if resolved.join("project.godot").is_file() {
        Some(resolved.join("project.godot"))
    } else {
        None
    };
    if let Some(gp) = godot_proj {
        let text = std::fs::read_to_string(&gp).unwrap_or_default();
        let proj_dir = gp.parent().unwrap_or(Path::new("."));
        let mut issues = Vec::new();
        if !text.contains("config_version=5") {
            issues.push(
                "project.godot does not declare config_version=5 (Godot 4.0+ required).".into(),
            );
        }
        if !proj_dir.join(".godot").is_dir() {
            issues.push("Godot .godot/ import cache not found; run `godot --headless --path <project> --import` once before launching.".into());
        }
        let has_csproj = std::fs::read_dir(proj_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("csproj"));
        let is_csharp = text.contains("\"C#\"") || text.contains("[dotnet]") || has_csproj;
        if is_csharp {
            let mono_bin = proj_dir.join(".godot/mono/temp/bin");
            let has_dll = std::fs::read_dir(&mono_bin)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("dll") {
                        return true;
                    }
                    p.is_dir()
                        && std::fs::read_dir(p)
                            .ok()
                            .into_iter()
                            .flatten()
                            .flatten()
                            .any(|f| f.path().extension().and_then(|s| s.to_str()) == Some("dll"))
                });
            if !has_dll {
                issues.push("Godot C# project detected, but no built assembly found under .godot/mono/temp/bin; run `dotnet build` first.".into());
            }
        }
        return ProjectConfigCheck {
            engine: if is_csharp { "godot (C#)" } else { "godot" }.into(),
            path: gp.display().to_string(),
            ready: issues.is_empty(),
            issues,
            fix_snippet: None,
        };
    }

    // Unity (ProjectSettings/ProjectVersion.txt)
    let unity_ver_file = resolved.join("ProjectSettings/ProjectVersion.txt");
    if unity_ver_file.is_file() {
        let ver_text = std::fs::read_to_string(&unity_ver_file).unwrap_or_default();
        let ver_line = ver_text
            .lines()
            .find(|l| l.starts_with("m_EditorVersion:"))
            .unwrap_or("unknown");
        let mut issues = Vec::new();
        let build_settings = resolved.join("ProjectSettings/EditorBuildSettings.asset");
        if build_settings.is_file() {
            let bs_text = std::fs::read_to_string(&build_settings).unwrap_or_default();
            if !bs_text.contains("enabled: 1") {
                issues.push("No enabled scene found in ProjectSettings/EditorBuildSettings.asset; add a scene before building a standalone dev player.".into());
            }
        }
        return ProjectConfigCheck {
            engine: format!("unity ({})", ver_line.trim()),
            path: resolved.display().to_string(),
            ready: issues.is_empty(),
            issues,
            fix_snippet: Some(
                "Build with Development Build + Script Debugging enabled (zero extra code/SDK required)."
                    .into(),
            ),
        };
    }

    if let [detection] = detect_project(path).as_slice() {
        return ProjectConfigCheck {
            engine: detection.engine.clone(),
            path: detection.evidence.display().to_string(),
            ready: false,
            issues: vec![
                "Project detected; running dev-protocol availability was not checked.".into(),
            ],
            fix_snippet: None,
        };
    }

    // Custom-engine SDK integration detection (Cargo.toml, package.json, go.mod, or vendored SDK files)
    if let Some(sdk_check) = inspect_sdk_project_config(&resolved) {
        return sdk_check;
    }

    ProjectConfigCheck {
        engine: "unknown".into(),
        path: resolved.display().to_string(),
        ready: false,
        issues: vec![
            "Could not detect a Defold (game.project), Godot (project.godot), Unity (ProjectSettings/ProjectVersion.txt), Unreal (.uproject), or farsite-game SDK project at this path.".into(),
        ],
        fix_snippet: None,
    }
}

fn inspect_sdk_project_config(resolved: &Path) -> Option<ProjectConfigCheck> {
    let dir = if resolved.is_dir() {
        resolved
    } else {
        resolved.parent()?
    };
    let mut detected: Vec<&'static str> = Vec::new();
    let cargo = dir.join("Cargo.toml");
    if cargo.is_file()
        && std::fs::read_to_string(&cargo)
            .unwrap_or_default()
            .contains("farsite-game-sdk")
    {
        detected.push("rust");
    }
    let pkg_json = dir.join("package.json");
    if pkg_json.is_file()
        && std::fs::read_to_string(&pkg_json)
            .unwrap_or_default()
            .contains("farsite-game")
    {
        detected.push("typescript");
    }
    let go_mod = dir.join("go.mod");
    if go_mod.is_file()
        && std::fs::read_to_string(&go_mod)
            .unwrap_or_default()
            .contains("farsite")
    {
        detected.push("go");
    }
    let markers: &[(&str, &str)] = &[
        ("farsite_game_sdk.h", "c"),
        ("farsite_game_sdk.hpp", "cpp"),
        ("FarsiteGameSdk.cs", "csharp"),
        ("FarsiteGameSdk.java", "java"),
        ("FarsiteGameSdk.hx", "haxe"),
        ("farsite_game_sdk.py", "python"),
        ("farsite_game_sdk.rb", "ruby"),
        ("farsite_game_sdk.ts", "typescript"),
        ("farsite_game_sdk.lua", "lua"),
        ("farsite_game_luajit.lua", "luajit"),
        ("farsite_game_sdk.gd", "gdscript"),
        ("farsite_game_sdk.go", "go"),
        ("farsite_game_sdk.odin", "odin"),
        ("farsite_game_sdk.zig", "zig"),
    ];
    for sub in ["", "src", "include", "scripts", "third_party", "vendor"] {
        let base = if sub.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(sub)
        };
        for &(file, lang) in markers {
            if base.join(file).is_file() && !detected.contains(&lang) {
                detected.push(lang);
            }
        }
    }
    if detected.is_empty() {
        return None;
    }
    Some(ProjectConfigCheck {
        engine: format!("sdk ({})", detected.join(", ")),
        path: resolved.display().to_string(),
        ready: true,
        issues: Vec::new(),
        fix_snippet: Some(
            "Launch your dev build with FARSITE_GAME_DEV enabled and run `farsite-game --engine sdk attach tcp://127.0.0.1:47890`.".into(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_report_runs_and_inspects_unreal_project_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = farsite_game_testkit::GameSandbox::new("doctor");
        let uproj = sandbox.file("Demo.uproject");
        std::fs::write(&uproj, r#"{"FileVersion":3,"Plugins":[]}"#)?;

        let check = inspect_project_config(&uproj);
        assert_eq!(check.engine, "unreal");
        assert!(!check.ready);
        assert!(check.issues.len() >= 2);
        assert!(check.fix_snippet.is_some());

        let (json_out, code) = run_doctor(Some(&uproj), true);
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&json_out)?;
        assert!(v.get("os").is_some());
        assert!(v.get("permissions").and_then(|p| p.as_array()).is_some());
        assert!(v.get("engines").and_then(|e| e.as_array()).is_some());
        Ok(())
    }

    #[test]
    fn inspect_project_config_checks_godot_import_cache_and_csharp_dlls() {
        let sandbox = farsite_game_testkit::GameSandbox::new("doctor-godot");
        let proj_dir = sandbox.dir("demo_cs");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            proj_dir.join("project.godot"),
            "[application]\nconfig/name=\"Demo\"\n",
        )
        .unwrap();
        std::fs::write(proj_dir.join("Demo.csproj"), "<Project />").unwrap();

        let check = inspect_project_config(&proj_dir);
        assert_eq!(check.engine, "godot (C#)");
        assert!(!check.ready);
        assert!(check.issues.iter().any(|i| i.contains(".godot")));
        assert!(check.issues.iter().any(|i| i.contains("C#")));
    }

    #[test]
    fn inspect_project_config_detects_sdk_integration() {
        let sandbox = farsite_game_testkit::GameSandbox::new("doctor-sdk");
        let proj_dir = sandbox.dir("custom_game");
        std::fs::create_dir_all(proj_dir.join("include")).unwrap();
        std::fs::write(proj_dir.join("include/farsite_game_sdk.h"), "// sdk").unwrap();

        let check = inspect_project_config(&proj_dir);
        assert!(check.engine.starts_with("sdk ("));
        assert!(check.engine.contains('c'));
        assert!(check.ready);
        assert!(check.issues.is_empty());
    }
}
