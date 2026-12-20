//! Interaction, find, vault, emulation, and probe CLI-to-IPC translators.

use crate::CliError;
use crate::batch::{norm_path, parse_geo, parse_viewport};
use crate::commands::*;
use farsite_proto::{
    ActionOp, EmulateConfig, FindQuery, IpcCommand, ProbeOp, SnapshotRef, VaultOp,
};

pub(super) fn convert_find(args: &FindArgs, frame: Option<u64>) -> Result<IpcCommand, CliError> {
    let FindArgs {
        query, role, region, label, placeholder, testid, alt, title, above, below, left_of,
        right_of, near, near_px, adaptive, css, no_pierce_shadow, xpath, limit,
        has_text, has_not_text, visible, exact, strict, nth, first, last,
        include_non_interactive, level, checked, pressed, expanded, disabled, selected, name,
    } = args;
    if (css.is_some() || xpath.is_some()) && (
        (css.is_some() && xpath.is_some()) || query.is_some() || role.is_some() || region.is_some()
        || label.is_some() || placeholder.is_some() || testid.is_some() || alt.is_some()
        || title.is_some() || above.is_some() || below.is_some() || left_of.is_some()
        || right_of.is_some() || near.is_some() || near_px.is_some() || adaptive.is_some()
        || has_text.is_some() || has_not_text.is_some() || visible.is_some() || *exact
        || *strict || nth.is_some() || *first || *last || *include_non_interactive
        || level.is_some() || checked.is_some() || pressed.is_some() || expanded.is_some()
        || disabled.is_some() || selected.is_some() || name.is_some()
    ) {
        return Err(CliError::InvalidArgument("--css and --xpath cannot be combined with each other or semantic locator filters".into()));
    }
    if *no_pierce_shadow && css.is_none() && xpath.is_none() {
        return Err(CliError::InvalidArgument("--no-pierce-shadow requires --css or --xpath".into()));
    }
    Ok(if let Some(sel) = css {
        IpcCommand::FindSelector {
            selector: sel.clone(),
            xpath: false,
            limit: *limit,
            pierce_shadow: !*no_pierce_shadow,
        }
    } else if let Some(xp) = xpath {
        IpcCommand::FindSelector {
            selector: xp.clone(),
            xpath: true,
            limit: *limit,
            pierce_shadow: !*no_pierce_shadow,
        }
    } else {
        IpcCommand::Find(FindQuery {
            query: query.clone().unwrap_or_default(),
            role: role.clone(),
            region: *region,
            frame_id: frame,
            limit: *limit,
            label: label.clone(),
            placeholder: placeholder.clone(),
            testid: testid.clone(),
            alt: alt.clone(),
            title: title.clone(),
            above: *above,
            below: *below,
            left_of: *left_of,
            right_of: *right_of,
            near: *near,
            near_px: *near_px,
            adaptive_key: adaptive.clone(),
            has_text: has_text.clone(),
            has_not_text: has_not_text.clone(),
            visible_only: *visible,
            exact: *exact,
            strict: *strict,
            nth: nth.or((*first).then_some(0)).or((*last).then_some(-1)),
            include_non_interactive: *include_non_interactive,
            level: *level,
            checked: *checked,
            pressed: *pressed,
            expanded: *expanded,
            disabled: *disabled,
            selected: *selected,
            name: name.clone(),
            ..FindQuery::default()
        })
    })
}

pub(super) fn convert_act(target: SnapshotRef, adaptive: Option<&str>, op: &ActSubcommand) -> Result<IpcCommand, CliError> {
    let action = match op {
        ActSubcommand::Click { x, y, modifiers, force, trial, button, click_count } => match (x, y) {
            (Some(x), Some(y)) => ActionOp::ClickAt {
                x: *x, y: *y, modifiers: modifiers.clone(), force: *force, trial: *trial,
                button: button.clone(), click_count: *click_count,
            },
            (None, None) => ActionOp::Click {
                modifiers: modifiers.clone(), force: *force, trial: *trial,
                button: button.clone(), click_count: *click_count,
            },
            _ => return Err(CliError::InvalidArgument("--x and --y must be supplied together".into())),
        },
        ActSubcommand::Dblclick => ActionOp::DoubleClick,
        ActSubcommand::Rightclick => ActionOp::RightClick,
        ActSubcommand::Hover => ActionOp::Hover,
        ActSubcommand::Focus => ActionOp::Focus,
        ActSubcommand::Blur => ActionOp::Blur,
        ActSubcommand::Check => ActionOp::Check,
        ActSubcommand::Uncheck => ActionOp::Uncheck,
        ActSubcommand::Drag { from_x, from_y, to_x, to_y, steps } => ActionOp::Drag {
            from_x: *from_x, from_y: *from_y, to_x: *to_x, to_y: *to_y, steps: *steps,
        },
        ActSubcommand::DragTo { target } => ActionOp::DragTo { target: *target },
        ActSubcommand::Tap => ActionOp::Tap,
        ActSubcommand::Swipe { dx, dy, steps } => ActionOp::Swipe { dx: *dx, dy: *dy, steps: *steps },
        ActSubcommand::Type { text, clear } => ActionOp::Type { text: text.clone(), clear: *clear },
        ActSubcommand::Press { key } => ActionOp::Press { key: key.clone() },
        ActSubcommand::Keydown { key } => ActionOp::KeyDown { key: key.clone() },
        ActSubcommand::Keyup { key } => ActionOp::KeyUp { key: key.clone() },
        ActSubcommand::Select { values } if values.len() == 1 => ActionOp::Select { value: values[0].clone() },
        ActSubcommand::Select { values } => ActionOp::SelectMultiple { values: values.clone() },
        ActSubcommand::Scroll { dx, dy } => ActionOp::Scroll { dx: *dx, dy: *dy },
        ActSubcommand::Upload { paths } => {
            let norm: Vec<String> = paths.iter().map(|p| norm_path(p)).collect();
            if norm.len() == 1 {
                ActionOp::Upload { path: norm.into_iter().next().unwrap_or_default() }
            } else {
                ActionOp::UploadFiles { paths: norm }
            }
        }
    };
    Ok(IpcCommand::Act { target, action, adaptive_key: adaptive.map(ToString::to_string) })
}

pub(super) fn convert_vault(op: &VaultSubcommand) -> IpcCommand {
    IpcCommand::Vault {
        op: match op {
            VaultSubcommand::Set { name, value, origin } => VaultOp::Set {
                name: name.clone(), value: value.clone(), origin: origin.clone(),
            },
            VaultSubcommand::SetTotp { name, secret, digits, period, origin } => VaultOp::SetTotp {
                name: name.clone(), secret: secret.clone(), digits: *digits, period: *period, origin: origin.clone(),
            },
            VaultSubcommand::List => VaultOp::List,
            VaultSubcommand::Delete { name } => VaultOp::Delete { name: name.clone() },
            VaultSubcommand::Fill { name, target } => VaultOp::Fill { name: name.clone(), target: *target },
            VaultSubcommand::FillTotp { name, target } => VaultOp::FillTotp { name: name.clone(), target: *target },
        },
    }
}

pub(super) fn convert_emulate(args: &EmulateArgs, grant_permissions: &[String]) -> Result<IpcCommand, CliError> {
    let EmulateArgs {
        device, viewport, dpr, mobile, touch, landscape, color_scheme, reduced_motion, throttle, ua,
        locale, tz, geo, offline, prefers_contrast, forced_colors, clear_permissions, media,
        cpu_throttle,
    } = args;
    Ok(IpcCommand::Emulate(EmulateConfig {
        device: device.clone(),
        viewport: viewport.as_deref().map(parse_viewport).transpose()?,
        dpr: *dpr,
        is_mobile: *mobile,
        has_touch: *touch,
        user_agent: ua.clone(),
        locale: locale.clone(),
        timezone: tz.clone(),
        geolocation: geo.as_deref().map(parse_geo).transpose()?,
        offline: *offline,
        landscape: *landscape,
        color_scheme: color_scheme.clone(),
        reduced_motion: *reduced_motion,
        throttle: throttle.clone(),
        grant_permissions: grant_permissions.to_vec(),
        clear_permissions: *clear_permissions,
        prefers_contrast: prefers_contrast.clone(),
        forced_colors: forced_colors.clone(),
        media: media.clone(),
        cpu_throttle: *cpu_throttle,
    }))
}

pub(super) fn convert_probe(
    refs: &[SnapshotRef],
    at: Option<&str>,
    r#box: Option<&str>,
    padding: u32,
    out: Option<&str>,
    base64: bool,
) -> Result<IpcCommand, CliError> {
    if let Some(pt) = at {
        let parts: Vec<f32> = pt
            .split(',')
            .map(|s| s.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .map_err(|_| CliError::InvalidArgument(format!("invalid --at '{pt}': expected 'x,y'")))?;
        if parts.len() != 2 {
            return Err(CliError::InvalidArgument(format!("invalid --at '{pt}': expected 'x,y'")));
        }
        Ok(IpcCommand::Probe(ProbeOp::Point { x: parts[0], y: parts[1] }))
    } else if let Some(bx) = r#box {
        let parts: Vec<f32> = bx
            .split(',')
            .map(|s| s.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .map_err(|_| CliError::InvalidArgument(format!("invalid --box '{bx}': expected 'x,y,width,height'")))?;
        if parts.len() != 4 {
            return Err(CliError::InvalidArgument(format!("invalid --box '{bx}': expected 'x,y,width,height'")));
        }
        Ok(IpcCommand::Probe(ProbeOp::Box { x: parts[0], y: parts[1], width: parts[2], height: parts[3] }))
    } else if !refs.is_empty() {
        Ok(IpcCommand::Probe(ProbeOp::Refs {
            refs: refs.to_vec(),
            padding,
            out: out.map(norm_path),
            base64,
        }))
    } else {
        Err(CliError::InvalidArgument(
            "probe requires one or more @gN:eM refs, --at x,y, or --box x,y,w,h".to_string(),
        ))
    }
}
