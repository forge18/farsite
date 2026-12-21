//! Daemon integration tests share one test binary and process-wide fixtures.

#[path = "suite/common.rs"]
mod common;
#[path = "suite/action_ergonomics.rs"]
mod action_ergonomics;
#[path = "suite/action_recovery.rs"]
mod action_recovery;
#[path = "suite/api_workflow_tools.rs"]
mod api_workflow_tools;
#[path = "suite/assertions_and_workflows.rs"]
mod assertions_and_workflows;
#[path = "suite/batch_and_frames.rs"]
mod batch_and_frames;
#[path = "suite/canvas_and_webgl.rs"]
mod canvas_and_webgl;
#[path = "suite/checkpoint_fork_rewind.rs"]
mod checkpoint_fork_rewind;
#[path = "suite/clock_and_har.rs"]
mod clock_and_har;
#[path = "suite/composite_widgets.rs"]
mod composite_widgets;
#[path = "suite/connect_and_profiles.rs"]
mod connect_and_profiles;
#[path = "suite/cross_engine.rs"]
mod cross_engine;
#[path = "suite/cross_engine_browsers.rs"]
mod cross_engine_browsers;
#[path = "suite/ecosystem_and_frameworks.rs"]
mod ecosystem_and_frameworks;
#[path = "suite/emulation_profiles.rs"]
mod emulation_profiles;
#[path = "suite/forms_and_wait.rs"]
mod forms_and_wait;
#[path = "suite/guardrails_and_vault.rs"]
mod guardrails_and_vault;
#[path = "suite/init_scripts_and_headers.rs"]
mod init_scripts_and_headers;
#[path = "suite/inline_capture_and_filmstrip.rs"]
mod inline_capture_and_filmstrip;
#[path = "suite/input_guardrails.rs"]
mod input_guardrails;
#[path = "suite/intercept_and_emulate.rs"]
mod intercept_and_emulate;
#[path = "suite/lifecycle_and_settling.rs"]
mod lifecycle_and_settling;
#[path = "suite/listen_and_transcribe.rs"]
mod listen_and_transcribe;
#[path = "suite/live_widgets_and_touch.rs"]
mod live_widgets_and_touch;
#[path = "suite/modern_web_features.rs"]
mod modern_web_features;
#[path = "suite/security_hardening.rs"]
mod security_hardening;
#[path = "suite/security_redaction_and_origins.rs"]
mod security_redaction_and_origins;
#[path = "suite/session_isolation_and_masking.rs"]
mod session_isolation_and_masking;
#[path = "suite/speech_and_voice.rs"]
mod speech_and_voice;
#[path = "suite/tablet_and_mobile.rs"]
mod tablet_and_mobile;
#[path = "suite/tabs_download_clipboard.rs"]
mod tabs_download_clipboard;
#[path = "suite/webauthn_and_trace.rs"]
mod webauthn_and_trace;
#[path = "suite/ws_and_enterprise.rs"]
mod ws_and_enterprise;
#[path = "suite/assert_wait_crawl_coverage.rs"]
mod assert_wait_crawl_coverage;
#[path = "suite/enterprise_proxy_mtls_guardrails.rs"]
mod enterprise_proxy_mtls_guardrails;
#[path = "suite/input_widgets_media_coverage.rs"]
mod input_widgets_media_coverage;
#[path = "suite/multi_engine_advanced_parity.rs"]
mod multi_engine_advanced_parity;
#[path = "suite/multi_engine_attach_and_headed_parity.rs"]
mod multi_engine_attach_and_headed_parity;
#[path = "suite/multi_engine_core_parity.rs"]
mod multi_engine_core_parity;
#[path = "suite/multi_engine_interact_and_inspect_parity.rs"]
mod multi_engine_interact_and_inspect_parity;
#[path = "suite/multi_engine_net_and_realtime_parity.rs"]
mod multi_engine_net_and_realtime_parity;
#[path = "suite/nav_and_inspect_coverage.rs"]
mod nav_and_inspect_coverage;
#[path = "suite/net_api_storage_coverage.rs"]
mod net_api_storage_coverage;
#[path = "suite/preload_dom_and_profiles_coverage.rs"]
mod preload_dom_and_profiles_coverage;
#[path = "suite/visual_clock_window_emulate_coverage.rs"]
mod visual_clock_window_emulate_coverage;
#[path = "suite/workflows_ext_workers_admin_coverage.rs"]
mod workflows_ext_workers_admin_coverage;
