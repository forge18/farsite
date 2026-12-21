use crate::{Engine, HttpEngine, Result, State, decode};
use reqwest::blocking::Client;
use std::{
    num::{NonZeroU16, NonZeroU32},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct OwnedGame {
    child: Child,
    pub(crate) port: NonZeroU16,
    pub(crate) debugger: Option<NonZeroU16>,
    pub(crate) profiler: Option<NonZeroU16>,
    _log: tempfile::NamedTempFile,
}

impl OwnedGame {
    pub(crate) fn start(client: &Client, engine: &Path, project: &Path) -> Result<Self> {
        let engine = engine.canonicalize()?;
        let project = project.canonicalize()?;
        if project.file_name().and_then(|name| name.to_str()) != Some("game.projectc") {
            return Err("Defold launch requires a Bob-built game.projectc".into());
        }
        let root = project
            .ancestors()
            .skip(1)
            .find(|path| path.join("game.project").is_file())
            .ok_or("Could not find the source game.project above the Bob build output")?;
        let log = tempfile::NamedTempFile::new()?;
        let output = log.reopen()?;
        let child = Command::new(engine)
            .arg(project.strip_prefix(root)?)
            .args([
                "--config=debugger.enabled=1",
                "--config=debugger.address=127.0.0.1",
                "--config=debugger.port=0",
                "--config=debugger.wait=0",
            ])
            .env("DM_SERVICE_PORT", "dynamic")
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .spawn()?;
        let mut game = Self {
            child,
            port: NonZeroU16::MIN,
            debugger: None,
            profiler: None,
            _log: log,
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let text = std::fs::read_to_string(game._log.path())?;
            if let Some(status) = game.child.try_wait()? {
                return Err(format!("Defold exited before startup ({status}): {text}").into());
            }
            if let Some(port) = find_port(&text, "Engine service started on port ") {
                let http = HttpEngine { client, port };
                if decode::<State>(&|path| http.get(path), "/state").is_ok_and(|state| state.ready)
                {
                    game.port = port;
                    game.debugger = find_port(&text, "Lua DAP debugger listening on 127.0.0.1:");
                    game.profiler = text.lines().find_map(|line| {
                        let (_, endpoint) =
                            line.split_once("Initialized Remotery (ws://127.0.0.1:")?;
                        endpoint.strip_suffix("/rmt)")?.parse().ok()
                    });
                    return Ok(game);
                }
            }
            if Instant::now() >= deadline {
                return Err(format!("Defold engine did not become ready: {text}").into());
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub(crate) fn pid(&self) -> Result<NonZeroU32> {
        NonZeroU32::new(self.child.id()).ok_or_else(|| "Missing launched Defold PID".into())
    }
}

impl Drop for OwnedGame {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_port(log: &str, label: &str) -> Option<NonZeroU16> {
    log.lines()
        .filter_map(|line| line.split_once(label)?.1.trim().parse().ok())
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_discovery_reads_only_valid_reported_ports() {
        let log = "ignore 6000\nINFO:ENGINE: Engine service started on port 1\nINFO:DEBUGGER: Lua DAP debugger listening on 127.0.0.1:8123\nINFO:ENGINE: Engine service started on port 54000\nEngine service started on port 0\n";
        assert_eq!(
            find_port(log, "Engine service started on port "),
            NonZeroU16::new(54000)
        );
        assert_eq!(
            find_port(log, "Lua DAP debugger listening on 127.0.0.1:"),
            NonZeroU16::new(8123)
        );
    }
}
