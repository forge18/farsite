//! HTTP Digest challenge responses (RFC 7616), with MD5 and SHA-256 interoperability.

use std::collections::{BTreeMap, hash_map::RandomState};
use std::hash::BuildHasher as _;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Algorithm {
    Md5,
    Sha256,
}

impl Algorithm {
    fn hash(self, bytes: &[u8]) -> String {
        match self {
            Self::Md5 => md5(bytes),
            Self::Sha256 => sha256(bytes),
        }
    }
}

/// Build a response for the strongest supported challenge on the same request.
pub(crate) fn authorization<'a>(
    challenges: impl Iterator<Item = &'a str>,
    credentials: &str,
    method: &str,
    uri: &str,
    body: &[u8],
) -> Option<String> {
    let (username, password) = credentials.split_once(':')?;
    let challenge = challenges
        .flat_map(split_challenges)
        .filter_map(parse_challenge)
        .max_by_key(|c| c.algorithm)?;
    // RandomState is independently seeded by the standard library for each construction.
    let cnonce = format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(0),
        RandomState::new().hash_one(1)
    );
    challenge.respond(username, password, method, uri, body, &cnonce)
}

struct Challenge {
    fields: BTreeMap<String, String>,
    algorithm: Algorithm,
    session: bool,
}

// A header may contain multiple schemes, with commas also allowed in quoted parameters.
fn split_challenges(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in header.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if !quoted && ch == ',' {
            let next = header[index + 1..].trim_start();
            let starts_scheme =
                next.split_once(char::is_whitespace)
                    .is_some_and(|(token, rest)| {
                        !token.contains(['=', ',']) && !rest.trim_start().starts_with('=')
                    });
            if starts_scheme {
                parts.push(&header[start..index]);
                start = index + 1;
            }
        }
    }
    parts.push(&header[start..]);
    parts
}

fn parse_challenge(header: &str) -> Option<Challenge> {
    let (scheme, mut rest) = header.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("digest") {
        return None;
    }
    let mut fields = BTreeMap::new();
    while !rest.trim().is_empty() {
        let (key, value) = rest.trim_start().split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim_start();
        let (parsed, tail) = if let Some(quoted) = value.strip_prefix('"') {
            let mut parsed = String::new();
            let mut escaped = false;
            let mut end = None;
            for (i, ch) in quoted.char_indices() {
                if escaped {
                    parsed.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end = Some(i + 1);
                    break;
                } else {
                    parsed.push(ch);
                }
            }
            (parsed, &quoted[end?..])
        } else {
            let (token, tail) = value.split_once(',').unwrap_or((value, ""));
            (token.trim().to_string(), tail)
        };
        fields.insert(key, parsed);
        rest = tail.trim_start().strip_prefix(',').unwrap_or(tail);
    }
    let name = fields
        .get("algorithm")
        .map_or("md5".into(), |s| s.to_ascii_lowercase());
    let (algorithm, session) = match name.as_str() {
        "md5" => (Algorithm::Md5, false),
        "md5-sess" => (Algorithm::Md5, true),
        "sha-256" => (Algorithm::Sha256, false),
        "sha-256-sess" => (Algorithm::Sha256, true),
        _ => return None,
    };
    Some(Challenge {
        fields,
        algorithm,
        session,
    })
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Challenge {
    fn respond(
        &self,
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        body: &[u8],
        cnonce: &str,
    ) -> Option<String> {
        let realm = self.fields.get("realm")?;
        let nonce = self.fields.get("nonce")?;
        let hash = |s: &str| self.algorithm.hash(s.as_bytes());
        let mut a1 = hash(&format!("{username}:{realm}:{password}"));
        if self.session {
            a1 = hash(&format!("{a1}:{nonce}:{cnonce}"));
        }
        let qop = if let Some(options) = self.fields.get("qop") {
            let supports = |q| options.split(',').any(|v| v.trim().eq_ignore_ascii_case(q));
            if supports("auth") {
                Some("auth")
            } else if supports("auth-int") {
                Some("auth-int")
            } else {
                return None;
            }
        } else {
            None
        };
        let a2 = if qop == Some("auth-int") {
            hash(&format!("{method}:{uri}:{}", self.algorithm.hash(body)))
        } else {
            hash(&format!("{method}:{uri}"))
        };
        let response = if let Some(qop) = qop {
            hash(&format!("{a1}:{nonce}:00000001:{cnonce}:{qop}:{a2}"))
        } else {
            hash(&format!("{a1}:{nonce}:{a2}"))
        };
        let userhash = self
            .fields
            .get("userhash")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let user = if userhash {
            hash(&format!("{username}:{realm}"))
        } else {
            username.to_string()
        };
        let mut header = format!(
            "Digest username={}, realm={}, nonce={}, uri={}, response={}",
            quote(&user),
            quote(realm),
            quote(nonce),
            quote(uri),
            quote(&response)
        );
        if let Some(algorithm) = self.fields.get("algorithm") {
            let canonical = match (self.algorithm, self.session) {
                (Algorithm::Md5, false) => "MD5",
                (Algorithm::Md5, true) => "MD5-sess",
                (Algorithm::Sha256, false) => "SHA-256",
                (Algorithm::Sha256, true) => "SHA-256-sess",
            };
            debug_assert!(canonical.eq_ignore_ascii_case(algorithm));
            header.push_str(&format!(", algorithm={canonical}"));
        }
        if let Some(opaque) = self.fields.get("opaque") {
            header.push_str(&format!(", opaque={}", quote(opaque)));
        }
        if let Some(qop) = qop {
            header.push_str(&format!(
                ", qop={qop}, nc=00000001, cnonce={}",
                quote(cnonce)
            ));
        } else if self.session {
            header.push_str(&format!(", cnonce={}", quote(cnonce)));
        }
        if userhash {
            header.push_str(", userhash=true");
        }
        Some(header)
    }
}

// Digest algorithms are kept private and used only for HTTP authentication interop.
// Padding and rounds follow RFC 1321 (MD5) and FIPS 180-4 (SHA-256).
fn padded(bytes: &[u8], little_endian: bool) -> Vec<u8> {
    let mut data = bytes.to_vec();
    data.push(0x80);
    data.resize((data.len() + 8).div_ceil(64) * 64 - 8, 0);
    let bits = (bytes.len() as u64).wrapping_mul(8);
    data.extend(if little_endian {
        bits.to_le_bytes()
    } else {
        bits.to_be_bytes()
    });
    data
}

fn md5(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    const SHIFTS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in padded(bytes, true).chunks_exact(64) {
        let mut words = [0u32; 16];
        for (word, chunk) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_le_bytes(chunk.try_into().unwrap());
        }
        let [mut a, mut b, mut c, mut d] = state;
        for (i, k) in K.iter().enumerate() {
            let (f, index) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(*k)
                    .wrapping_add(words[index])
                    .rotate_left(SHIFTS[i / 16][i % 4]),
            );
            [a, b, c, d] = [d, next, b, c];
        }
        for (word, result) in state.iter_mut().zip([a, b, c, d]) {
            *word = word.wrapping_add(result);
        }
    }
    state
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    for block in padded(bytes, false).chunks_exact(64) {
        let mut words = [0u32; 64];
        for (word, chunk) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for i in 16..64 {
            let x = words[i - 15];
            let y = words[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[i] = words[i - 16]
                .wrapping_add(s0)
                .wrapping_add(words[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(K[i])
                .wrapping_add(words[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (word, result) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(result);
        }
    }
    state.iter().map(|w| format!("{w:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_hashes_match_standard_vectors() {
        assert_eq!(md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn combined_challenges_choose_sha256() {
        let header = r#"Basic realm="basic", Digest realm="r,1", nonce="a", algorithm=MD5, Digest realm="r,2", nonce="b", algorithm=SHA-256, qop="auth,auth-int""#;
        let auth = authorization([header].into_iter(), "example:example", "GET", "/", b"").unwrap();
        assert!(auth.contains("algorithm=SHA-256"));
        assert!(auth.contains(r#"realm="r,2""#));
    }

    #[test]
    fn digest_challenge_matches_rfc_2617_example() {
        let challenge = parse_challenge(r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#).unwrap();
        let header = challenge
            .respond(
                "Mufasa",
                "Circle Of Life",
                "GET",
                "/dir/index.html",
                b"",
                "0a4f113b",
            )
            .unwrap();
        assert!(header.contains(r#"response="6629fae49393a05397450978507c4ef1""#));
        assert!(header.contains("qop=auth, nc=00000001"));
    }
}
