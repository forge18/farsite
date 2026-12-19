//! Structured region extraction (Markdown, JSON, Table), page-hint ingestion
//! (JSON-LD + `<form toolname=...>`), and DevTools single-node inspection.

use crate::graph::SemanticGraph;
use serde::{Deserialize, Serialize};
use farsite_dom::{DomNodeId, SimDocument};
use farsite_layout::bounding_rect;
use farsite_proto::{ExtractFormat, Rect, RegionId, RegionKind, SnapshotRef};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SemanticError {
    #[error("unknown region '{0}'")]
    UnknownRegion(RegionId),
    #[error("ref resolution failed: {0}")]
    InvalidRef(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldHint {
    pub name: String,
    pub field_type: String,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormToolHint {
    pub toolname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub fields: Vec<FormFieldHint>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageHints {
    pub json_ld: Vec<serde_json::Value>,
    pub form_tools: Vec<FormToolHint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtractedContent {
    Markdown(String),
    Json(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DomInspection {
    pub r#ref: SnapshotRef,
    pub tag: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    pub attributes: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listeners: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub styles: Option<Vec<(String, String)>>,
}

/// Extract JSON-LD blocks and declarative `<form toolname=...>` hints from the page.
pub fn extract_page_hints(doc: &SimDocument) -> PageHints {
    let mut hints = PageHints::default();

    if let Ok(scripts) = doc.query_selector_all("script[type='application/ld+json']") {
        for sid in scripts {
            if let Some(node) = doc.get_node(sid)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(node.text_content().trim())
            {
                hints.json_ld.push(val);
            }
        }
    }

    if let Ok(forms) = doc.query_selector_all("form[toolname]") {
        for fid in forms {
            let Some(toolname) = doc.attr_value(fid, "toolname") else {
                continue;
            };
            let description = doc
                .attr_value(fid, "tooldescription")
                .map(ToString::to_string);
            let mut fields = Vec::new();
            if let Ok(inputs) = doc.base().query_selector_all_in(fid, "input, select, textarea") {
                for iid in inputs {
                    let Some(name) = doc.attr_value(iid, "name") else {
                        continue;
                    };
                    let field_type = doc
                        .attr_value(iid, "type")
                        .unwrap_or("text")
                        .to_string();
                    let required = doc.attr_value(iid, "required").is_some();
                    let label = doc
                        .semantic_role_and_name(iid)
                        .and_then(|(_, n)| n);
                    fields.push(FormFieldHint {
                        name: name.to_string(),
                        field_type,
                        required,
                        label,
                    });
                }
            }
            hints.form_tools.push(FormToolHint {
                toolname: toolname.to_string(),
                description,
                fields,
            });
        }
    }

    hints
}

/// Extract structured content from a semantic region in Markdown, JSON, or Table format.
pub fn extract_region(
    doc: &SimDocument,
    graph: &SemanticGraph,
    region: RegionId,
    format: ExtractFormat,
) -> Result<ExtractedContent, SemanticError> {
    let entry = graph
        .region_entry(region)
        .ok_or(SemanticError::UnknownRegion(region))?;
    let root = entry.node_id;

    match format {
        ExtractFormat::Table => Ok(ExtractedContent::Json(extract_table_json(doc, root))),
        ExtractFormat::Json => {
            if entry.summary.kind == RegionKind::Table {
                Ok(ExtractedContent::Json(extract_table_json(doc, root)))
            } else if entry.summary.kind == RegionKind::Form {
                Ok(ExtractedContent::Json(extract_form_json(doc, root)))
            } else {
                Ok(ExtractedContent::Json(serde_json::json!({
                    "region": entry.summary,
                    "text": collect_clean_text(doc, root),
                    "nodes": entry.nodes,
                })))
            }
        }
        ExtractFormat::Md => Ok(ExtractedContent::Markdown(extract_markdown(doc, root))),
    }
}

/// DevTools single-node inspector (`farsite dom <ref> [--styles|--html|--listeners]`).
pub fn inspect_dom_node(
    doc: &SimDocument,
    target: SnapshotRef,
    include_styles: bool,
    include_html: bool,
    include_listeners: bool,
) -> Result<DomInspection, SemanticError> {
    let node_id = doc
        .resolve_ref(target)
        .map_err(|e| SemanticError::InvalidRef(e.to_string()))?;
    let node = doc
        .get_node(node_id)
        .ok_or_else(|| SemanticError::InvalidRef(format!("missing node {target}")))?;
    let el = node
        .element_data()
        .ok_or_else(|| SemanticError::InvalidRef(format!("{target} is not an element")))?;

    let tag_str: &str = el.name.local.as_ref();
    let tag = tag_str.to_string();
    let (role, name) = doc
        .semantic_role_and_name(node_id)
        .unwrap_or_else(|| ("generic".into(), None));
    let attributes: Vec<(String, String)> = node
        .attrs()
        .unwrap_or(&[])
        .iter()
        .map(|a| {
            let k: &str = a.name.local.as_ref();
            (k.to_string(), a.value.clone())
        })
        .collect();

    let listeners = include_listeners.then(|| doc.listeners(node_id));
    let html = include_html.then(|| serialize_outer_html(doc, node_id));
    let styles = include_styles.then(|| {
        let mut props = Vec::new();
        for prop in [
            "display",
            "position",
            "visibility",
            "opacity",
            "z-index",
            "color",
            "background-color",
            "overflow-x",
            "overflow-y",
        ] {
            let val = doc.base().resolved_style_value(node_id, prop);
            if !val.is_empty() {
                props.push((prop.to_string(), val));
            }
        }
        props
    });

    Ok(DomInspection {
        r#ref: target,
        tag,
        role,
        name,
        rect: bounding_rect(doc, node_id),
        attributes,
        listeners,
        html,
        styles,
    })
}

fn extract_table_json(doc: &SimDocument, root: DomNodeId) -> serde_json::Value {
    let headers: Vec<String> = doc
        .base()
        .query_selector_all_in(root, "thead th")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| doc.get_node(id))
        .map(|n| collapse_ws(&n.text_content()))
        .collect();

    let rows: Vec<Vec<String>> = doc
        .base()
        .query_selector_all_in(root, "tbody tr")
        .unwrap_or_default()
        .into_iter()
        .map(|tr| {
            doc.base()
                .query_selector_all_in(tr, "td, th")
                .unwrap_or_default()
                .into_iter()
                .filter_map(|cid| doc.get_node(cid))
                .map(|n| collapse_ws(&n.text_content()))
                .collect()
        })
        .collect();

    serde_json::json!({
        "headers": headers,
        "rows": rows,
    })
}

fn extract_form_json(doc: &SimDocument, root: DomNodeId) -> serde_json::Value {
    let toolname = doc.attr_value(root, "toolname");
    let tooldescription = doc.attr_value(root, "tooldescription");
    let action = doc.attr_value(root, "action");
    let method = doc.attr_value(root, "method").unwrap_or("get");

    let fields: Vec<serde_json::Value> = doc
        .base()
        .query_selector_all_in(root, "input, select, textarea")
        .unwrap_or_default()
        .into_iter()
        .map(|id| {
            let (role, label) = doc
                .semantic_role_and_name(id)
                .unwrap_or_else(|| ("textbox".into(), None));
            serde_json::json!({
                "ref": doc.snapshot_ref(id),
                "name": doc.attr_value(id, "name"),
                "type": doc.attr_value(id, "type").unwrap_or("text"),
                "role": role,
                "label": label,
                "required": doc.attr_value(id, "required").is_some(),
            })
        })
        .collect();

    serde_json::json!({
        "toolname": toolname,
        "tooldescription": tooldescription,
        "action": action,
        "method": method,
        "fields": fields,
    })
}

fn extract_markdown(doc: &SimDocument, root: DomNodeId) -> String {
    let mut out = String::new();
    render_md_node(doc, root, &mut out);
    out.trim().to_string()
}

fn render_md_node(doc: &SimDocument, node_id: DomNodeId, out: &mut String) {
    let Some(node) = doc.get_node(node_id) else {
        return;
    };
    if let Some(el) = node.element_data() {
        let tag: &str = el.name.local.as_ref();
        if matches!(tag, "script" | "style" | "noscript" | "svg") {
            return;
        }
        match tag {
            "h1" => {
                out.push_str(&format!("# {}\n\n", collapse_ws(&node.text_content())));
                return;
            }
            "h2" => {
                out.push_str(&format!("## {}\n\n", collapse_ws(&node.text_content())));
                return;
            }
            "h3" => {
                out.push_str(&format!("### {}\n\n", collapse_ws(&node.text_content())));
                return;
            }
            "p" => {
                let t = collapse_ws(&node.text_content());
                if !t.is_empty() {
                    out.push_str(&format!("{t}\n\n"));
                }
                return;
            }
            "pre" => {
                out.push_str(&format!("```\n{}\n```\n\n", node.text_content().trim()));
                return;
            }
            "a" => {
                let text = collapse_ws(&node.text_content());
                let href = doc.attr_value(node_id, "href").unwrap_or("");
                if !text.is_empty() {
                    out.push_str(&format!("[{text}]({href}) "));
                }
                return;
            }
            "li" => {
                let t = collapse_ws(&node.text_content());
                if !t.is_empty() {
                    out.push_str(&format!("- {t}\n"));
                }
                return;
            }
            _ => {}
        }
    }

    for &child in &node.children {
        render_md_node(doc, child, out);
    }
}

fn collect_clean_text(doc: &SimDocument, root: DomNodeId) -> String {
    doc.get_node(root)
        .map(|n| collapse_ws(&n.text_content()))
        .unwrap_or_default()
}

fn serialize_outer_html(doc: &SimDocument, node_id: DomNodeId) -> String {
    let Some(node) = doc.get_node(node_id) else {
        return String::new();
    };
    let Some(el) = node.element_data() else {
        return node.text_content();
    };
    let tag: &str = el.name.local.as_ref();
    let mut s = format!("<{tag}");
    for attr in node.attrs().unwrap_or(&[]) {
        let k: &str = attr.name.local.as_ref();
        s.push_str(&format!(" {k}=\"{}\"", attr.value));
    }
    s.push('>');
    for &c in &node.children {
        s.push_str(&serialize_outer_html(doc, c));
    }
    s.push_str(&format!("</{tag}>"));
    s
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
