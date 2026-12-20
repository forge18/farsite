//! Linux Accessibility UI provider (`AT-SPI2` bus check + structured diagnostics).

use farsite_game_proto::{DiagnosticCode, GameDiagnostic, UiActionOp, UiNode};

fn atspi_diag(pid: u32) -> GameDiagnostic {
    let bus = std::env::var("AT_SPI_BUS_ADDRESS").ok();
    let msg = if bus.is_some() {
        format!(
            "Linux AT-SPI2 bus detected, but live D-Bus tree walk for pid {pid} is not yet enabled; use engine-native UI or SdkAdapter"
        )
    } else {
        format!(
            "Linux AT-SPI2 accessibility bus (AT_SPI_BUS_ADDRESS) not active for pid {pid}; start at-spi2-registryd or use an engine-native/SDK UI source"
        )
    };
    GameDiagnostic {
        code: DiagnosticCode::Unsupported,
        message: msg,
        target: None,
    }
}

pub fn read_ui_tree(pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
    Err(atspi_diag(pid))
}

pub fn invoke_ui_action(pid: u32, _ui_id: u64, _op: &UiActionOp) -> Result<(), GameDiagnostic> {
    Err(atspi_diag(pid))
}
