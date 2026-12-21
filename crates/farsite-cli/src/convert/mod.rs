//! Translation from parsed [`Cli`] arguments into wire [`IpcRequest`] envelopes.

mod interact;
mod net_assert;

use crate::CliError;
use crate::batch::{norm_path, parse_batch_input};
use crate::commands::*;
use farsite_proto::{
    A11yOptions, CassetteOp, ClipboardOp, CoverageOp, DownloadOp, EnvOp, FileChooserOp, FrameOp,
    GetProp, HttpPolicy, InitScriptOp, InlineCaptureOptions, IpcCommand, IpcRequest, IsState,
    ListenOptions, MediaOp, MouseOp, PdfOptions, RequestOptions, ShotOptions, SwOp, TabOp,
    TouchOp, TraceOp, VideoOp, WaitSpec, WindowOp, normalize_os_path,
};

impl Cli {
    pub fn to_ipc_request(&self) -> Result<IpcRequest, CliError> {
        let http_policy = HttpPolicy {
            allow_origins: self.allow_origins.clone(),
            block_origins: self.block_origins.clone(),
            read_only_http: self.read_only_http,
            gate_mutations: false,
        };
        let is_shot_cmd = matches!(self.command, Commands::Shot(_));
        let is_listen_cmd = matches!(self.command, Commands::Listen { .. });
        let capture = if !is_shot_cmd && (self.shot || self.filmstrip) {
            Some(InlineCaptureOptions {
                shot: self.shot,
                filmstrip: self.filmstrip,
                start: self.shot_start,
                duration_ms: self.shot_duration,
                interval_ms: self.shot_interval,
                out: self.shot_out.as_deref().map(norm_path),
                annotate: false,
                max_width: Some(1024),
            })
        } else {
            None
        };
        let listen = if !is_listen_cmd && self.listen {
            Some(ListenOptions {
                duration_ms: self.listen_duration,
                out: self.listen_out.as_deref().map(norm_path),
                base64: self.listen_out.is_none(),
                transcribe: self.transcribe,
                transcribe_cmd: self.transcribe_cmd.clone(),
            })
        } else {
            None
        };
        let open_state = match &self.command {
            Commands::Open { state, .. } => state.as_deref(),
            _ => None,
        };
        let client_certificates = if let Some(cert) = &self.client_cert {
            let (origin, cert_path) = if let Some((origin, path)) = cert
                .split_once('=')
                .filter(|(origin, _)| origin.starts_with("https://"))
            {
                (origin.to_owned(), path.to_owned())
            } else {
                let url = match &self.command {
                    Commands::Open { url, .. } => url,
                    Commands::Req(args) => &args.url,
                    _ => {
                        return Err(CliError::InvalidArgument(
                            "--client-cert requires HTTPS_ORIGIN=PATH for this command".into(),
                        ));
                    }
                };
                (url.clone(), cert.clone())
            };
            vec![farsite_proto::ClientCertificate {
                origin,
                cert_path: Some(norm_path(&cert_path)),
                key_path: self.client_key.as_deref().map(norm_path),
                ..Default::default()
            }]
        } else {
            Vec::new()
        };
        let (wait_popup, popup_timeout_ms) = match &self.command {
            Commands::Act(args) => (args.wait_popup, args.popup_timeout),
            _ => (false, None),
        };
        let options = RequestOptions {
            session: self.session.clone(),
            engine: match self.command {
                Commands::Cdp { .. } => farsite_proto::EngineKind::Chrome,
                Commands::Bidi { .. } => farsite_proto::EngineKind::Firefox,
                _ => self.engine.unwrap_or_default().into(),
            },
            profile: self.profile.map(Into::into),
            device: self.device.clone(),
            landscape: self.landscape,
            dry_run: self.dry_run,
            confirm_writes: self.confirm_writes,
            clear_overlays: self.clear_overlays,
            mask_untrusted: self.mask_untrusted.unwrap_or(false),
            http_policy,
            extensions: self.extensions.iter().map(|p| norm_path(p)).collect(),
            fake_audio: self.fake_audio.as_deref().map(norm_path),
            fake_video: self.fake_video.as_deref().map(norm_path),
            capture,
            listen,
            proxy: self.proxy.clone(),
            proxy_bypass: self.proxy_bypass.clone(),
            http_auth: self.http_auth.clone(),
            client_certificates,
            ignore_https_errors: self.ignore_https_errors.unwrap_or(false),
            state_path: open_state
                .or(self.state_path.as_deref())
                .map(norm_path),
            grant_permissions: self.grant_permissions.clone(),
            connect: self.connect.clone(),
            profile_dir: self.profile_dir.as_deref().map(norm_path),
            frame: self.frame,
            expect: self.expect.clone(),
            timeout_ms: self.timeout,
            wait_popup,
            popup_timeout_ms,
            owner: self.owner.clone(),
        };

        let command = match &self.command {
            Commands::Open { url, headed, .. } => IpcCommand::Open {
                url: url.clone(),
                headed: *headed,
            },
            Commands::Goto { url } => IpcCommand::Goto { url: url.clone() },
            Commands::Back => IpcCommand::Back,
            Commands::Forward => IpcCommand::Forward,
            Commands::Reload => IpcCommand::Reload,
            Commands::Tabs => IpcCommand::Tabs,
            Commands::Tab { op } => IpcCommand::Tab {
                op: match op {
                    TabSubcommand::List => TabOp::List,
                    TabSubcommand::New { url } => TabOp::New { url: url.clone() },
                    TabSubcommand::Switch { tab } => TabOp::Switch { tab: *tab },
                    TabSubcommand::Close { tab } => TabOp::Close { tab: *tab },
                },
            },
            Commands::Attach { tab } => IpcCommand::Attach { tab: *tab },
            Commands::Detach { tab } => IpcCommand::Detach { tab: *tab },
            Commands::Map => IpcCommand::Map,
            Commands::Zoom { region } => IpcCommand::Zoom { region: *region },
            Commands::Find(args) => interact::convert_find(args, self.frame)?,
            Commands::Frames => IpcCommand::Frames,
            Commands::Frame { op } => IpcCommand::Frame {
                op: match op {
                    FrameSubcommand::Switch { frame_id } => FrameOp::Switch { frame_id: *frame_id },
                    FrameSubcommand::Main => FrameOp::Main,
                    FrameSubcommand::Current => FrameOp::Current,
                },
            },
            Commands::Get { op } => match op {
                GetSubcommand::Text { target } => IpcCommand::Get { prop: GetProp::Text, target: Some(*target) },
                GetSubcommand::Html { target } => IpcCommand::Get { prop: GetProp::Html, target: Some(*target) },
                GetSubcommand::Value { target } => IpcCommand::Get { prop: GetProp::Value, target: Some(*target) },
                GetSubcommand::Attr { target, name } => IpcCommand::Get { prop: GetProp::Attr { name: name.clone() }, target: Some(*target) },
                GetSubcommand::Box { target } => IpcCommand::Get { prop: GetProp::Box, target: Some(*target) },
                GetSubcommand::Styles { target } => IpcCommand::Get { prop: GetProp::Styles, target: Some(*target) },
                GetSubcommand::Title => IpcCommand::Get { prop: GetProp::Title, target: None },
                GetSubcommand::Url => IpcCommand::Get { prop: GetProp::Url, target: None },
                GetSubcommand::Count { query } => IpcCommand::Get { prop: GetProp::Count { query: query.clone() }, target: None },
            },
            Commands::Is { op } => match op {
                IsSubcommand::Visible { target } => IpcCommand::Is { state: IsState::Visible, target: *target },
                IsSubcommand::Enabled { target } => IpcCommand::Is { state: IsState::Enabled, target: *target },
                IsSubcommand::Checked { target } => IpcCommand::Is { state: IsState::Checked, target: *target },
            },
            Commands::Mouse { op } => IpcCommand::Mouse {
                op: match op {
                    MouseSubcommand::Click { x, y, button, count, modifiers } => MouseOp::Click {
                        x: *x, y: *y, button: button.clone(), click_count: *count, modifiers: modifiers.clone(),
                    },
                    MouseSubcommand::Dblclick { x, y, button } => MouseOp::DoubleClick {
                        x: *x, y: *y, button: button.clone(),
                    },
                    MouseSubcommand::Move { x, y } => MouseOp::Move { x: *x, y: *y },
                    MouseSubcommand::Down { button } => MouseOp::Down { button: button.clone() },
                    MouseSubcommand::Up { button } => MouseOp::Up { button: button.clone() },
                    MouseSubcommand::Wheel { dx, dy } => MouseOp::Wheel { dx: *dx, dy: *dy },
                },
            },
            Commands::Touch { op } => IpcCommand::Touch {
                op: match op {
                    TouchSubcommand::Tap { x, y } => TouchOp::Tap { x: *x, y: *y },
                    TouchSubcommand::Pinch { x, y, start_distance, end_distance, steps, angle_deg } => TouchOp::Pinch {
                        x: *x, y: *y, start_distance: *start_distance, end_distance: *end_distance,
                        steps: *steps, angle_deg: *angle_deg,
                    },
                },
            },
            Commands::FileChooser { op } => IpcCommand::FileChooser {
                op: match op {
                    FileChooserSubcommand::Set { paths } => FileChooserOp::Set {
                        paths: paths.iter().map(|p| norm_path(p)).collect(),
                    },
                    FileChooserSubcommand::Clear => FileChooserOp::Clear,
                    FileChooserSubcommand::Status => FileChooserOp::Status,
                },
            },
            Commands::Tree => IpcCommand::Query { include: vec!["tree".into()] },
            Commands::Scroll {
                direction,
                amount,
                target,
            } => {
                let (dx, dy) = match direction.trim().to_ascii_lowercase().as_str() {
                    "up" => (0, -*amount),
                    "left" => (-*amount, 0),
                    "right" => (*amount, 0),
                    "down" => (0, *amount),
                    _ => return Err(CliError::InvalidArgument(format!("invalid scroll direction '{direction}': expected up, down, left or right"))),
                };
                IpcCommand::ScrollPage {
                    dx,
                    dy,
                    target: *target,
                }
            }
            Commands::ScrollIntoView { target } => IpcCommand::ScrollIntoView { target: *target },
            Commands::Type { text } => IpcCommand::TypeFocused { text: text.clone() },
            Commands::SetContent { html } => IpcCommand::SetContent { html: html.clone() },
            Commands::AddStyleTag { content, path } => IpcCommand::AddStyleTag {
                content: content.clone(),
                path: path.as_deref().map(norm_path),
            },
            Commands::AddScriptTag { content, path } => IpcCommand::AddScriptTag {
                content: content.clone(),
                path: path.as_deref().map(norm_path),
            },
            Commands::Highlight { target } => IpcCommand::Highlight { target: *target },
            Commands::Coverage { op } => IpcCommand::Coverage {
                op: match op {
                    CoverageSubcommand::Start { no_js, no_css } => CoverageOp::Start {
                        js: !*no_js,
                        css: !*no_css,
                    },
                    CoverageSubcommand::Stop => CoverageOp::Stop,
                },
            },
            Commands::Vault { op } => interact::convert_vault(op),
            Commands::InitScript { op } => IpcCommand::InitScript {
                op: match op {
                    InitScriptSubcommand::Add { script } => {
                        let resolved = if let Some(path) = script.strip_prefix('@') {
                            let p = normalize_os_path(path);
                            std::fs::read_to_string(&p).map_err(|e| {
                                CliError::InvalidArgument(format!(
                                    "failed to read init-script '{}': {e}",
                                    p.display()
                                ))
                            })?
                        } else {
                            script.clone()
                        };
                        InitScriptOp::Add { script: resolved }
                    }
                    InitScriptSubcommand::List => InitScriptOp::List,
                    InitScriptSubcommand::Clear => InitScriptOp::Clear,
                },
            },
            Commands::Batch {
                file,
                continue_on_error,
            } => {
                let raw = match file {
                    Some(p) => {
                        let norm = normalize_os_path(p);
                        std::fs::read_to_string(&norm).map_err(|e| {
                            CliError::InvalidArgument(format!(
                                "failed to read batch file '{}': {e}",
                                norm.display()
                            ))
                        })?
                    }
                    None => {
                        use std::io::Read as _;
                        let mut s = String::new();
                        let _ = std::io::stdin().read_to_string(&mut s);
                        s
                    }
                };
                IpcCommand::Batch {
                    commands: parse_batch_input(&raw)?,
                    continue_on_error: *continue_on_error,
                }
            }
            Commands::Query { include } => IpcCommand::Query {
                include: include.clone(),
            },
            Commands::Act(args) => {
                interact::convert_act(args.target, args.adaptive.as_deref(), &args.op)?
            }
            Commands::Press { key } => IpcCommand::Press { key: key.clone() },
            Commands::Keydown { key } => IpcCommand::KeyDown { key: key.clone() },
            Commands::Keyup { key } => IpcCommand::KeyUp { key: key.clone() },
            Commands::Wait(w) => {
                if w.settle_ms.is_some() && !w.changed {
                    return Err(CliError::InvalidArgument(
                        "--settle requires --changed".into(),
                    ));
                }
                if w.region.is_some() && !w.changed {
                    return Err(CliError::InvalidArgument(
                        "--region requires --changed".into(),
                    ));
                }
                if w.target.is_none()
                    && w.url.is_none()
                    && w.text.is_none()
                    && w.fn_expr.is_none()
                    && !w.network_idle
                    && w.request_url.is_none()
                    && w.response_url.is_none()
                    && !w.changed
                {
                    return Err(CliError::InvalidArgument(
                        "wait requires at least one condition".into(),
                    ));
                }
                IpcCommand::Wait(WaitSpec {
                    target: w.target,
                    state: w.state.map(Into::into),
                    url: w.url.clone(),
                    text: w.text.clone(),
                    fn_expr: w.fn_expr.clone(),
                    network_idle: w.network_idle,
                    request_url: w.request_url.clone(),
                    response_url: w.response_url.clone(),
                    response_status: w.response_status,
                    region: w.region,
                    changed: w.changed,
                    settle_ms: w.settle_ms.unwrap_or(if w.changed { 300 } else { 0 }),
                    any: w.any,
                    timeout_ms: self.timeout.unwrap_or(5000),
                })
            }
            Commands::Download { op } => IpcCommand::Download {
                op: match op {
                    DownloadSubcommand::List => DownloadOp::List,
                    DownloadSubcommand::Get { target, out } => DownloadOp::Trigger {
                        target: *target,
                        out: out.as_deref().map(norm_path),
                    },
                    DownloadSubcommand::Wait { out } => DownloadOp::Wait {
                        timeout_ms: self.timeout.unwrap_or(10_000),
                        out: out.as_deref().map(norm_path),
                    },
                },
            },
            Commands::Clipboard { op } => IpcCommand::Clipboard {
                op: match op {
                    ClipboardSubcommand::Read => ClipboardOp::Read,
                    ClipboardSubcommand::Write { text } => ClipboardOp::Write { text: text.clone() },
                    ClipboardSubcommand::Copy => ClipboardOp::Copy,
                    ClipboardSubcommand::Paste => ClipboardOp::Paste,
                },
            },
            Commands::Fill { form, assignments } => {
                let mut parsed = Vec::with_capacity(assignments.len());
                for item in assignments {
                    let (k, v) = item
                        .split_once('=')
                        .ok_or_else(|| CliError::InvalidFieldAssignment(item.clone()))?;
                    parsed.push((k.to_string(), v.to_string()));
                }
                IpcCommand::Fill {
                    form: *form,
                    fields: parsed,
                }
            }
            Commands::Pick { target, value } => IpcCommand::Pick {
                target: *target,
                value: value.clone(),
            },
            Commands::SetDate { target, iso_date } => IpcCommand::SetDate {
                target: *target,
                iso_date: iso_date.clone(),
            },
            Commands::Extract(e) => {
                let resolved_schema = match &e.schema {
                    Some(raw) if raw.starts_with('@') => {
                        let p = normalize_os_path(&raw[1..]);
                        let txt = std::fs::read_to_string(&p).map_err(|err| {
                            CliError::InvalidArgument(format!(
                                "failed to read schema file '{}': {err}",
                                p.display()
                            ))
                        })?;
                        Some(txt)
                    }
                    other => other.clone(),
                };
                IpcCommand::Extract {
                    region: e.region,
                    format: e.format.into(),
                    schema: resolved_schema,
                    out: e.out.as_deref().map(norm_path),
                }
            }
            Commands::Collect(c) => {
                let resolved_schema = match &c.schema {
                    Some(raw) if raw.starts_with('@') => {
                        let p = normalize_os_path(&raw[1..]);
                        let txt = std::fs::read_to_string(&p).map_err(|err| {
                            CliError::InvalidArgument(format!(
                                "failed to read schema file '{}': {err}",
                                p.display()
                            ))
                        })?;
                        Some(txt)
                    }
                    other => other.clone(),
                };
                IpcCommand::Collect {
                    list: c.list,
                    limit: c.limit,
                    out: c.out.as_deref().map(norm_path),
                    format: c.format.map(Into::into),
                    schema: resolved_schema,
                    scroll_all: c.scroll_all,
                    next_ref: c.next_ref,
                    max_pages: c.max_pages,
                }
            }
            Commands::Net(n) => net_assert::convert_net(&n.op)?,
            Commands::Route(args) => net_assert::convert_route(args)?,
            Commands::ScanJs {
                endpoints,
                routes,
                graphql,
            } => IpcCommand::ScanJs {
                endpoints: *endpoints,
                routes: *routes,
                graphql: *graphql,
            },
            Commands::Api { op } => match op {
                ApiSubcommand::List => IpcCommand::ApiList,
                ApiSubcommand::Call {
                    id,
                    data,
                    assertions,
                } => IpcCommand::ApiCall {
                    id: *id,
                    data: data.clone(),
                    assertions: assertions.clone(),
                },
            },
            Commands::Req(args) => {
                let mut parsed_headers = Vec::with_capacity(args.headers.len());
                for h in &args.headers {
                    let (k, v) = h.split_once(':').ok_or_else(|| {
                        CliError::InvalidArgument(format!("header '{h}': expected 'Key: Value'"))
                    })?;
                    parsed_headers.push((k.trim().to_string(), v.trim().to_string()));
                }
                IpcCommand::Req {
                    method: args.method.clone(),
                    url: args.url.clone(),
                    headers: parsed_headers,
                    data: args.data.clone(),
                    assertions: args.assertions.clone(),
                }
            }
            Commands::Env { op } => {
                let op = match op {
                    None | Some(EnvSubcommand::List) => EnvOp::List,
                    Some(EnvSubcommand::Get { key }) => EnvOp::Get { key: key.clone() },
                    Some(EnvSubcommand::Set { key, value }) => EnvOp::Set {
                        key: key.clone(),
                        value: value.clone(),
                    },
                    Some(EnvSubcommand::Clear) => EnvOp::Clear,
                    Some(EnvSubcommand::Load { path }) => EnvOp::Load {
                        path: norm_path(path),
                    },
                };
                IpcCommand::Env { op }
            }
            Commands::Dom {
                target,
                styles,
                html,
                listeners,
            } => IpcCommand::DomInspect {
                target: *target,
                styles: *styles,
                html: *html,
                listeners: *listeners,
            },
            Commands::Eval { expression, file } => {
                let source = if let Some(path) = file {
                    let norm = normalize_os_path(path);
                    std::fs::read_to_string(&norm).map_err(|e| {
                        CliError::InvalidArgument(format!(
                            "failed to read eval file '{}': {e}",
                            norm.display()
                        ))
                    })?
                } else if expression.as_deref() == Some("-") {
                    use std::io::Read as _;
                    let mut buf = String::new();
                    std::io::stdin()
                        .read_to_string(&mut buf)
                        .map_err(|e| CliError::InvalidArgument(format!("read eval stdin: {e}")))?;
                    buf
                } else if let Some(expr) = expression {
                    expr.clone()
                } else {
                    return Err(CliError::InvalidArgument(
                        "eval requires an expression, `-` for stdin, or `--file <path>`".into(),
                    ));
                };
                IpcCommand::Eval { expression: source }
            }
            Commands::Cdp { method, params } | Commands::Bidi { method, params } => {
                let params =
                    serde_json::from_str(params.as_deref().unwrap_or("{}")).map_err(|e| {
                        CliError::InvalidArgument(format!("invalid protocol params JSON: {e}"))
                    })?;
                if matches!(self.command, Commands::Cdp { .. }) {
                    IpcCommand::Cdp {
                        method: method.clone(),
                        params,
                    }
                } else {
                    IpcCommand::Bidi {
                        method: method.clone(),
                        params,
                    }
                }
            }
            Commands::Workers => IpcCommand::Workers,
            Commands::WorkerEval { worker_id, expr } => IpcCommand::WorkerEval {
                worker_id: worker_id.clone(),
                expr: expr.clone(),
            },
            Commands::Extension { op } => IpcCommand::Extension {
                op: match op {
                    ExtensionSubcommand::List => farsite_proto::ExtensionOp::List,
                    ExtensionSubcommand::Eval { expr, target } => farsite_proto::ExtensionOp::Eval {
                        target: target.clone(),
                        expr: expr.clone(),
                    },
                    ExtensionSubcommand::OpenPopup { extension_id, path } => {
                        farsite_proto::ExtensionOp::OpenPopup {
                            extension_id: extension_id.clone(),
                            path: path.clone(),
                        }
                    }
                },
            },
            Commands::Storage { scope, op } => net_assert::convert_storage(*scope, op)?,
            Commands::StorageState { op } => match op {
                StorageStateSubcommand::Save { path, encrypt } => {
                    IpcCommand::StorageStateSave {
                        path: norm_path(path),
                        encrypt: *encrypt,
                    }
                }
                StorageStateSubcommand::Load { path } => {
                    IpcCommand::StorageStateLoad {
                        path: norm_path(path),
                    }
                }
            },
            Commands::Emulate(args) => interact::convert_emulate(args, &self.grant_permissions)?,
            Commands::Dialog { action, prompt } => IpcCommand::Dialog {
                action: (*action).into(),
                prompt: prompt.clone(),
            },
            Commands::Speech(args) => IpcCommand::Speech {
                transcript: args.transcript.clone(),
                interim: args.interim,
                confidence: args.confidence,
                lang: args.lang.clone(),
                wav_out: args.wav_out.as_deref().map(norm_path),
            },
            Commands::Listen {
                duration,
                out,
                base64,
            } => IpcCommand::Listen(ListenOptions {
                duration_ms: duration.or(self.listen_duration),
                out: out.as_deref().or(self.listen_out.as_deref()).map(norm_path),
                base64: *base64,
                transcribe: self.transcribe,
                transcribe_cmd: self.transcribe_cmd.clone(),
            }),
            Commands::Perf => IpcCommand::Perf,
            Commands::Vitals => IpcCommand::Vitals,
            Commands::Read { format } => IpcCommand::Read {
                format: (*format).into(),
            },
            Commands::Links {
                same_origin,
                check_broken,
                include_sitemap,
            } => IpcCommand::Links {
                same_origin: *same_origin,
                check_broken: *check_broken,
                include_sitemap: *include_sitemap,
            },
            Commands::AuditSecurity => IpcCommand::AuditSecurity,
            Commands::AuditUi { no_contrast } => IpcCommand::AuditUi {
                check_contrast: !no_contrast,
            },
            Commands::Handoff(h) => {
                if h.no_wait_ready && h.until_url.is_none() {
                    return Err(CliError::InvalidArgument(
                        "--no-wait-ready requires --until-url".into(),
                    ));
                }
                IpcCommand::Handoff {
                    until_url: h.until_url.clone(),
                    wait_ready: !h.no_wait_ready,
                    timeout_ms: self.timeout.unwrap_or(300_000),
                    return_headless: !h.keep_headed,
                    save_state: h.save_state.as_deref().map(norm_path),
                }
            }
            Commands::Cassette { op } => IpcCommand::Cassette {
                op: match op {
                    CassetteSubcommand::Record { path } => CassetteOp::Record {
                        path: norm_path(path),
                    },
                    CassetteSubcommand::Stop => CassetteOp::Stop,
                    CassetteSubcommand::Replay { path, passthrough } => CassetteOp::Replay {
                        path: norm_path(path),
                        strict: !passthrough,
                    },
                    CassetteSubcommand::Status => CassetteOp::Status,
                },
            },
            Commands::Memory {
                set_baseline,
                diff_baseline,
            } => IpcCommand::Memory {
                set_baseline: *set_baseline,
                diff_baseline: *diff_baseline,
            },
            Commands::Crawl(args) => IpcCommand::Crawl {
                url: args.url.clone(),
                max_pages: args.max_pages,
                max_depth: args.max_depth,
                same_origin: !args.allow_external,
                respect_robots: !args.ignore_robots,
                format: args.format.into(),
                rps: args.rps,
            },
            Commands::Window { op } => IpcCommand::Window {
                op: match op {
                    WindowSubcommand::Get => WindowOp::Get,
                    WindowSubcommand::Maximize => WindowOp::Maximize,
                    WindowSubcommand::Minimize => WindowOp::Minimize,
                    WindowSubcommand::Fullscreen => WindowOp::Fullscreen,
                    WindowSubcommand::Restore => WindowOp::Restore,
                    WindowSubcommand::Rect {
                        x,
                        y,
                        width,
                        height,
                    } => WindowOp::SetRect {
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                    },
                },
            },
            Commands::Diag => IpcCommand::Diag,
            Commands::Tail(args) => IpcCommand::Tail {
                console: args.console,
                network: args.network,
                errors: args.errors,
                duration_ms: args.duration,
                limit: args.limit,
            },
            Commands::Targets => IpcCommand::Targets,
            Commands::AttachTarget { target, url_match } => IpcCommand::AttachTarget {
                target: target.clone(),
                url_match: url_match.clone(),
            },
            Commands::Scene { target, limit } => IpcCommand::Scene {
                target: *target,
                limit: *limit,
            },
            Commands::Probe(p) => interact::convert_probe(&p.refs, p.at.as_deref(), p.r#box.as_deref(), p.padding, p.out.as_deref(), p.base64)?,
            Commands::Shot(s) => IpcCommand::Shot(ShotOptions {
                annotate: s.annotate,
                filmstrip: self.filmstrip,
                full_page: s.full_page,
                target_ref: s.target_ref,
                out: s.out.as_deref().or(self.shot_out.as_deref()).map(norm_path),
                base64: s.base64,
                stdout: s.stdout,
                format: s.format.into(),
                quality: s.quality,
                max_width: s.max_width,
                start: self.shot_start,
                duration_ms: self.shot_duration,
                interval_ms: self.shot_interval,
                mask: s.mask.clone(),
                disable_animations: match s.animations.as_deref() {
                    None => false,
                    Some(a) if a.eq_ignore_ascii_case("allow") => false,
                    Some(a) if a.eq_ignore_ascii_case("disabled") => true,
                    Some(other) => {
                        return Err(CliError::InvalidArgument(format!(
                            "invalid --animations value '{other}' (expected 'allow' or 'disabled')"
                        )));
                    }
                },
                clip: s.clip.as_deref().map(parse_clip_rect).transpose()?,
                omit_background: s.omit_background,
            }),
            Commands::DiffShot(d) => IpcCommand::DiffShot {
                baseline: norm_path(&d.baseline),
                threshold: d.threshold,
                out: d.out.as_deref().map(norm_path),
                base64: d.base64,
                mask: d.mask.clone(),
            },
            Commands::Video { op } => IpcCommand::Video {
                op: match op {
                    VideoSubcommand::Start { path, mask } => VideoOp::Start {
                        path: absolute_path(path)?,
                        mask: mask.clone(),
                    },
                    VideoSubcommand::Stop => VideoOp::Stop,
                    VideoSubcommand::Status => VideoOp::Status,
                },
            },
            Commands::Media { op } => IpcCommand::Media {
                op: match op {
                    MediaSubcommand::List => MediaOp::List,
                    MediaSubcommand::Play { target } => MediaOp::Play { target: *target },
                    MediaSubcommand::Pause { target } => MediaOp::Pause { target: *target },
                    MediaSubcommand::Seek { target, value } => MediaOp::Seek { target: *target, value: *value },
                    MediaSubcommand::Mute { target, value } => MediaOp::Mute { target: *target, value: *value },
                    MediaSubcommand::Volume { target, value } => MediaOp::Volume { target: *target, value: *value },
                    MediaSubcommand::Rate { target, value } => MediaOp::Rate { target: *target, value: *value },
                },
            },
            Commands::Pdf(p) => {
                if let Some(scale) = p.scale
                    && (!scale.is_finite() || !(0.1..=2.0).contains(&scale))
                {
                    return Err(CliError::InvalidArgument(format!(
                        "invalid --scale '{scale}': expected a number between 0.1 and 2.0"
                    )));
                }
                IpcCommand::Pdf(PdfOptions {
                    path: norm_path(&p.path),
                    format: p.format.clone(),
                    landscape: p.landscape,
                    print_background: !p.no_background,
                    margin: p.margin.clone(),
                    header_template: p.header_template.clone(),
                    footer_template: p.footer_template.clone(),
                    page_ranges: p.page_ranges.clone(),
                    scale: p.scale,
                })
            }
            Commands::Har { path, scrub_pii } => IpcCommand::Har {
                path: norm_path(path),
                scrub_pii: *scrub_pii,
            },
            Commands::HarReplay(args) => IpcCommand::Net {
                op: farsite_proto::NetOp::ReplayHar {
                    path: norm_path(&args.path),
                    ignore_params: args.ignore_params.clone(),
                    scrub_pii: args.scrub_pii,
                    strict: args.strict,
                },
            },
            Commands::Clock { op } => net_assert::convert_clock(op)?,
            Commands::Ws { op } => net_assert::convert_ws(op, self.timeout),
            Commands::Sw { op } => IpcCommand::Sw {
                op: match op {
                    SwSubcommand::List => SwOp::List,
                    SwSubcommand::Clear => SwOp::Clear,
                    SwSubcommand::Block { off } => SwOp::Block { enabled: !*off },
                },
            },
            Commands::A11y {
                wcag,
                check_pixels,
                diff,
                check_keyboard,
            } => IpcCommand::A11y(A11yOptions {
                wcag: (*wcag).into(),
                check_pixels: *check_pixels,
                diff: *diff,
                check_keyboard: *check_keyboard,
            }),
            Commands::Webauthn { op } => net_assert::convert_webauthn(op),
            Commands::Assert(a) => net_assert::convert_assert(a.negate, &a.op, self.timeout)?,
            Commands::Trace { op } => IpcCommand::Trace {
                op: match op {
                    TraceSubcommand::Start => TraceOp::Start,
                    TraceSubcommand::Stop { out } => TraceOp::Stop {
                        out: norm_path(out),
                    },
                    TraceSubcommand::Inspect { path, failures } => TraceOp::Inspect {
                        path: norm_path(path),
                        failures_only: *failures,
                    },
                    TraceSubcommand::View { path, out } => TraceOp::View {
                        path: norm_path(path),
                        out: norm_path(out),
                    },
                },
            },
            Commands::Install {
                browser,
                list,
                update,
                clean,
            } => {
                if *clean {
                    IpcCommand::InstallClean {
                        browser: browser.map(Into::into),
                    }
                } else if *update {
                    let Some(target) = browser else {
                        return Err(CliError::Transport(
                            "install --update requires a browser name (chrome, firefox, or webkit)"
                                .into(),
                        ));
                    };
                    IpcCommand::InstallUpdate {
                        browser: (*target).into(),
                    }
                } else if *list || browser.is_none() {
                    IpcCommand::InstallList
                } else {
                    IpcCommand::Install {
                        browser: browser.unwrap().into(),
                    }
                }
            }
            Commands::Doctor => IpcCommand::Doctor,
            Commands::Completions { .. } | Commands::Skill { .. } | Commands::Stdio => {
                return Err(CliError::Transport(
                    "completions, skill, and stdio commands execute locally, not over IPC".into(),
                ));
            }
            Commands::Checkpoint { name } => IpcCommand::Checkpoint { name: name.clone() },
            Commands::Fork { name } => IpcCommand::Fork { name: name.clone() },
            Commands::Rewind { name } => IpcCommand::Rewind { name: name.clone() },
            Commands::Export(args) => IpcCommand::ExportRecipe {
                path: norm_path(&args.recipe),
                format: args.format.into(),
            },
            Commands::Replay { path } => IpcCommand::Replay {
                path: norm_path(path),
            },
            Commands::Session { op } => match op {
                SessionSubcommand::List { owner } => IpcCommand::SessionList {
                    owner: owner.clone(),
                },
                SessionSubcommand::Close { name } => IpcCommand::SessionClose { name: name.clone() },
                SessionSubcommand::CloseAll => IpcCommand::SessionCloseAll,
                SessionSubcommand::Detach { name } => IpcCommand::SessionDetach { name: name.clone() },
            },
            Commands::Daemon { op } => match op {
                Some(DaemonSubcommand::Status) => IpcCommand::DaemonStatus,
                Some(DaemonSubcommand::Stop) => IpcCommand::DaemonStop,
                Some(DaemonSubcommand::Logs { lines }) => IpcCommand::DaemonLogs { lines: *lines },
                Some(DaemonSubcommand::Drain { timeout_ms }) => IpcCommand::DaemonDrain {
                    timeout_ms: *timeout_ms,
                },
                None | Some(DaemonSubcommand::Run) => {
                    return Err(CliError::Transport(
                        "daemon run executes locally, not over IPC".into(),
                    ));
                }
            },
        };

        Ok(IpcRequest { options, command })
    }
}

fn parse_clip_rect(raw: &str) -> Result<(u32, u32, u32, u32), CliError> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(CliError::InvalidArgument(format!(
            "invalid --clip '{raw}': expected x,y,width,height"
        )));
    }
    let parse_u32 = |s: &str| {
        s.parse::<u32>().map_err(|_| {
            CliError::InvalidArgument(format!("invalid --clip '{raw}': expected non-negative integers"))
        })
    };
    let (x, y, w, h) = (
        parse_u32(parts[0])?,
        parse_u32(parts[1])?,
        parse_u32(parts[2])?,
        parse_u32(parts[3])?,
    );
    if w == 0 || h == 0 {
        return Err(CliError::InvalidArgument(format!(
            "invalid --clip '{raw}': width and height must be positive"
        )));
    }
    Ok((x, y, w, h))
}

fn absolute_path(raw: &str) -> Result<String, CliError> {
    let path = normalize_os_path(raw);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| CliError::InvalidArgument(format!("resolve output path: {e}")))?
            .join(path)
    };
    Ok(farsite_proto::format_display_path(&path))
}
