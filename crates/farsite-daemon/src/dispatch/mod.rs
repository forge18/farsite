//! Single unified cross-engine command dispatcher sitting directly above the [`EngineTab`] seam.
//! Every engine-agnostic command runs ONCE here for Native, Chrome, Firefox, and WebKit —
//! ending four-way bridge copy-paste structurally.

mod capture;
mod inspect;
mod interact;
mod net;
mod storage;

use crate::session_state::Session;
use farsite_paint::PaintBackend;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse,
};
use farsite_semantic::SemanticOptions;
use std::time::Duration;

/// Dispatch every engine-agnostic command once across Native, Chrome, Firefox, and WebKit.
/// Returns `Some(IpcResponse)` if handled here, or `None` ONLY for true host/tab lifecycle
/// commands (`Open`, `Tab`, `Tabs`, `Checkpoint`, `Fork`, `Rewind`, `StorageStateLoad`).
#[allow(clippy::too_many_arguments)]
pub async fn try_dispatch_unified(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
    paint_backend: PaintBackend,
    settle_timeout: Duration,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Net { op } => {
            Some(Box::pin(net::dispatch_net(session, engine, req, op)).await)
        }
        IpcCommand::Shot(opts) => {
            Some(capture::dispatch_shot(session, engine, opts, paint_backend).await)
        }
        IpcCommand::Query { include } => {
            Some(capture::dispatch_query(session, engine, include, sem_opts, paint_backend).await)
        }
        IpcCommand::Wait(spec) => {
            Some(interact::dispatch_wait(session, engine, spec, sem_opts).await)
        }
        IpcCommand::Clipboard { op } => {
            Some(storage::dispatch_clipboard(session, engine, op, settle_timeout, sem_opts).await)
        }
        IpcCommand::Download { op } => {
            Some(net::dispatch_download(session, engine, op).await)
        }
        IpcCommand::Storage { scope, op } => {
            Some(storage::dispatch_storage(session, engine, *scope, op).await)
        }
        IpcCommand::StorageStateSave { path } => {
            Some(storage::dispatch_storage_state_save(session, engine, path).await)
        }
        IpcCommand::Pdf(_) | IpcCommand::DiffShot { .. } | IpcCommand::Probe(_) => {
            capture::dispatch_capture_cmd(session, engine, req, paint_backend).await
        }
        IpcCommand::Har { .. }
        | IpcCommand::ScanJs { .. }
        | IpcCommand::ApiList
        | IpcCommand::ApiCall { .. }
        | IpcCommand::Req { .. }
        | IpcCommand::Env { .. } => net::dispatch_net_cmd(session, engine, req).await,
        IpcCommand::Map
        | IpcCommand::Zoom { .. }
        | IpcCommand::Find(_)
        | IpcCommand::FindSelector { .. }
        | IpcCommand::Frames
        | IpcCommand::Frame { .. }
        | IpcCommand::Get { .. }
        | IpcCommand::Is { .. }
        | IpcCommand::Vitals
        | IpcCommand::Read { .. }
        | IpcCommand::Links { .. }
        | IpcCommand::AuditSecurity
        | IpcCommand::Memory { .. }
        | IpcCommand::Assert { .. }
        | IpcCommand::A11y(_)
        | IpcCommand::Extract { .. }
        | IpcCommand::DomInspect { .. }
        | IpcCommand::Perf
        | IpcCommand::Diag
        | IpcCommand::Scene { .. }
        | IpcCommand::Coverage { .. } => {
            inspect::dispatch_inspect_cmd(session, engine, req, sem_opts, paint_backend).await
        }
        IpcCommand::Window { .. }
        | IpcCommand::Mouse { .. }
        | IpcCommand::ScrollPage { .. }
        | IpcCommand::ScrollIntoView { .. }
        | IpcCommand::Highlight { .. }
        | IpcCommand::AddStyleTag { .. }
        | IpcCommand::AddScriptTag { .. }
        | IpcCommand::Clock { .. }
        | IpcCommand::Sw { .. }
        | IpcCommand::Ws { .. }
        | IpcCommand::Speech { .. }
        | IpcCommand::Attach { .. }
        | IpcCommand::Detach { .. }
        | IpcCommand::Back
        | IpcCommand::Forward
        | IpcCommand::Reload
        | IpcCommand::SetContent { .. }
        | IpcCommand::Eval { .. }
        | IpcCommand::InitScript { .. }
        | IpcCommand::Emulate(_)
        | IpcCommand::Dialog { .. }
        | IpcCommand::WebAuthn { .. }
        | IpcCommand::Press { .. }
        | IpcCommand::KeyDown { .. }
        | IpcCommand::KeyUp { .. }
        | IpcCommand::TypeFocused { .. }
        | IpcCommand::Act { .. }
        | IpcCommand::Fill { .. }
        | IpcCommand::Pick { .. }
        | IpcCommand::SetDate { .. }
        | IpcCommand::Collect { .. }
        | IpcCommand::ExportRecipe { .. }
        | IpcCommand::Replay { .. } => {
            interact::dispatch_interact_cmd(
                session,
                engine,
                req,
                sem_opts,
                paint_backend,
                settle_timeout,
                max_tabs,
                default_viewport,
            )
            .await
        }
        _ => None,
    }
}

pub(super) fn engine_label(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Chrome => "chrome",
        EngineKind::Firefox => "firefox",
        EngineKind::Webkit => "webkit",
        EngineKind::Native | EngineKind::Auto => "native",
    }
}

pub(super) fn resolve_tag_text(
    content: Option<&str>,
    path: Option<&str>,
    kind: &str,
) -> Result<String, ActionDiagnostic> {
    if let Some(c) = content {
        return Ok(c.to_string());
    }
    if let Some(p) = path {
        let norm = farsite_proto::normalize_os_path(p);
        return std::fs::read_to_string(&norm).map_err(|e| {
            diag(
                DiagnosticCode::Detached,
                format!("failed to read {kind} file '{}': {e}", norm.display()),
            )
        });
    }
    Err(diag(
        DiagnosticCode::Detached,
        format!("provide --content or --path for add-{kind}-tag"),
    ))
}

pub(super) fn diag(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}
