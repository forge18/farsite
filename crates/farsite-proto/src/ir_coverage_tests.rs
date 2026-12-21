use crate::{DiagnosticCode, ExportFormat, NodeState, ProtoError, RegionId, RegionKind, SnapshotRef, WaitElementState};

fn roundtrip<T>(value: T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded = serde_json::to_string(&value).unwrap();
    assert_eq!(serde_json::from_str::<T>(&encoded).unwrap(), value);
}

#[test]
fn invalid_snapshot_ref_is_reported_by_parser_and_serde() {
    assert_eq!("bad".parse::<SnapshotRef>(), Err(ProtoError::InvalidSnapshotRef("bad".into())));
    let error = serde_json::from_str::<SnapshotRef>("\"bad\"").unwrap_err();
    assert!(error.to_string().contains("invalid snapshot ref"));
}

#[test]
fn invalid_region_id_is_reported_by_parser_and_serde() {
    assert_eq!("x1".parse::<RegionId>(), Err(ProtoError::InvalidRegionId("x1".into())));
    let error = serde_json::from_str::<RegionId>("\"rnope\"").unwrap_err();
    assert!(error.to_string().contains("invalid region id"));
}

#[test]
fn export_format_auto_roundtrips_and_uses_expected_wire_name() {
    roundtrip(ExportFormat::Auto);
    assert_eq!(serde_json::to_string(&ExportFormat::Auto).unwrap(), "\"auto\"");
}

#[test]
fn requested_node_states_roundtrip() {
    for value in [NodeState::Expanded, NodeState::Invalid, NodeState::Required, NodeState::Collapsed,
        NodeState::NotPressed, NodeState::NotSelected, NodeState::Checked, NodeState::Selected,
        NodeState::Mixed, NodeState::Pressed] { roundtrip(value); }
}

#[test]
fn requested_region_kinds_roundtrip() {
    for value in [RegionKind::Nav, RegionKind::Aside, RegionKind::Header, RegionKind::Footer,
        RegionKind::Toolbar, RegionKind::Section] { roundtrip(value); }
}

#[test]
fn wait_element_states_roundtrip() {
    for value in [WaitElementState::Visible, WaitElementState::Hidden, WaitElementState::Detached] {
        roundtrip(value);
    }
}

#[test]
fn diagnostic_codes_roundtrip_with_screaming_snake_case() {
    for (value, expected) in [(DiagnosticCode::NoListener, "NO_LISTENER"),
        (DiagnosticCode::LoopDetected, "LOOP_DETECTED")] {
        roundtrip(value);
        assert_eq!(serde_json::to_string(&value).unwrap(), format!("\"{expected}\""));
    }
}
