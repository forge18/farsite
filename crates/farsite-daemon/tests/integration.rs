//! Daemon integration tests share one test binary and process-wide fixtures.

#[path = "suite/common.rs"]
mod common;
#[path = "suite/agent_reliability_features.rs"]
mod agent_reliability_features;
#[path = "suite/api_workflow_tools.rs"]
mod api_workflow_tools;
#[path = "suite/batch_and_frames.rs"]
mod batch_and_frames;
#[path = "suite/canvas_and_webgl.rs"]
mod canvas_and_webgl;
#[path = "suite/checkpoint_fork_rewind.rs"]
mod checkpoint_fork_rewind;
#[path = "suite/clock_and_har.rs"]
mod clock_and_har;
#[path = "suite/competitor_parity_suite.rs"]
mod competitor_parity_suite;
#[path = "suite/composite_widgets.rs"]
mod composite_widgets;
#[path = "suite/connect_and_profiles.rs"]
mod connect_and_profiles;
#[path = "suite/cross_engine_parity_closure.rs"]
mod cross_engine_parity_closure;
#[path = "suite/emulation_profiles.rs"]
mod emulation_profiles;
#[path = "suite/expanded_ecosystem_parity.rs"]
mod expanded_ecosystem_parity;
#[path = "suite/init_scripts_and_headers.rs"]
mod init_scripts_and_headers;
#[path = "suite/inline_capture_and_filmstrip.rs"]
mod inline_capture_and_filmstrip;
#[path = "suite/input_and_guardrails.rs"]
mod input_and_guardrails;
#[path = "suite/inputs_and_wait.rs"]
mod inputs_and_wait;
#[path = "suite/intercept_and_emulate.rs"]
mod intercept_and_emulate;
#[path = "suite/lifecycle_and_settling.rs"]
mod lifecycle_and_settling;
#[path = "suite/listen_and_transcribe.rs"]
mod listen_and_transcribe;
#[path = "suite/parity_ergonomics.rs"]
mod parity_ergonomics;
#[path = "suite/phase1d_guardrails.rs"]
mod phase1d_guardrails;
#[path = "suite/phase1d_isolation_and_masking.rs"]
mod phase1d_isolation_and_masking;
#[path = "suite/phase2d_live_widgets.rs"]
mod phase2d_live_widgets;
#[path = "suite/security_hardening.rs"]
mod security_hardening;
#[path = "suite/security_hardening_extra.rs"]
mod security_hardening_extra;
#[path = "suite/speech_and_voice.rs"]
mod speech_and_voice;
#[path = "suite/tablet_and_mobile.rs"]
mod tablet_and_mobile;
#[path = "suite/tabs_download_clipboard.rs"]
mod tabs_download_clipboard;
#[path = "suite/web_gaps_closure.rs"]
mod web_gaps_closure;
#[path = "suite/webauthn_and_trace.rs"]
mod webauthn_and_trace;
#[path = "suite/ws_and_enterprise.rs"]
mod ws_and_enterprise;
