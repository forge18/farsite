//! Offline cassette data and GraphQL request signatures.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cassette {
    pub version: u32,
    pub entries: Vec<CassetteEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CassetteEntry {
    pub method: String,
    pub url: String,
    pub graphql_op: Option<String>,
    pub graphql_vars_canonical: Option<String>,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub request_headers: Vec<(String, String)>,
    pub body_base64: String,
    pub mime_type: Option<String>,
}

pub fn extract_graphql_signature(body: Option<&str>) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(body?).ok()?;
    let query = value.get("query")?.as_str()?;
    let name = value
        .get("operationName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| operation_name(query))
        .unwrap_or_else(|| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            query.hash(&mut hasher);
            format!("anonymous-{:x}", hasher.finish())
        });
    let vars = value
        .get("variables")
        .map(canonical_json)
        .unwrap_or_else(|| "null".into());
    Some((name, vars))
}

fn operation_name(query: &str) -> Option<String> {
    let mut words = query.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    while let Some(word) = words.next() {
        if matches!(word, "query" | "mutation" | "subscription") {
            return words.find(|s| !s.is_empty()).map(str::to_owned);
        }
    }
    None
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> = map.iter().collect();
            format!(
                "{{{}}}",
                sorted
                    .iter()
                    .map(|(k, v)| format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json(v)
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
    }
}

pub fn scrub_cassette_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            ![
                "authorization",
                "proxy-authorization",
                "cookie",
                "set-cookie",
                "x-api-key",
            ]
            .contains(&name.to_ascii_lowercase().as_str())
        })
        .cloned()
        .collect()
}

impl Cassette {
    pub fn to_mock_rules(&self) -> Vec<crate::MockRule> {
        self.entries
            .iter()
            .map(|entry| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&entry.body_base64)
                    .unwrap_or_default();
                let mut rule = crate::MockRule::new(
                    &entry.url,
                    entry.status,
                    entry
                        .mime_type
                        .as_deref()
                        .unwrap_or("application/octet-stream"),
                    bytes,
                );
                rule.method = Some(entry.method.clone());
                rule.extra_headers = entry.headers.clone();
                rule.graphql_operation.clone_from(&entry.graphql_op);
                rule.graphql_variables
                    .clone_from(&entry.graphql_vars_canonical);
                rule
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RouteInterceptor;
    use farsite_proto::InterceptAction;

    fn graphql_rule(op: &str) -> crate::MockRule {
        let mut rule = crate::MockRule::new("http://localhost/graphql", 200, "application/json", op.as_bytes().to_vec());
        rule.method = Some("POST".into());
        rule.graphql_operation = Some(op.into());
        rule
    }

    #[test]
    fn graphql_signature_uses_explicit_and_query_operation_names() {
        assert_eq!(
            extract_graphql_signature(Some(
                r#"{"query":"query Ignored { x }","operationName":"GetUser"}"#
            ))
            .unwrap()
            .0,
            "GetUser"
        );
        assert_eq!(
            extract_graphql_signature(Some(r#"{"query":"query GetUser { x }"}"#))
                .unwrap()
                .0,
            "GetUser"
        );
    }

    #[test]
    fn variables_are_canonical_and_sensitive_headers_are_removed() {
        let a = extract_graphql_signature(Some(
            r#"{"query":"query Q { x }","variables":{"b":2,"a":1}}"#,
        ))
        .unwrap();
        let b = extract_graphql_signature(Some(
            r#"{"query":"query Q { x }","variables":{"a":1,"b":2}}"#,
        ))
        .unwrap();
        assert_eq!(a.1, b.1);
        let headers = vec![
            ("Authorization".into(), "a".into()),
            ("cookie".into(), "b".into()),
            ("set-cookie".into(), "c".into()),
            ("x-api-key".into(), "d".into()),
            ("accept".into(), "json".into()),
        ];
        assert_eq!(
            scrub_cassette_headers(&headers),
            vec![("accept".into(), "json".into())]
        );
    }

    #[test]
    fn graphql_routes_match_operations_on_the_same_url_and_track_strict_misses() {
        let mut routes = RouteInterceptor::from_rules(["GetUser", "GetTeam"].into_iter().map(graphql_rule).collect());
        routes.strict_unmatched_abort = true;
        for op in ["GetUser", "GetTeam"] {
            let body = serde_json::json!({"query":format!("query {op} {{ x }}")}).to_string();
            assert_eq!(routes.match_request_with_body("POST", "http://localhost/graphql", Some(body.as_bytes())).unwrap().body, op.as_bytes());
        }
        let miss = routes.match_request_with_body("POST", "http://localhost/graphql", Some(br#"{"query":"query Other { x }"}"#)).unwrap();
        assert_eq!(miss.action, InterceptAction::Abort);
        assert_eq!(
            routes.unmatched_requests(),
            &["POST http://localhost/graphql"]
        );
        routes.clear();
        assert!(routes.unmatched_requests().is_empty());
    }
}
