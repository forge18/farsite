use crate::Result;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
pub(crate) use crate::bridge::HEALTH;
const START: &str = "/automation-bridge/v2/screenshot";
const MAX_PNG: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct Receipt {
    capture_id: u64,
    state: State,
    path: String,
    width: u32,
    height: u32,
    format: String,
    sha256: Option<String>,
    failure_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pending,
    Complete,
    Failed,
}

fn data<T: DeserializeOwned>(reply: Value) -> Result<T> {
    if reply["ok"] != true {
        return Err(reply["error"]["message"]
            .as_str()
            .unwrap_or("Invalid Defold Automation Bridge response")
            .to_owned()
            .into());
    }
    Ok(serde_json::from_value(reply["data"].clone())?)
}

#[cfg(test)]
fn available(get: &impl Fn(&str) -> Result<Value>) -> bool {
    crate::bridge::Bridge::discover(get, "fixture").has("screenshot")
}

pub(crate) fn capture(get: &impl Fn(&str) -> Result<Value>) -> Result<Value> {
    let receipt = wait_for_frame(get, Duration::from_secs(2))?;
    let path = verify_frame(&receipt, &std::env::temp_dir())?;
    let path = path.to_str().ok_or("Defold screenshot path is not UTF-8")?;
    Ok(
        json!({"transport": "file_path", "path": path, "width": receipt.width, "height": receipt.height}),
    )
}

fn wait_for_frame(get: &impl Fn(&str) -> Result<Value>, timeout: Duration) -> Result<Receipt> {
    let mut receipt: Receipt = data(get(START)?)?;
    let capture_id = receipt.capture_id;
    if capture_id == 0 {
        return Err("Defold Automation Bridge returned an invalid capture ID".into());
    }
    let path = receipt.path.clone();
    let status_url = format!("{START}/status?capture_id={capture_id}");
    let deadline = Instant::now() + timeout;
    loop {
        match receipt.state {
            State::Complete => return Ok(receipt),
            State::Failed => {
                let reason = receipt
                    .failure_reason
                    .as_deref()
                    .unwrap_or("unknown failure");
                return Err(format!("Defold Automation Bridge screenshot failed: {reason}").into());
            }
            State::Pending if Instant::now() >= deadline => {
                return Err(
                    "Defold Automation Bridge screenshot did not complete before timeout".into(),
                );
            }
            State::Pending => {}
        }
        thread::sleep(Duration::from_millis(25));
        receipt = data(get(&status_url)?)?;
        if receipt.capture_id != capture_id || receipt.path != path {
            return Err("Defold Automation Bridge returned a different screenshot receipt".into());
        }
    }
}

fn verify_frame(receipt: &Receipt, temp: &Path) -> Result<PathBuf> {
    // The same-host bridge returns a path, not image bytes. Do not pass an
    // arbitrary path from a local HTTP peer to the daemon's frame reader.
    let supplied = Path::new(&receipt.path);
    let filename = supplied
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid Defold screenshot filename")?;
    let suffix = format!("-{}.png", receipt.capture_id);
    if !supplied.is_absolute()
        || !filename
            .strip_prefix("screenshot-")
            .and_then(|name| name.strip_suffix(&suffix))
            .is_some_and(|timestamp| {
                !timestamp.is_empty() && timestamp.bytes().all(|b| b.is_ascii_digit())
            })
    {
        return Err("Invalid Defold screenshot path".into());
    }
    let dir = temp.canonicalize()?.join("automation-bridge");
    let path = supplied.canonicalize()?;
    if path != dir.join(filename) {
        return Err("Defold screenshot is outside the shared temporary capture directory".into());
    }
    if !path.metadata()?.is_file() {
        return Err("Defold screenshot path is not a file".into());
    }
    let mut bytes = Vec::new();
    File::open(&path)?
        .take(MAX_PNG + 1)
        .read_to_end(&mut bytes)?;
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    header.extend(receipt.width.to_be_bytes());
    header.extend(receipt.height.to_be_bytes());
    let pixels = u64::from(receipt.width) * u64::from(receipt.height);
    if receipt.format != "png"
        || pixels == 0
        || pixels > 64 * 1024 * 1024
        || !bytes.starts_with(&header)
        || bytes.len() as u64 > MAX_PNG
    {
        return Err("Invalid Defold screenshot PNG or dimensions".into());
    }
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    if receipt.sha256.as_deref() != Some(&sha256) {
        return Err("Defold screenshot SHA-256 did not match its receipt".into());
    }
    Ok(path)
}

#[cfg(test)]
#[path = "tests/capture.rs"]
mod tests;
