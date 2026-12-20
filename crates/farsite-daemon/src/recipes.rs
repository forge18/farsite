//! Render validated recipe data as standalone command-line or Playwright scripts.

use farsite_proto::Recipe;

/// Render a recipe as a shell script that uses the farsite CLI.
pub fn render_recipe_shell(recipe: &Recipe) -> String {
    let mut out = String::from("#!/usr/bin/env bash\nset -euo pipefail\nSESSION=\"${FARSITE_SESSION:-recipe}\"\n\n");
    out.push_str(&format!("farsite --session \"$SESSION\" open {}\n", shell_arg(&recipe.origin)));
    for step in &recipe.steps {
        if let Some(text) = step.action.strip_prefix("expect-text:").or_else(|| step.action.strip_prefix("assert-text:")) {
            out.push_str(&format!("farsite --session \"$SESSION\" assert text {}\n", shell_arg(text)));
        } else if matches!(step.action.as_str(), "click" | "type" | "type-clear" | "select" | "select-multiple") || step.action.starts_with("press:") {
            let target = format!("$(farsite --session \"$SESSION\" --json find --strict --role {} --name {} | sed -n {})",
                shell_arg(&step.target.role), shell_arg(step.target.name.as_deref().unwrap_or("")),
                shell_arg("s/^[[:space:]]*\"ref\":[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p"));
            let action = if step.action.starts_with("press:") { "press" } else { match step.action.as_str() { "type-clear" => "type", "select-multiple" => "select", other => other } };
            let value = step.param_slot.as_deref().map(|slot| format!("{{{{{slot}}}}}"))
                .or_else(|| step.action.strip_prefix("press:").map(str::to_owned)).unwrap_or_default();
            let value_arg = if value.is_empty() { String::new() } else { format!(" {}", shell_arg(&value)) };
            out.push_str(&format!("target={target}\nfarsite --session \"$SESSION\" act \"$target\" {action}{}{}\n",
                if step.action == "type-clear" { " --clear" } else { "" }, value_arg));
        }
        if let Some(pattern) = &step.expected_url_pattern {
            out.push_str(&format!("farsite --session \"$SESSION\" assert url {}\n", shell_arg(pattern)));
        }
    }
    out
}

/// Render a recipe as a standalone TypeScript Playwright test.
pub fn render_recipe_playwright(recipe: &Recipe) -> String {
    let mut out = format!("import {{ test, expect }} from '@playwright/test';\n\ntest('replay recipe', async ({{ page }}) => {{\n  await page.goto({});\n", js_expr(&recipe.origin));
    for step in &recipe.steps {
        let locator = if step.target.role.is_empty() {
            format!("page.getByText({}, {{ exact: true }})", js_expr(step.target.name.as_deref().unwrap_or("")))
        } else {
            format!("page.getByRole({}, {{ name: {}, exact: true }})", js_expr(&step.target.role), js_expr(step.target.name.as_deref().unwrap_or("")))
        };
        let value = step.param_slot.as_deref().map(|slot| js_expr(&format!("{{{{{slot}}}}}"))).unwrap_or_else(|| "''".into());
        match step.action.as_str() {
            "click" => out.push_str(&format!("  await {locator}.click();\n")),
            "type" | "type-clear" => out.push_str(&format!("  await {locator}.fill({});\n", value)),
            "select" => out.push_str(&format!("  await {locator}.selectOption({});\n", value)),
            "select-multiple" => out.push_str(&format!("  await {locator}.selectOption([{}]);\n", value)),
            action if action.starts_with("press:") => out.push_str(&format!("  await {locator}.press({});\n", js_expr(action.strip_prefix("press:").unwrap_or("Enter")))),
            action if action.starts_with("expect-text:") || action.starts_with("assert-text:") => {
                let text = action.split_once(':').map(|(_, text)| text).unwrap_or_default();
                out.push_str(&format!("  await expect(page.getByText({}, {{ exact: true }})).toBeVisible();\n", js_expr(text)));
            }
            _ => {}
        }
        if let Some(pattern) = &step.expected_url_pattern {
            out.push_str(&format!("  await expect(page).toHaveURL({});\n", js_expr(pattern)));
        }
    }
    out.push_str("});\n");
    out
}

fn shell_arg(value: &str) -> String {
    if !value.contains("{{") { return format!("'{}'", value.replace('\'', "'\\''")); }
    value_to_shell(value)
}

fn value_to_shell(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("{{") {
        out.push_str(&format!("'{}'", rest[..start].replace('\'', "'\\''")));
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { out.push_str(&format!("'{}'", rest[start..].replace('\'', "'\\''"))); return out; };
        let name = env_name(&after[..end]);
        out.push_str(&format!("${{{name}:?missing {name}}}"));
        rest = &after[end + 2..];
    }
    out.push_str(&format!("'{}'", rest.replace('\'', "'\\''")));
    out
}

fn env_name(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() { out.insert(0, '_'); }
    out
}

fn js_expr(value: &str) -> String {
    let mut parts = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("{{") {
        if start > 0 { parts.push(serde_json::to_string(&rest[..start]).unwrap()); }
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { parts.push(serde_json::to_string(&rest[start..]).unwrap()); return parts.join(" + "); };
        parts.push(format!("(process.env.{} ?? '')", env_name(&after[..end])));
        rest = &after[end + 2..];
    }
    if !rest.is_empty() || parts.is_empty() { parts.push(serde_json::to_string(rest).unwrap()); }
    parts.join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{RecipeStep, TargetFingerprint, RegionKind};
    fn recipe(action: &str, slot: Option<&str>, name: &str) -> Recipe {
        Recipe { version: 1, origin: "https://example.test/".into(), route_template: "/".into(), steps: vec![RecipeStep { target: TargetFingerprint { region_kind: RegionKind::Form, role: "button".into(), name: Some(name.into()) }, action: action.into(), param_slot: slot.map(str::to_owned), expected_url_pattern: Some("**/done".into()) }] }
    }

    #[test]
    fn shell_escapes_literals_and_requires_template_variables() {
        let out = render_recipe_shell(&recipe("type", Some("input_1"), "$(rm -rf /) 'quote'"));
        assert!(out.contains("'$(rm -rf /) '\\''quote'\\'''"));
        assert!(out.contains("${INPUT_1:?missing INPUT_1}"));
        assert!(out.contains("farsite --session \"$SESSION\" assert url '**/done'"));
    }

    #[test]
    fn playwright_escapes_literals_and_interpolates_environment() {
        let out = render_recipe_playwright(&recipe("type", Some("input_1"), "line\n'quote' \"slash\\"));
        assert!(out.contains("process.env.INPUT_1 ?? ''"));
        assert!(out.contains("line\\n'quote' \\\"slash\\\\"));
        assert!(out.contains("await expect(page).toHaveURL(\"**/done\")"));
    }
}
