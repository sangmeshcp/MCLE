//! `{{name}}` and dotted paths. Block helpers and partials are refused rather than copied
//! through, so a test cannot pass on a template the cloud would render differently.

use crate::MailError;
use serde_json::Value;

const MAX_RENDERED: usize = 10 * 1024 * 1024;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// Calls `f` with each literal run and each `(path, raw)` placeholder.
fn scan(
    template: &str,
    mut f: impl FnMut(&str, Option<(&str, bool)>) -> Result<(), MailError>,
) -> Result<(), MailError> {
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        let raw = rest[open..].starts_with("{{{");
        let (skip, close) = if raw { (3, "}}}") } else { (2, "}}") };
        let inner = &rest[open + skip..];
        let end = inner
            .find(close)
            .ok_or_else(|| MailError::Invalid("unclosed `{{` in the template".into()))?;
        let path = inner[..end].trim();
        let plain = !path.is_empty()
            && path
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !plain {
            return Err(MailError::Invalid(format!(
                "unsupported template expression `{path}`: MCLE renders only names and dotted paths"
            )));
        }
        f(&rest[..open], Some((path, raw)))?;
        rest = &inner[end + close.len()..];
    }
    f(rest, None)
}

/// Whether the template uses only what MCLE can render.
pub fn check(template: &str) -> Result<(), MailError> {
    scan(template, |_, _| Ok(()))
}

pub fn render(template: &str, data: &Value, html: bool) -> Result<String, MailError> {
    let mut out = String::new();
    scan(template, |literal, placeholder| {
        out.push_str(literal);
        if let Some((path, raw)) = placeholder {
            let value = path
                .split('.')
                .try_fold(data, |v, key| match v {
                    Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
                    _ => v.get(key),
                })
                .filter(|v| !v.is_null())
                .ok_or_else(|| MailError::TemplateVariableMissing(path.to_string()))?;
            let text = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if html && !raw {
                out.push_str(&escape(&text));
            } else {
                out.push_str(&text);
            }
        }
        if out.len() > MAX_RENDERED {
            return Err(MailError::TooLarge {
                limit: MAX_RENDERED,
            });
        }
        Ok(())
    })?;
    Ok(out)
}
