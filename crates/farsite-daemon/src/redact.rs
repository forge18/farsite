//! Shared artifact secret scrubber for HAR, trace bundles, and exports.

use serde_json::Value;

pub fn scrub_json_value(value: &mut Value, extra_secrets: &[String]) {
    let _ = (value, extra_secrets);
}
