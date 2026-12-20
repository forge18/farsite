//! Compact, owner-only tabular exports shared by `collect` and `extract`.
use farsite_proto::{ActionDiagnostic, DiagnosticCode, ExportFormat};
use serde_json::{Value, json};
use std::path::Path;

pub fn infer_export_format(path: &str, explicit: Option<ExportFormat>) -> ExportFormat {
    match explicit.unwrap_or_default() {
        ExportFormat::Auto => match Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "csv" => ExportFormat::Csv, "json" => ExportFormat::Json,
            "jsonl" | "ndjson" => ExportFormat::Jsonl, _ => ExportFormat::Jsonl,
        },
        format => format,
    }
}

pub fn serialize_rows(rows: &[Value], format: ExportFormat) -> Result<String, String> {
    match format {
        ExportFormat::Auto | ExportFormat::Jsonl => Ok(rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + if rows.is_empty() { "" } else { "\n" }),
        ExportFormat::Json => serde_json::to_string_pretty(rows).map_err(|e| e.to_string()),
        ExportFormat::Csv => {
            let mut columns = Vec::<String>::new();
            for row in rows { if let Some(obj) = row.as_object() { for key in obj.keys() { if !columns.contains(key) { columns.push(key.clone()); } } } }
            if columns.is_empty() && !rows.is_empty() { columns.push("value".into()); }
            let mut out = csv_line(&columns.iter().map(|s| s.as_str()).collect::<Vec<_>>());
            for row in rows {
                let cells: Vec<String> = if columns == ["value"] && !row.is_object() { vec![csv_value(row)] }
                    else { columns.iter().map(|k| row.get(k).map(csv_value).unwrap_or_default()).collect() };
                out.push_str(&csv_line(&cells.iter().map(String::as_str).collect::<Vec<_>>()));
            }
            Ok(out)
        }
    }
}
fn csv_value(v: &Value) -> String { v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()) }
fn csv_line(cells: &[&str]) -> String { let mut out = cells.iter().map(|s| { if s.contains([',','"','\r','\n']) { format!("\"{}\"", s.replace('"',"\"\"")) } else { (*s).to_owned() } }).collect::<Vec<_>>().join(","); out.push_str("\r\n"); out }

pub fn validate_rows_against_schema(rows: &[Value], schema_json: &str) -> Result<(usize, Vec<String>), String> {
    let schema: Value = serde_json::from_str(schema_json).map_err(|e| format!("invalid schema JSON: {e}"))?;
    let required = schema.get("required").and_then(Value::as_array).cloned().unwrap_or_default();
    let props = schema.get("properties").and_then(Value::as_object);
    let mut errors = Vec::new();
    let mut invalid = 0;
    for (i,row) in rows.iter().enumerate() {
        let mut issues = Vec::new();
        for key in &required { if let Some(k)=key.as_str() && row.get(k).is_none() { issues.push(format!("missing {k}")); } }
        if let (Some(obj),Some(props))=(row.as_object(),props) { for (key,rule) in props { if let (Some(value),Some(kind))=(obj.get(key),rule.get("type").and_then(Value::as_str)) && !schema_type(value,kind) { issues.push(format!("{key} must be {kind}")); } } }
        if !issues.is_empty() { invalid += 1; if errors.len()<5 { errors.push(format!("row {}: {}",i+1,issues.join(", "))); } }
    }
    Ok((invalid, errors))
}
fn schema_type(v:&Value,t:&str)->bool { match t { "string"=>v.is_string(),"number"=>v.is_number(),"integer"=>v.as_i64().is_some()||v.as_u64().is_some(),"boolean"=>v.is_boolean(),"array"=>v.is_array(),"object"=>v.is_object(),_=>true } }
pub fn write_rows_export(path:&str, rows:&[Value], format:ExportFormat, schema:Option<&str>)->Result<Value,ActionDiagnostic>{
    let invalid=match schema { Some(s)=>validate_rows_against_schema(rows,s).map_err(|e|diag(DiagnosticCode::InvalidQuery,e))?.0,None=>0 };
    let text=serialize_rows(rows,format).map_err(|e|diag(DiagnosticCode::InvalidQuery,e))?;
    let normalized=farsite_proto::normalize_os_path(path); let file=Path::new(&normalized);
    if let Some(parent)=file.parent() { std::fs::create_dir_all(parent).map_err(|e|diag(DiagnosticCode::InvalidQuery,format!("create export directory: {e}")))?; }
    crate::crypto::write_owner_only_file(file,text.as_bytes(),false).map_err(|e|diag(DiagnosticCode::InvalidQuery,format!("write export: {e}")))?;
    let kind=match format { ExportFormat::Csv=>"csv",ExportFormat::Json=>"json",_=>"jsonl" };
    Ok(json!({"path":farsite_proto::format_display_path(&normalized),"format":kind,"rows":rows.len(),"bytes":text.len(),"schema_valid":invalid==0,"invalid_rows":invalid,"sample":rows.iter().take(3).collect::<Vec<_>>() }))
}
fn diag(code:DiagnosticCode,message:String)->ActionDiagnostic { ActionDiagnostic{code,message,target:None,blocking_ref:None,suggested_ref:None} }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_formats_escape_validate_and_write_private_samples() {
        assert_eq!(infer_export_format("rows.csv", None), ExportFormat::Csv);
        assert_eq!(infer_export_format("rows.ndjson", None), ExportFormat::Jsonl);
        assert_eq!(infer_export_format("rows.csv", Some(ExportFormat::Json)), ExportFormat::Json);
        let escaped = serialize_rows(&[json!({"text":"a,\"b\nc"})], ExportFormat::Csv).unwrap();
        assert_eq!(escaped, "text\r\n\"a,\"\"b\nc\"\r\n");
        let rows = vec![json!({"name":"one"}), json!({"name":"two"}), json!({"name":"three"}), json!({"name":"four"})];
        let jsonl = serialize_rows(&rows[..2], ExportFormat::Jsonl).unwrap();
        assert_eq!(jsonl.lines().count(), 2);
        let schema = r#"{"required":["name"],"properties":{"name":{"type":"string"}}}"#;
        assert_eq!(validate_rows_against_schema(&rows, schema).unwrap().0, 0);
        assert_eq!(validate_rows_against_schema(&[json!({"name":3})], schema).unwrap().0, 1);
        let sandbox = farsite_testkit::TestSandbox::new("rows-export");
        let path = sandbox.path().join("rows.json").to_string_lossy().into_owned();
        let summary = write_rows_export(&path, &rows, ExportFormat::Json, Some(schema)).unwrap();
        assert_eq!(summary["sample"].as_array().unwrap().len(), 3);
        assert_eq!(summary["rows"], 4);
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
