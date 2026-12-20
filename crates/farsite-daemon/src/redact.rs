//! Shared artifact secret scrubber for HAR, trace bundles, and exports.

use serde_json::Value;
const REDACTED: &str = "[REDACTED]";

pub fn scrub_text(input: &str, extra_secrets: &[String]) -> String {
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        let rest = &input[index..];
        if rest.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
            && rest.as_bytes().get(6).is_some_and(u8::is_ascii_whitespace)
            && (index == 0 || !input[..index].chars().next_back().is_some_and(is_word_char))
        {
            let mut start = index + 6;
            while input.as_bytes().get(start).is_some_and(u8::is_ascii_whitespace) { start += 1; }
            let mut end = start;
            while input.as_bytes().get(end).is_some_and(|b| token_byte(*b)) { end += 1; }
            if end > start {
                output.push_str(&input[index..start]);
                output.push_str(REDACTED);
                index = end;
                continue;
            }
        }
        if let Some(end) = jwt_token_len(rest) { output.push_str(REDACTED); index += end; continue; }
        let ch = rest.chars().next().expect("index is within input");
        output.push(ch);
        index += ch.len_utf8();
    }
    let mut secrets: Vec<&str> = extra_secrets.iter().map(String::as_str)
        .filter(|secret| secret.chars().count() >= 4).collect();
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in secrets { output = output.replace(secret, REDACTED); }
    output
}

pub fn scrub_json_value(value: &mut Value, extra_secrets: &[String]) {
    match value {
        Value::String(text) => *text = scrub_text(text, extra_secrets),
        Value::Array(items) => for item in items {
            if let Some(pair) = item.as_array_mut() && pair.len() >= 2
                && pair[0].as_str().is_some_and(is_sensitive_header)
            { pair[1] = Value::String(REDACTED.into()); }
            else { scrub_json_value(item, extra_secrets); }
        },
        Value::Object(object) => {
            if object.get("name").and_then(Value::as_str).is_some_and(is_sensitive_header) {
                object.insert("value".into(), Value::String(REDACTED.into()));
            }
            for (key, item) in object {
                if is_sensitive_header(key) { *item = Value::String(REDACTED.into()); }
                else { scrub_json_value(item, extra_secrets); }
            }
        }
        _ => {}
    }
}

fn is_sensitive_header(name: &str) -> bool {
    matches!(name.trim().to_ascii_lowercase().as_str(), "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key" | "x-auth-token")
}
fn is_word_char(ch: char) -> bool { ch.is_ascii_alphanumeric() || ch == '_' }
fn token_byte(byte: u8) -> bool { byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'~' | b'+' | b'/' | b'=') }
fn jwt_byte(byte: u8) -> bool { byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') }
fn jwt_token_len(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    if !input.starts_with("eyJ") { return None; }
    let mut index = 3;
    let first = index;
    while bytes.get(index).is_some_and(|b| jwt_byte(*b)) { index += 1; }
    if index == first || bytes.get(index) != Some(&b'.') { return None; }
    index += 1;
    if input.get(index..index + 3) != Some("eyJ") { return None; }
    index += 3;
    let second = index;
    while bytes.get(index).is_some_and(|b| jwt_byte(*b)) { index += 1; }
    if index == second || bytes.get(index) != Some(&b'.') { return None; }
    index += 1;
    let third = index;
    while bytes.get(index).is_some_and(|b| jwt_byte(*b)) { index += 1; }
    (index > third).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn scrubs_bearer_jwt_and_extra_values() {
        let secrets = vec!["vault-secret-123".into()];
        assert_eq!(scrub_text("Bearer abc.def raw eyJaaa.eyJbbb.ccc vault-secret-123", &secrets), "Bearer [REDACTED] raw [REDACTED] [REDACTED]");
        assert_eq!(scrub_text("eyJaaa.eyJbbb.ccc.", &[]), "[REDACTED].");
    }
    #[test]
    fn scrubs_header_pairs_objects_and_maps() {
        let mut value = json!({"headers": [["Cookie", "sid=abc"]], "x": [{"name":"X-Auth-Token","value":"abc"}], "Authorization":"secret"});
        scrub_json_value(&mut value, &[]);
        assert_eq!(value["headers"][0][1], REDACTED);
        assert_eq!(value["x"][0]["value"], REDACTED);
        assert_eq!(value["Authorization"], REDACTED);
    }
}
