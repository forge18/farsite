//! Encrypted local credential vault (`farsite vault set|list|delete|fill`).
//! Keeps secrets encrypted at rest (SHA-256 CTR + HMAC-SHA256 MAC with mode-600 keyfile)
//! and fills them directly into inputs so plaintext secrets never enter LLM output.

use crate::crypto::{constant_time_eq, random_bytes, sha256_bytes, write_owner_only_file, create_owner_only_dir};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Default, Serialize, Deserialize)]
struct VaultStore {
    version: u32,
    entries: BTreeMap<String, VaultEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultEntry {
    nonce_b64: String,
    ciphertext_b64: String,
    mac_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_origin: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StorageStateEnvelope {
    farsite_encrypted_state: u32,
    nonce_b64: String,
    ciphertext_b64: String,
    mac_b64: String,
    context: String,
}
const STORAGE_STATE_CONTEXT: &str = "farsite-storage-state-v1";

pub fn encrypt_storage_state(plain_json: &str) -> Result<String, String> {
    encrypt_storage_state_at(&default_vault_path(), plain_json)
}
pub fn decrypt_storage_state_if_encrypted(raw: &str) -> Result<String, String> {
    decrypt_storage_state_at(&default_vault_path(), raw)
}
fn encrypt_storage_state_at(vault_path: &Path, plain_json: &str) -> Result<String, String> {
    let key = load_or_create_key(vault_path)?;
    let (enc_key, mac_key) = derive_subkeys(&key);
    let entry = encrypt_entry(&enc_key, &mac_key, plain_json.as_bytes(), Some(STORAGE_STATE_CONTEXT))?;
    serde_json::to_string(&StorageStateEnvelope {
        farsite_encrypted_state: 1,
        nonce_b64: entry.nonce_b64,
        ciphertext_b64: entry.ciphertext_b64,
        mac_b64: entry.mac_b64,
        context: STORAGE_STATE_CONTEXT.into(),
    }).map_err(|e| format!("encode encrypted storage state: {e}"))
}
fn decrypt_storage_state_at(vault_path: &Path, raw: &str) -> Result<String, String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else { return Ok(raw.into()); };
    if value.get("farsite_encrypted_state").is_none() { return Ok(raw.into()); }
    let envelope: StorageStateEnvelope = serde_json::from_value(value).map_err(|e| format!("invalid encrypted storage state: {e}"))?;
    if envelope.farsite_encrypted_state != 1 || envelope.context != STORAGE_STATE_CONTEXT { return Err("unsupported encrypted storage-state envelope".into()); }
    let entry = VaultEntry { nonce_b64: envelope.nonce_b64, ciphertext_b64: envelope.ciphertext_b64, mac_b64: envelope.mac_b64, bound_origin: Some(STORAGE_STATE_CONTEXT.into()) };
    let key = load_existing_key(vault_path)?;
    let (enc_key, mac_key) = derive_subkeys(&key);
    decrypt_entry("storage-state", &entry, &enc_key, &mac_key, 3)
}
pub fn known_secret_values() -> Vec<String> {
    let path = default_vault_path();
    if !path.is_file() { return Vec::new(); }
    let Ok(store) = load_store(&path) else { return Vec::new(); };
    let Ok(key) = load_existing_key(&path) else { return Vec::new(); };
    let (enc_key, mac_key) = if store.version >= 2 { derive_subkeys(&key) } else { (key, key) };
    store.entries.iter().filter_map(|(name, entry)| decrypt_entry(name, entry, &enc_key, &mac_key, store.version).ok()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultResolveError {
    OriginMismatch(String),
    Other(String),
}

impl std::fmt::Display for VaultResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OriginMismatch(m) | Self::Other(m) => f.write_str(m),
        }
    }
}

pub fn normalize_vault_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("vault origin must not be empty".to_string());
    }
    let origin = farsite_runtime::url_origin(trimmed);
    let (scheme, host_port) = origin.split_once("://").ok_or_else(|| {
        format!("invalid vault origin '{trimmed}' (expected http(s)://host[:port])")
    })?;
    if !matches!(scheme, "http" | "https") {
        return Err(format!(
            "unsupported vault origin scheme '{scheme}' (expected http or https)"
        ));
    }
    let host_port = host_port
        .rsplit_once('@')
        .map_or(host_port, |(_, hp)| hp);
    if host_port.is_empty() || host_port.contains(char::is_whitespace) {
        return Err(format!("invalid vault origin host in '{trimmed}'"));
    }
    let normalized_hp = match (scheme, host_port.strip_suffix(":80"), host_port.strip_suffix(":443")) {
        ("http", Some(h), _) if !h.is_empty() => h,
        ("https", _, Some(h)) if !h.is_empty() => h,
        _ => host_port,
    };
    Ok(format!("{scheme}://{normalized_hp}"))
}

pub fn default_vault_path() -> PathBuf {
    if let Ok(p) = std::env::var("FARSITE_VAULT_PATH")
        && !p.trim().is_empty()
    {
        return farsite_proto::normalize_os_path(&p);
    }
    farsite_proto::farsite_cache_dir().join("vault.json")
}

pub fn vault_set(vault_path: &Path, name: &str, value: &str) -> Result<(), String> {
    vault_set_with_origin(vault_path, name, value, None)
}

pub fn vault_set_with_origin(
    vault_path: &Path,
    name: &str,
    value: &str,
    origin: Option<&str>,
) -> Result<(), String> {
    let normalized_origin = match origin {
        Some(raw) => Some(normalize_vault_origin(raw)?),
        None => None,
    };
    let master_key = load_or_create_key(vault_path)?;
    let (enc_key, mac_key) = derive_subkeys(&master_key);
    let mut store = load_store(vault_path)?;
    if store.version < 3 {
        // Re-encrypt any legacy v1/v2 entries under v3 length-prefixed authenticated framing.
        let prev_ver = store.version;
        let legacy_entries = std::mem::take(&mut store.entries);
        for (k, entry) in legacy_entries {
            let plain = if prev_ver >= 2 {
                decrypt_entry(&k, &entry, &enc_key, &mac_key, prev_ver)?
            } else {
                decrypt_entry(&k, &entry, &master_key, &master_key, prev_ver)?
            };
            let new_entry = encrypt_entry(
                &enc_key,
                &mac_key,
                plain.as_bytes(),
                entry.bound_origin.as_deref(),
            )?;
            store.entries.insert(k, new_entry);
        }
        store.version = 3;
    }
    let entry = encrypt_entry(
        &enc_key,
        &mac_key,
        value.as_bytes(),
        normalized_origin.as_deref(),
    )?;
    store.entries.insert(name.to_string(), entry);
    save_store(vault_path, &store)
}

pub fn vault_list(vault_path: &Path) -> Result<Vec<String>, String> {
    let store = load_store(vault_path)?;
    Ok(store.entries.keys().cloned().collect())
}

pub fn vault_delete(vault_path: &Path, name: &str) -> Result<bool, String> {
    let mut store = load_store(vault_path)?;
    let removed = store.entries.remove(name).is_some();
    if removed {
        save_store(vault_path, &store)?;
    }
    Ok(removed)
}

pub fn vault_resolve_secret(vault_path: &Path, name: &str) -> Result<String, String> {
    vault_resolve_secret_for_origin(vault_path, name, None).map_err(|e| e.to_string())
}

pub fn vault_resolve_secret_for_origin(
    vault_path: &Path,
    name: &str,
    current_url: Option<&str>,
) -> Result<String, VaultResolveError> {
    let master_key = load_or_create_key(vault_path).map_err(VaultResolveError::Other)?;
    let store = load_store(vault_path).map_err(VaultResolveError::Other)?;
    let entry = store
        .entries
        .get(name)
        .ok_or_else(|| VaultResolveError::Other(format!("vault entry '{name}' not found")))?;
    // Authenticate the binding before checking it, and decrypt only after origin verification.
    let (enc_key, mac_key) = if store.version >= 2 {
        derive_subkeys(&master_key)
    } else {
        (master_key, master_key)
    };
    let (nonce, cipher) = authenticated_ciphertext(name, entry, &mac_key, store.version)
        .map_err(VaultResolveError::Other)?;

    if let Some(expected_origin) = &entry.bound_origin {
        let actual_origin = current_url
            .and_then(|u| normalize_vault_origin(u).ok())
            .unwrap_or_else(|| "<none>".to_string());
        if !actual_origin.eq_ignore_ascii_case(expected_origin) {
            return Err(VaultResolveError::OriginMismatch(format!(
                "vault entry '{name}' is origin-bound to '{expected_origin}' and cannot be filled on '{actual_origin}'"
            )));
        }
    }
    String::from_utf8(xor_stream(&enc_key, &nonce, &cipher))
        .map_err(|e| VaultResolveError::Other(format!("invalid utf-8 in vault entry '{name}': {e}")))
}

fn derive_subkeys(master_key: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    (
        hmac_sha256(master_key, b"farsite-vault-enc-v2"),
        hmac_sha256(master_key, b"farsite-vault-mac-v2"),
    )
}

fn build_mac_input_legacy(nonce: &[u8], cipher: &[u8], bound_origin: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(nonce.len() + cipher.len() + 32);
    out.extend_from_slice(nonce);
    out.extend_from_slice(cipher);
    if let Some(origin) = bound_origin {
        out.extend_from_slice(b"\0origin:");
        out.extend_from_slice(origin.as_bytes());
    }
    out
}

/// Unambiguous length-prefixed MAC input (vault format v3) separating nonce, ciphertext, and bound origin.
fn build_mac_input_v3(nonce: &[u8], cipher: &[u8], bound_origin: Option<&str>) -> Vec<u8> {
    let origin_bytes = bound_origin.unwrap_or("").as_bytes();
    let mut out = Vec::with_capacity(16 + nonce.len() + cipher.len() + origin_bytes.len());
    out.extend_from_slice(b"farsite-v3");
    out.extend_from_slice(&(nonce.len() as u32).to_be_bytes());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&(cipher.len() as u32).to_be_bytes());
    out.extend_from_slice(cipher);
    out.push(u8::from(bound_origin.is_some()));
    out.extend_from_slice(&(origin_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(origin_bytes);
    out
}

fn encrypt_entry(
    enc_key: &[u8; 32],
    mac_key: &[u8; 32],
    plaintext: &[u8],
    bound_origin: Option<&str>,
) -> Result<VaultEntry, String> {
    let nonce = random_bytes::<16>()?;
    let cipher = xor_stream(enc_key, &nonce, plaintext);
    let mac = hmac_sha256(mac_key, &build_mac_input_v3(&nonce, &cipher, bound_origin));
    let b64 = base64::engine::general_purpose::STANDARD;
    Ok(VaultEntry {
        nonce_b64: b64.encode(nonce),
        ciphertext_b64: b64.encode(cipher),
        mac_b64: b64.encode(mac),
        bound_origin: bound_origin.map(ToString::to_string),
    })
}

fn decrypt_entry(
    name: &str,
    entry: &VaultEntry,
    enc_key: &[u8; 32],
    mac_key: &[u8; 32],
    version: u32,
) -> Result<String, String> {
    let (nonce, cipher) = authenticated_ciphertext(name, entry, mac_key, version)?;
    String::from_utf8(xor_stream(enc_key, &nonce, &cipher))
        .map_err(|e| format!("invalid utf-8 in vault entry '{name}': {e}"))
}

fn authenticated_ciphertext(
    name: &str,
    entry: &VaultEntry,
    mac_key: &[u8; 32],
    version: u32,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let nonce = b64
        .decode(&entry.nonce_b64)
        .map_err(|e| format!("corrupt vault nonce: {e}"))?;
    let cipher = b64
        .decode(&entry.ciphertext_b64)
        .map_err(|e| format!("corrupt vault ciphertext: {e}"))?;
    let mac = b64
        .decode(&entry.mac_b64)
        .map_err(|e| format!("corrupt vault mac: {e}"))?;
    let mac_input = if version >= 3 {
        build_mac_input_v3(&nonce, &cipher, entry.bound_origin.as_deref())
    } else {
        build_mac_input_legacy(&nonce, &cipher, entry.bound_origin.as_deref())
    };
    let expected = hmac_sha256(mac_key, &mac_input);
    if !constant_time_eq(&mac, &expected) {
        return Err(format!("vault integrity check failed for '{name}'"));
    }
    Ok((nonce, cipher))
}

fn load_or_create_key(vault_path: &Path) -> Result<[u8; 32], String> {
    let key_path = vault_path.with_extension("key");
    if let Ok(raw) = std::fs::read(&key_path)
        && raw.len() == 32
    {
        let mut k = [0u8; 32];
        k.copy_from_slice(&raw);
        return Ok(k);
    }
    if let Some(parent) = key_path.parent() {
        create_owner_only_dir(parent).map_err(|e| format!("create vault dir: {e}"))?;
    }
    let key = random_bytes::<32>()?;
    write_owner_only_file(&key_path, &key, true).map_err(|e| format!("write vault key: {e}"))?;
    Ok(key)
}
fn load_existing_key(vault_path: &Path) -> Result<[u8; 32], String> {
    let raw = std::fs::read(vault_path.with_extension("key")).map_err(|e| format!("read vault key: {e}"))?;
    if raw.len() != 32 { return Err("invalid vault key length".into()); }
    let mut key = [0; 32];
    key.copy_from_slice(&raw);
    Ok(key)
}

fn load_store(vault_path: &Path) -> Result<VaultStore, String> {
    if !vault_path.exists() {
        return Ok(VaultStore {
            version: 3,
            entries: BTreeMap::new(),
        });
    }
    let raw = std::fs::read_to_string(vault_path).map_err(|e| format!("read vault: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse vault: {e}"))
}

fn save_store(vault_path: &Path, store: &VaultStore) -> Result<(), String> {
    if let Some(parent) = vault_path.parent() {
        create_owner_only_dir(parent).map_err(|e| format!("create vault dir: {e}"))?;
    }
    let body = serde_json::to_string_pretty(store).map_err(|e| format!("encode vault: {e}"))?;
    write_owner_only_file(vault_path, body.as_bytes(), false)
        .map_err(|e| format!("write vault: {e}"))?;
    Ok(())
}

fn xor_stream(key: &[u8; 32], nonce: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter: u32 = 0;
    for chunk in data.chunks(32) {
        let mut block_in = Vec::with_capacity(32 + nonce.len() + 4);
        block_in.extend_from_slice(key);
        block_in.extend_from_slice(nonce);
        block_in.extend_from_slice(&counter.to_be_bytes());
        let mask = sha256_bytes(&block_in);
        for (b, m) in chunk.iter().zip(mask.iter()) {
            out.push(b ^ m);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn hmac_sha256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha256_bytes(&inner);
    let mut outer = Vec::with_capacity(96);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha256_bytes(&outer)
}

pub fn vault_set_totp(
    vault_path: &Path,
    name: &str,
    secret_b32: &str,
    digits: u32,
    period: u64,
) -> Result<(), String> {
    vault_set_totp_with_origin(vault_path, name, secret_b32, digits, period, None)
}

pub fn vault_set_totp_with_origin(
    vault_path: &Path,
    name: &str,
    secret_b32: &str,
    digits: u32,
    period: u64,
    origin: Option<&str>,
) -> Result<(), String> {
    let digits = if digits == 0 { 6 } else { digits.clamp(6, 8) };
    let period = if period == 0 { 30 } else { period };
    // Validate base32 secret up front so bad seeds fail immediately.
    let _ = base32_decode(secret_b32)?;
    let encoded = format!("totp:{digits}:{period}:{}", secret_b32.trim());
    vault_set_with_origin(vault_path, name, &encoded, origin)
}

#[derive(Debug)]
pub struct TotpCode {
    pub code: String,
    pub digits: u32,
    pub period: u64,
    pub remaining_seconds: u64,
}

pub fn vault_generate_totp(vault_path: &Path, name: &str) -> Result<TotpCode, String> {
    vault_generate_totp_for_origin(vault_path, name, None).map_err(|e| e.to_string())
}

pub fn vault_generate_totp_for_origin(
    vault_path: &Path,
    name: &str,
    current_url: Option<&str>,
) -> Result<TotpCode, VaultResolveError> {
    let raw = vault_resolve_secret_for_origin(vault_path, name, current_url)?;
    let rest = raw.strip_prefix("totp:").ok_or_else(|| {
        VaultResolveError::Other(format!(
            "vault entry '{name}' is not a TOTP secret (use `vault set-totp`)"
        ))
    })?;
    let mut parts = rest.splitn(3, ':');
    let digits: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6)
        .clamp(6, 8);
    let period: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&p| p > 0)
        .unwrap_or(30);
    let secret = parts
        .next()
        .ok_or_else(|| VaultResolveError::Other(format!("malformed TOTP vault entry '{name}'")))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let code = generate_totp_at(secret, now, digits, period).map_err(VaultResolveError::Other)?;
    let remaining_seconds = period - (now % period);
    Ok(TotpCode {
        code,
        digits,
        period,
        remaining_seconds,
    })
}

/// Pure-Rust RFC 6238 TOTP (HMAC-SHA1) code generator for a Base32 secret at `unix_secs`.
pub fn generate_totp_at(
    secret_b32: &str,
    unix_secs: u64,
    digits: u32,
    period: u64,
) -> Result<String, String> {
    let key = base32_decode(secret_b32)?;
    let period = period.max(1);
    let digits = digits.clamp(6, 8);
    let counter = unix_secs / period;
    let mac = hmac_sha1(&key, &counter.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let bin = (((mac[offset] & 0x7f) as u32) << 24)
        | ((mac[offset + 1] as u32) << 16)
        | ((mac[offset + 2] as u32) << 8)
        | (mac[offset + 3] as u32);
    let modulo = 10u32.pow(digits);
    Ok(format!("{:0width$}", bin % modulo, width = digits as usize))
}

fn base32_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut bits: u64 = 0;
    let mut bit_count: u32 = 0;
    let mut out = Vec::new();
    for ch in input.chars() {
        if ch == '=' || ch.is_ascii_whitespace() || ch == '-' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u8) - b'A',
            '2'..='7' => (ch as u8) - b'2' + 26,
            other => return Err(format!("invalid Base32 character '{other}' in TOTP secret")),
        };
        bits = (bits << 5) | (val as u64);
        bit_count += 5;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push(((bits >> bit_count) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        return Err("TOTP secret decoded to empty key".to_string());
    }
    Ok(out)
}

fn sha1_bytes(msg: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut padded = msg.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc_u32),
                _ => (b ^ c ^ d, 0xca62_c1d6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (idx, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_bytes(key);
        key_block[..20].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_bytes(&inner);
    let mut outer = Vec::with_capacity(84);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1_bytes(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_vault_origin_strips_default_ports_and_rejects_bad_schemes() {
        assert_eq!(normalize_vault_origin("https://App.Example.com:443/login").unwrap(), "https://app.example.com");
        assert_eq!(normalize_vault_origin("http://127.0.0.1:80/path").unwrap(), "http://127.0.0.1");
        assert_eq!(normalize_vault_origin("http://127.0.0.1:8080/path").unwrap(), "http://127.0.0.1:8080");
        assert!(normalize_vault_origin("javascript:alert(1)").is_err());
        assert!(normalize_vault_origin("file:///etc/passwd").is_err());
        assert!(normalize_vault_origin("   ").is_err());
    }
    #[test]
    fn encrypted_storage_state_round_trips_and_plain_json_passes_through() {
        let sandbox = farsite_testkit::TestSandbox::new("vault-storage-state");
        let path = sandbox.path().join("vault.json");
        let plain = r#"{"cookies":[],"origins":[]}"#;
        let encrypted = encrypt_storage_state_at(&path, plain).unwrap();
        assert_eq!(decrypt_storage_state_at(&path, &encrypted).unwrap(), plain);
        assert_eq!(decrypt_storage_state_at(&path, plain).unwrap(), plain);
    }
    #[test]
    fn encrypted_storage_state_rejects_tampering() {
        let sandbox = farsite_testkit::TestSandbox::new("vault-storage-tamper");
        let path = sandbox.path().join("vault.json");
        let raw = encrypt_storage_state_at(&path, "{}").unwrap();
        let mut envelope: serde_json::Value = serde_json::from_str(&raw).unwrap();
        envelope["ciphertext_b64"] = json!("AAAA");
        assert!(decrypt_storage_state_at(&path, &envelope.to_string()).is_err());
        std::fs::write(path.with_extension("key"), [9u8; 32]).unwrap();
        assert!(decrypt_storage_state_at(&path, &raw).is_err());
    }
}
