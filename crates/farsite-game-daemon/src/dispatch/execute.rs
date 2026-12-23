//! Per-session command routing across scene, UI, input, clock, capture, audio, and diagnostics.

use super::audio::{collect_audio_snapshot, handle_audio};
use super::capture::{capture_rendered_frame, handle_diff_shot, handle_filmstrip, handle_shot};
use super::trace::build_trace_digest;
use super::verify::{evaluate_assert, evaluate_wait, handle_probe};
use super::{
    append_watchlist_deltas, collect_layout_targets, err_resp, lookup_snapshot_props,
    normalize_launch_target, resolve_path, stale_resp,
};
use crate::providers::CoreProviders;
use crate::session::GameSession;
use farsite_game_adapter::AdapterDispatch;
use farsite_game_proto::{
    BufferKind, ClockOp, DiagnosticCode, EntityRef, GameAssertOp, GameDiagnostic, GameIpcCommand,
    GameIpcResponse, InputEvent, TraceBundle,
};
use farsite_game_semantic::{
    audit_ui, audit_wiring, build_world_map, diff_snapshots, find_targets, zoom_snapshot,
};
use farsite_game_visual::{FilmstripConfig, FilmstripSession};
use serde_json::{Value, json};

pub(super) async fn execute_session_cmd(
    session: &mut GameSession,
    session_name: &str,
    providers: &CoreProviders,
    cmd: GameIpcCommand,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    match cmd {
        GameIpcCommand::Targets => match session.adapter.targets().await {
            Ok(targets) => GameIpcResponse::Json {
                value: json!({ "targets": targets, "count": targets.len() }),
            },
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Launch(mut cfg) => {
            cfg.target_path = normalize_launch_target(caller_cwd, &cfg.target_path);
            match session.adapter.launch(cfg).await {
                Ok(target) => {
                    session.target = Some(target);
                    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                        let _ = session.adapter.detach().await;
                        session.target = None;
                        return GameIpcResponse::Error { diagnostic };
                    }
                    GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Attach { target } => match session.adapter.attach(&target).await {
            Ok(info) => {
                session.target = Some(info);
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    let _ = session.adapter.detach().await;
                    session.target = None;
                    return GameIpcResponse::Error { diagnostic };
                }
                GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
            }
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Detach => match session.adapter.detach().await {
            Ok(()) => {
                session.target = None;
                GameIpcResponse::Json {
                    value: json!({ "detached": true }),
                }
            }
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Map => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
        }
        GameIpcCommand::Zoom(mut scope) => {
            if let farsite_game_proto::ZoomScope::Entity { target } = scope {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(target);
                }
                scope = farsite_game_proto::ZoomScope::Entity {
                    target: session.snapshot.entity_ref(target.entity_id),
                };
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            match zoom_snapshot(&session.snapshot, &scope) {
                Ok(view) => GameIpcResponse::Zoom(Box::new(view)),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Find(mut query) => {
            if let Some(near) = query.near {
                if !near.matches_snapshot(&session.snapshot) {
                    return stale_resp(near);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(near);
                }
                query.near = Some(session.snapshot.entity_ref(near.entity_id));
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let hits_res = match session.adapter.find_entities(&query).await {
                Ok(AdapterDispatch::Handled(ents)) if !query.ui_only => {
                    let hits: Vec<farsite_game_proto::FindGameHit> = ents
                        .into_iter()
                        .take(query.limit.max(1))
                        .map(|e| farsite_game_proto::FindGameHit {
                            r#ref: session.snapshot.entity_ref(e.id),
                            domain: "world".into(),
                            kind: e.kind,
                            label: e.name,
                            score: 100,
                            rect: e.screen_rect,
                            distance: e.distance_to_camera,
                        })
                        .collect();
                    if query.strict && hits.len() != 1 {
                        Err(GameDiagnostic {
                            code: DiagnosticCode::InvalidQuery,
                            message: format!(
                                "strict find '{}' expected 1 target, found {}",
                                query.query,
                                hits.len()
                            ),
                            target: None,
                        })
                    } else {
                        Ok(hits)
                    }
                }
                _ => find_targets(&session.snapshot, &query),
            };
            match hits_res {
                Ok(hits) => GameIpcResponse::Json {
                    value: json!({
                        "query": query.query,
                        "tick": session.snapshot.clock.tick,
                        "count": hits.len(),
                        "hits": hits,
                    }),
                },
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Inspect { target } => {
            if !target.matches_snapshot(&session.snapshot) {
                return stale_resp(target);
            }
            match session.adapter.get_props(target.entity_id).await {
                Ok(AdapterDispatch::Handled(props)) => GameIpcResponse::Json {
                    value: json!({ "ref": target, "properties": props }),
                },
                Ok(AdapterDispatch::UseCoreDefault) => {
                    if let Some(props) = lookup_snapshot_props(&session.snapshot, target.entity_id)
                    {
                        GameIpcResponse::Json {
                            value: json!({ "ref": target, "properties": props }),
                        }
                    } else {
                        err_resp(
                            DiagnosticCode::Detached,
                            format!("entity {target} not found"),
                        )
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::SetProp { target, key, value } => {
            if !target.matches_snapshot(&session.snapshot) {
                return stale_resp(target);
            }
            let before = session.snapshot.clone();
            match session
                .adapter
                .set_prop(target.entity_id, &key, value)
                .await
            {
                Ok(AdapterDispatch::Handled(())) => {
                    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                        return GameIpcResponse::Error { diagnostic };
                    }
                    let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                    session.last_diff = Some(diff.clone());
                    GameIpcResponse::Diff {
                        diff: Box::new(diff),
                        filmstrip: None,
                        diagnostic: None,
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "set_prop unsupported by adapter",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Call {
            target,
            method,
            args,
        } => match session.adapter.invoke(&target, &method, &args).await {
            Ok(AdapterDispatch::Handled(result)) => GameIpcResponse::Json {
                value: json!({ "target": target, "method": method, "result": result }),
            },
            Ok(AdapterDispatch::UseCoreDefault) => {
                err_resp(DiagnosticCode::Unsupported, "invoke unsupported")
            }
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::UiAction { target, op } => {
            if !target.matches_snapshot(&session.snapshot) {
                return stale_resp(target);
            }
            let before = session.snapshot.clone();
            match session.adapter.ui_action(target.entity_id, &op).await {
                Ok(AdapterDispatch::Handled(())) => {}
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(provider) = &providers.accessibility else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "no accessibility UI provider configured",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(DiagnosticCode::Detached, "no target PID for UI action");
                    };
                    if let Err(diagnostic) = provider.invoke_ui_action(pid, target.entity_id, &op) {
                        return GameIpcResponse::Error { diagnostic };
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            }
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let diff = diff_snapshots(&before, &session.snapshot, 0.01);
            session.last_diff = Some(diff.clone());
            GameIpcResponse::Diff {
                diff: Box::new(diff),
                filmstrip: None,
                diagnostic: None,
            }
        }
        GameIpcCommand::Input {
            event,
            filmstrip,
            watch,
        } => {
            let mut watch_ids = Vec::new();
            for spec in &watch {
                if let Some((ref_str, _)) = spec.rsplit_once(':')
                    && let Ok(r) = ref_str.parse::<EntityRef>()
                {
                    if !r.matches_snapshot(&session.snapshot) {
                        return stale_resp(r);
                    }
                    watch_ids.push(r.entity_id);
                }
            }
            let before = session.snapshot.clone();
            let before_frame = if filmstrip.is_some() {
                capture_rendered_frame(session, providers).await.ok()
            } else {
                None
            };
            match session.adapter.send_input(&event).await {
                Ok(AdapterDispatch::Handled(())) => {}
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(provider) = &providers.os_input else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "no OS input provider configured",
                        );
                    };
                    if let Err(diagnostic) = provider.send_input(session.target_pid(), &event) {
                        return GameIpcResponse::Error { diagnostic };
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            }
            if let Some(ref mut rec) = session.recorded_inputs {
                rec.push((session.snapshot.clock.tick, event.clone()));
            }
            session.had_input = true;
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            if !watch_ids.is_empty()
                && let Ok(AdapterDispatch::Handled(watched_map)) =
                    session.adapter.watch_props(&watch_ids).await
            {
                for (eid, props) in watched_map {
                    if let Some(ent) = session.snapshot.entities.iter_mut().find(|e| e.id == eid) {
                        for (k, v) in props {
                            ent.properties.insert(k, v);
                        }
                    }
                }
            }
            let mut diff = diff_snapshots(&before, &session.snapshot, 0.01);
            if !watch.is_empty() {
                append_watchlist_deltas(&before, &session.snapshot, &watch, &mut diff);
            }
            let fs_report = if let (Some(opts), Some(f0)) = (filmstrip, before_frame) {
                let layout = collect_layout_targets(&session.snapshot);
                let cfg = FilmstripConfig {
                    roi: opts.roi,
                    ..FilmstripConfig::default()
                };
                let mut fs = FilmstripSession::new(f0.width, f0.height, cfg, layout);
                let _ = fs.push_rgba(0, f0.width, &f0.rgba);
                let extra_frames = opts.frames.unwrap_or(4).clamp(3, 16) as usize - 1;
                let step_ms = if opts.duration_ms == 0 {
                    0
                } else {
                    (opts.duration_ms / (extra_frames as u64)).max(16)
                };
                let start = tokio::time::Instant::now();
                for i in 1..=extra_frames {
                    if step_ms > 0 {
                        tokio::time::sleep_until(
                            start + std::time::Duration::from_millis(i as u64 * step_ms),
                        )
                        .await;
                    }
                    let ts_ms = if step_ms == 0 {
                        i as u64 * 16
                    } else {
                        start.elapsed().as_millis() as u64
                    };
                    if let Ok(fi) = capture_rendered_frame(session, providers).await {
                        let _ = fs.push_rgba(ts_ms, fi.width, &fi.rgba);
                    }
                }
                fs.finish().ok().map(|o| Box::new(o.report))
            } else {
                None
            };
            session.last_diff = Some(diff.clone());
            session.last_input_diff = Some(diff.clone());
            GameIpcResponse::Diff {
                diff: Box::new(diff),
                filmstrip: fs_report,
                diagnostic: None,
            }
        }
        GameIpcCommand::InputGamepadReadTarget => {
            let Some(pid) = session.target_pid() else {
                return err_resp(
                    DiagnosticCode::Detached,
                    "gamepad read requires the attached game PID",
                );
            };
            GameIpcResponse::Json {
                value: json!({ "pid": pid }),
            }
        }
        GameIpcCommand::InputRecordStart => {
            session.recorded_inputs = Some(Vec::new());
            GameIpcResponse::Json {
                value: json!({ "recording_input": true, "session": session_name }),
            }
        }
        GameIpcCommand::InputRecordStop { out } => {
            let Some(events) = session.recorded_inputs.take() else {
                return err_resp(
                    DiagnosticCode::InvalidQuery,
                    "no active input recording on this session; run input record start first",
                );
            };
            let p = resolve_path(caller_cwd, &out);
            let payload = json!({
                "session": session_name,
                "count": events.len(),
                "events": events.iter().map(|(tick, ev)| json!({ "tick": tick, "event": ev })).collect::<Vec<_>>(),
            });
            let bytes = match serde_json::to_vec_pretty(&payload) {
                Ok(b) => b,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
            if let Err(e) = farsite_core::write_owner_only_file(&p, &bytes, false) {
                return err_resp(
                    DiagnosticCode::EngineError,
                    format!("write input recording: {e}"),
                );
            }
            GameIpcResponse::Json {
                value: json!({
                    "count": events.len(),
                    "out": farsite_core::format_display_path(&p),
                }),
            }
        }
        GameIpcCommand::InputReplay { file } => {
            let p = resolve_path(caller_cwd, &file);
            let raw = match std::fs::read_to_string(&p) {
                Ok(s) => s,
                Err(e) => {
                    return err_resp(
                        DiagnosticCode::InvalidQuery,
                        format!("read input recording {file}: {e}"),
                    );
                }
            };
            let parsed: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return err_resp(
                        DiagnosticCode::InvalidQuery,
                        format!("parse input recording {file}: {e}"),
                    );
                }
            };
            let Some(arr) = parsed.get("events").and_then(Value::as_array) else {
                return err_resp(
                    DiagnosticCode::InvalidQuery,
                    "input recording missing 'events' array",
                );
            };
            let before = session.snapshot.clone();
            let mut replayed = 0usize;
            let mut prev_tick: Option<u64> = None;
            for item in arr {
                if let Some(tick) = item.get("tick").and_then(Value::as_u64) {
                    if let Some(pt) = prev_tick
                        && tick > pt
                    {
                        let delta_ms = (tick - pt).min(120) * 16;
                        tokio::time::sleep(std::time::Duration::from_millis(delta_ms)).await;
                    }
                    prev_tick = Some(tick);
                }
                let ev_val = item.get("event").unwrap_or(item);
                let ev: InputEvent = match serde_json::from_value(ev_val.clone()) {
                    Ok(ev) => ev,
                    Err(e) => {
                        return err_resp(
                            DiagnosticCode::InvalidQuery,
                            format!("invalid event #{replayed} in {file}: {e}"),
                        );
                    }
                };
                match session.adapter.send_input(&ev).await {
                    Ok(AdapterDispatch::Handled(())) => {}
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        let Some(provider) = &providers.os_input else {
                            return err_resp(
                                DiagnosticCode::Unsupported,
                                "no OS input provider configured",
                            );
                        };
                        if let Err(diagnostic) = provider.send_input(session.target_pid(), &ev) {
                            return GameIpcResponse::Error { diagnostic };
                        }
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        return err_resp(DiagnosticCode::Unsupported, msg);
                    }
                    Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                }
                replayed += 1;
            }
            session.had_input = true;
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let diff = diff_snapshots(&before, &session.snapshot, 0.01);
            session.last_diff = Some(diff.clone());
            session.last_input_diff = Some(diff.clone());
            GameIpcResponse::Json {
                value: json!({
                    "replayed": replayed,
                    "file": farsite_core::format_display_path(&p),
                    "diff": diff,
                }),
            }
        }
        GameIpcCommand::Audio(op) => handle_audio(session, providers, &op, caller_cwd).await,
        GameIpcCommand::Clock(op) => {
            let before = session.snapshot.clone();
            let is_step = matches!(op, ClockOp::Step { .. });
            let is_status = matches!(op, ClockOp::Status);
            match session.adapter.clock_op(&op).await {
                Ok(AdapterDispatch::Handled(clock)) => {
                    session.snapshot.clock = clock.clone();
                    if is_step {
                        if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                            return GameIpcResponse::Error { diagnostic };
                        }
                        let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                        session.last_diff = Some(diff.clone());
                        GameIpcResponse::Diff {
                            diff: Box::new(diff),
                            filmstrip: None,
                            diagnostic: None,
                        }
                    } else {
                        GameIpcResponse::Json {
                            value: serde_json::to_value(&clock).unwrap_or_default(),
                        }
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) if is_status => {
                    let observed = session.snapshot.telemetry.perf.engine_frame.is_some();
                    if observed && let Err(diagnostic) = session.refresh_snapshot(providers).await {
                        return GameIpcResponse::Error { diagnostic };
                    }
                    let wall = session.wall_clock_state();
                    session.snapshot.clock = wall.clone();
                    GameIpcResponse::Json {
                        value: if observed {
                            json!({"engine_frame": session.snapshot.telemetry.perf.engine_frame,
                                            "wall_time_secs": wall.sim_time_secs, "control_supported": false})
                        } else {
                            serde_json::to_value(&wall).unwrap_or_default()
                        },
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "clock control unsupported by adapter (wall-clock status only)",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Wait(spec) => evaluate_wait(session, providers, &spec).await,
        GameIpcCommand::Assert { mut op, negate } => {
            if let GameAssertOp::Prop { target, .. } = op {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(target);
                }
                if let GameAssertOp::Prop {
                    target: ref mut t, ..
                } = op
                {
                    *t = session.snapshot.entity_ref(target.entity_id);
                }
                // Hydrate live properties for the target entity so lazy-property adapters
                // (Godot, Unity SDB, Unreal Remote Control) reflect engine-side mutations.
                if let Ok(AdapterDispatch::Handled(props)) =
                    session.adapter.get_props(target.entity_id).await
                    && let Some(ent) = session
                        .snapshot
                        .entities
                        .iter_mut()
                        .find(|e| e.id == target.entity_id)
                {
                    for (k, v) in props {
                        ent.properties.insert(k, v);
                    }
                }
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            evaluate_assert(session, providers, &op, negate, caller_cwd).await
        }
        GameIpcCommand::Probe(op) => handle_probe(session, providers, &op, caller_cwd).await,
        GameIpcCommand::Shot {
            annotate,
            target,
            format,
            out,
            base64,
        } => {
            handle_shot(
                session,
                providers,
                annotate,
                target,
                format,
                out.as_deref(),
                base64,
                caller_cwd,
            )
            .await
        }
        GameIpcCommand::BuffersList => {
            let caps = session.adapter.capabilities();
            let available: Vec<BufferKind> = if caps.deep_buffers {
                vec![
                    BufferKind::Color,
                    BufferKind::Depth,
                    BufferKind::Normals,
                    BufferKind::BaseColor,
                    BufferKind::Roughness,
                    BufferKind::CustomDepth,
                    BufferKind::GBuffer,
                ]
            } else {
                vec![BufferKind::Color]
            };
            GameIpcResponse::Json {
                value: json!({
                    "deep_buffers": caps.deep_buffers,
                    "available": available,
                }),
            }
        }
        GameIpcCommand::Buffers { kinds } => match session.adapter.capture_buffers(&kinds).await {
            Ok(AdapterDispatch::Handled(bufs)) => GameIpcResponse::Json {
                value: json!({ "count": bufs.len(), "buffers": bufs }),
            },
            Ok(AdapterDispatch::UseCoreDefault) => {
                err_resp(DiagnosticCode::Unsupported, "deep buffers unsupported")
            }
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::DebugDraw { mode } => match session.adapter.set_debug_draw(mode).await {
            Ok(AdapterDispatch::Handled(())) => GameIpcResponse::Json {
                value: json!({ "debug_draw": mode }),
            },
            Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                DiagnosticCode::Unsupported,
                "debug_draw unsupported by adapter",
            ),
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Filmstrip(opts) => {
            handle_filmstrip(session, providers, &opts, caller_cwd).await
        }
        GameIpcCommand::DiffShot {
            baseline,
            crisp_ui,
            threshold,
            masks,
            out,
            base64,
        } => {
            handle_diff_shot(
                session,
                providers,
                &baseline,
                crisp_ui,
                threshold,
                &masks,
                out.as_deref(),
                base64,
                caller_cwd,
            )
            .await
        }
        GameIpcCommand::SceneLoad { path } => match session.adapter.scene_load(&path).await {
            Ok(AdapterDispatch::Handled(())) => {
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
            }
            Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                DiagnosticCode::Unsupported,
                "scene_load unsupported by adapter",
            ),
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Console { command } => {
            match session.adapter.console_command(&command).await {
                Ok(AdapterDispatch::Handled(output)) => GameIpcResponse::Json {
                    value: json!({ "command": command, "output": output }),
                },
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "console command unsupported by adapter",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::AuditUi => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let report = audit_ui(&session.snapshot);
            GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            }
        }
        GameIpcCommand::AuditWiring => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let report = audit_wiring(
                &session.snapshot,
                session.last_input_diff.as_ref(),
                session.had_input,
            );
            GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            }
        }
        GameIpcCommand::Diag => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let audio = collect_audio_snapshot(session, providers).await.ok();
            let fw = session.adapter.framework_spec();
            let mut runtime_metadata = session.adapter.runtime_metadata();
            if runtime_metadata.is_none()
                && let (Some(pid), Some(registry)) =
                    (session.target_pid(), providers.runtime.clone())
            {
                let lang = fw.map(|f| f.language);
                if let Ok(Some(info)) =
                    tokio::task::spawn_blocking(move || registry.inspect_pid(pid, lang)).await
                {
                    runtime_metadata = serde_json::to_value(info).ok();
                }
            }
            GameIpcResponse::Json {
                value: json!({
                    "scene": session.snapshot.scene,
                    "tick": session.snapshot.clock.tick,
                    "viewport": session.snapshot.viewport,
                    "framework": fw.map(|f| f.framework),
                    "ui": fw.map(|f| f.ui),
                    "language": fw.map(|f| f.language),
                    "runtime_metadata": runtime_metadata,
                    "capabilities": session.adapter.capabilities(),
                    "perf": session.snapshot.telemetry.perf,
                    "audio": audio,
                    "logs": session.snapshot.telemetry.logs,
                }),
            }
        }
        GameIpcCommand::TraceStart => {
            session.active_trace = Some(TraceBundle {
                session: session_name.to_string(),
                engine: format!("{:?}", session.adapter.engine_kind()),
                steps: Vec::new(),
            });
            GameIpcResponse::Json {
                value: json!({ "tracing": true, "session": session_name }),
            }
        }
        GameIpcCommand::TraceStop { out } => {
            let Some(bundle) = session.active_trace.take() else {
                return err_resp(
                    DiagnosticCode::InvalidQuery,
                    "no active trace on this session; run trace start first",
                );
            };
            let p = resolve_path(caller_cwd, &out);
            let serialized = match serde_json::to_vec_pretty(&bundle) {
                Ok(b) => b,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
            if let Err(e) = farsite_core::write_owner_only_file(&p, &serialized, false) {
                return err_resp(DiagnosticCode::EngineError, format!("write trace: {e}"));
            }
            let digest =
                build_trace_digest(&bundle, true, Some(farsite_core::format_display_path(&p)));
            GameIpcResponse::Json {
                value: serde_json::to_value(&digest).unwrap_or_default(),
            }
        }
        GameIpcCommand::DaemonStatus
        | GameIpcCommand::DaemonStop
        | GameIpcCommand::SessionList
        | GameIpcCommand::SessionClose { .. }
        | GameIpcCommand::Batch { .. }
        | GameIpcCommand::TraceInspect { .. } => unreachable!(),
    }
}

