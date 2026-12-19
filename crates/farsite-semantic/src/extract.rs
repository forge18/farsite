//! Structured region extraction from browser snapshots.

use crate::graph::SemanticGraph;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, ExtractFormat, IpcResponse, PageSnapshot, RegionId,
    RegionKind,
};
use serde_json::json;

pub fn extract_region(
    snap: &PageSnapshot,
    graph: &SemanticGraph,
    region: RegionId,
    format: ExtractFormat,
) -> IpcResponse {
    let Some(entry) = graph.region_entry(region) else {
        return IpcResponse::Error {
            diagnostic: ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("unknown region {region}"),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            },
        };
    };
    let root_id = entry.raw_node_id;
    let by_id: std::collections::HashMap<u64, _> = snap.nodes.iter().map(|n| (n.id, n)).collect();
    let root_text = by_id
        .get(&root_id)
        .map(|n| n.text.clone())
        .unwrap_or_default();

    match format {
        ExtractFormat::Md => IpcResponse::Text { content: root_text },
        ExtractFormat::Json | ExtractFormat::Table => {
            if entry.summary.kind == RegionKind::Table {
                let mut children: std::collections::HashMap<u64, Vec<u64>> =
                    std::collections::HashMap::new();
                for n in &snap.nodes {
                    if let Some(p) = n.parent_id {
                        children.entry(p).or_default().push(n.id);
                    }
                }
                let mut headers = Vec::new();
                let mut rows = Vec::new();
                let mut stack = vec![root_id];
                while let Some(id) = stack.pop() {
                    if let Some(n) = by_id.get(&id)
                        && n.tag == "tr"
                    {
                        let cells: Vec<String> = children
                            .get(&id)
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|cid| by_id.get(&cid))
                            .filter(|c| c.tag == "td" || c.tag == "th")
                            .map(|c| c.text.clone())
                            .collect();
                        let is_header = children.get(&id).is_some_and(|cs| {
                            cs.iter()
                                .all(|c| by_id.get(c).is_some_and(|x| x.tag == "th"))
                        });
                        if is_header && headers.is_empty() {
                            headers = cells;
                        } else if !cells.is_empty() {
                            rows.push(cells);
                        }
                        continue;
                    }
                    if let Some(cs) = children.get(&id) {
                        for &c in cs.iter().rev() {
                            stack.push(c);
                        }
                    }
                }
                IpcResponse::Json {
                    value: json!({ "headers": headers, "rows": rows }),
                }
            } else {
                IpcResponse::Json {
                    value: json!({
                        "region": entry.summary,
                        "text": root_text,
                        "nodes": entry.nodes,
                    }),
                }
            }
        }
    }
}
