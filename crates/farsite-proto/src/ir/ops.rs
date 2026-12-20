//! Command sub-operation enums (`WaitSpec`, `TabOp`, `AssertOp`, `VaultOp`, `ClockOp`, `WsOp`, etc.).

use crate::{RegionId, SnapshotRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitElementState {
    Visible,
    Hidden,
    Detached,
}

fn default_wait_timeout_ms() -> u64 {
    5_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WaitElementState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fn_expr: Option<String>,
    #[serde(default)]
    pub network_idle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<RegionId>,
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub settle_ms: u64,
    #[serde(default)]
    pub any: bool,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for WaitSpec {
    fn default() -> Self {
        Self {
            target: None,
            state: None,
            url: None,
            text: None,
            fn_expr: None,
            network_idle: false,
            request_url: None,
            response_url: None,
            response_status: None,
            region: None,
            changed: false,
            settle_ms: 0,
            any: false,
            timeout_ms: default_wait_timeout_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TabOp {
    List,
    New { url: String },
    Switch { tab: u64 },
    Close { tab: Option<u64> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DownloadOp {
    List,
    Trigger {
        target: SnapshotRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
    },
    Wait {
        #[serde(default = "default_wait_timeout_ms")]
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClipboardOp {
    Read,
    Write { text: String },
    Copy,
    Paste,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClockOp {
    Freeze {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp_ms: Option<i64>,
    },
    Set {
        timestamp_ms: i64,
    },
    FastForward {
        ms: u64,
    },
    Step {
        #[serde(default = "default_step_frames")]
        frames: u32,
        #[serde(default = "default_step_fps")]
        fps: u32,
    },
    Pending,
    Next,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WsOp {
    List,
    Messages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default)]
        include_heartbeats: bool,
        #[serde(default = "default_ws_limit")]
        limit: usize,
    },
    Mock {
        url_pattern: String,
        message: String,
    },
    Send {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        message: String,
    },
    Wait {
        pattern: String,
        #[serde(default = "default_wait_timeout_ms")]
        timeout_ms: u64,
    },
}

fn default_ws_limit() -> usize {
    50
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SwOp {
    List,
    Clear,
    Block { enabled: bool },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WcagLevel {
    #[default]
    Aa,
    Aaa,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yOptions {
    #[serde(default)]
    pub wcag: WcagLevel,
    #[serde(default)]
    pub check_pixels: bool,
    #[serde(default)]
    pub diff: bool,
    #[serde(default)]
    pub check_keyboard: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WebAuthnOp {
    Enable {
        #[serde(default = "default_webauthn_protocol")]
        protocol: String,
        #[serde(default = "default_webauthn_transport")]
        transport: String,
        #[serde(default = "default_true")]
        user_verified: bool,
    },
    AddCredential {
        rp_id: String,
        user_handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        private_key_b64: Option<String>,
        #[serde(default)]
        sign_count: u32,
    },
    List,
    Clear,
}

fn default_webauthn_protocol() -> String {
    "ctap2".to_string()
}

fn default_webauthn_transport() -> String {
    "internal".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AssertOp {
    Text {
        needle: String,
    },
    TextRegex {
        pattern: String,
    },
    Url {
        pattern: String,
    },
    Visible {
        target: SnapshotRef,
    },
    Count {
        query: String,
        expected: usize,
    },
    A11y {
        #[serde(default)]
        max_violations: usize,
        #[serde(default)]
        wcag: WcagLevel,
    },
    Snapshot {
        region: RegionId,
        baseline: String,
        #[serde(default)]
        update: bool,
    },
    Value {
        target: SnapshotRef,
        expected: String,
    },
    AccessibleName { target: SnapshotRef, expected: String },
    AccessibleDescription { target: SnapshotRef, expected: String },
    Attr {
        target: SnapshotRef,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<String>,
    },
    Css {
        target: SnapshotRef,
        property: String,
        expected: String,
    },
    Class {
        target: SnapshotRef,
        class_name: String,
        exact: bool,
    },
    Focused {
        target: SnapshotRef,
    },
    Editable {
        target: SnapshotRef,
    },
    Checked {
        target: SnapshotRef,
    },
    Enabled {
        target: SnapshotRef,
    },
    Title {
        pattern: String,
    },
    Vitals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lcp_ms: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cls: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inp_ms: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fcp_ms: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttfb_ms: Option<f64>,
    },
    RouteHits {
        url_pattern: String,
        expected: usize,
    },
    Not {
        inner: Box<AssertOp>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "prop", rename_all = "snake_case")]
pub enum GetProp {
    Text,
    Html,
    Value,
    Attr { name: String },
    Box,
    Styles,
    Title,
    Url,
    Count { query: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsState {
    Visible,
    Enabled,
    Checked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MouseOp {
    Move { x: f32, y: f32 },
    Down { button: String },
    Up { button: String },
    Wheel { dx: i32, dy: i32 },
    Click {
        x: f32,
        y: f32,
        button: String,
        click_count: u8,
        modifiers: Vec<String>,
    },
    DoubleClick { x: f32, y: f32, button: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TouchOp {
    Tap { x: f32, y: f32 },
    Pinch {
        x: f32,
        y: f32,
        start_distance: f32,
        end_distance: f32,
        steps: u8,
        angle_deg: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FileChooserOp {
    Set { paths: Vec<String> },
    Clear,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FrameOp {
    Switch { frame_id: u64 },
    Main,
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum VaultOp {
    Set {
        name: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    SetTotp {
        name: String,
        secret: String,
        #[serde(default = "default_totp_digits")]
        digits: u32,
        #[serde(default = "default_totp_period")]
        period: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    List,
    Delete { name: String },
    Fill { name: String, target: SnapshotRef },
    FillTotp { name: String, target: SnapshotRef },
}

fn default_totp_digits() -> u32 {
    6
}

fn default_totp_period() -> u64 {
    30
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CoverageOp {
    Start {
        #[serde(default = "default_true")]
        js: bool,
        #[serde(default = "default_true")]
        css: bool,
    },
    Stop,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TraceOp {
    Start,
    Stop {
        out: String,
    },
    Inspect {
        path: String,
        #[serde(default)]
        failures_only: bool,
    },
    View {
        path: String,
        out: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum InitScriptOp {
    Add { script: String },
    List,
    Clear,
}

fn default_step_frames() -> u32 {
    1
}

fn default_step_fps() -> u32 {
    60
}

