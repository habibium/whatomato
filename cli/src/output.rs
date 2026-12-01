use serde_json::{Map, Value};

use crate::{api::ToolReply, failure::Failure};

#[derive(Debug)]
pub struct Shown {
    pub stdout: String,
    pub approval: Option<String>,
}

/// Text on a terminal, JSON when asked or when stdout is a pipe.
pub fn show(reply: &ToolReply, json: bool) -> Result<Shown, Failure> {
    if reply.is_error {
        let text = reply.text.trim();
        let text = if text.is_empty() {
            "The server refused the command."
        } else {
            text
        };
        return Err(Failure::Message(text.to_owned()));
    }
    let Some(value) = reply.structured.as_ref() else {
        return Ok(Shown {
            stdout: reply.text.clone(),
            approval: None,
        });
    };
    let approval = approval_url(value).map(str::to_owned);
    let stdout = if json {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    } else {
        render(value)
    };
    Ok(Shown { stdout, approval })
}

pub fn approval_url(value: &Value) -> Option<&str> {
    if value.get("outcome")?.as_str()? != "waiting_for_approval" {
        return None;
    }
    value.get("approval_url").and_then(Value::as_str)
}

fn render(value: &Value) -> String {
    let Value::Object(object) = value else {
        return value.to_string();
    };
    let mut lines = Vec::new();
    let mut scalars = Map::new();
    for (key, item) in object {
        match item {
            Value::Array(rows) if rows.iter().all(Value::is_object) && !rows.is_empty() => {
                if !lines.is_empty() {
                    lines.push(String::new());
                }
                lines.push(table(key, rows));
            }
            Value::Array(items) if items.iter().all(Value::is_string) => {
                let text = items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" | ");
                scalars.insert(key.clone(), Value::String(text));
            }
            Value::Object(nested) => {
                for (child, inner) in nested {
                    if !inner.is_object() && !inner.is_array() {
                        scalars.insert(format!("{key}.{child}"), inner.clone());
                    }
                }
            }
            _ => {
                scalars.insert(key.clone(), item.clone());
            }
        }
    }
    if !scalars.is_empty() && !lines.is_empty() {
        lines.push(String::new());
    }
    if !scalars.is_empty() {
        lines.push(pairs(&scalars));
    }
    if lines.is_empty() {
        value.to_string()
    } else {
        lines.join("\n")
    }
}

fn pairs(object: &Map<String, Value>) -> String {
    let width = object.keys().map(String::len).max().unwrap_or(0);
    object
        .iter()
        .map(|(key, value)| format!("{key:<width$}  {}", cell(value)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn table(title: &str, rows: &[Value]) -> String {
    let mut columns = Vec::new();
    for row in rows {
        let Value::Object(object) = row else { continue };
        for key in object.keys() {
            if !columns.contains(key) {
                columns.push(key.clone());
            }
        }
    }
    let mut cells = Vec::new();
    for row in rows {
        let Value::Object(object) = row else { continue };
        cells.push(
            columns
                .iter()
                .map(|column| cell(object.get(column).unwrap_or(&Value::Null)))
                .collect::<Vec<_>>(),
        );
    }
    let widths = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            cells
                .iter()
                .map(|row| row.get(index).map_or(0, String::len))
                .max()
                .unwrap_or(0)
                .max(column.len())
        })
        .collect::<Vec<_>>();
    let mut lines = vec![title.to_owned()];
    lines.push(join_row(&columns, &widths));
    lines.push(
        widths
            .iter()
            .map(|width| "-".repeat(*width))
            .collect::<Vec<_>>()
            .join("  "),
    );
    for row in cells {
        lines.push(join_row(&row, &widths));
    }
    lines.join("\n")
}

fn join_row(cells: &[String], widths: &[usize]) -> String {
    cells
        .iter()
        .zip(widths)
        .map(|(cell, width)| format!("{cell:<width$}"))
        .collect::<Vec<_>>()
        .join("  ")
}

fn cell(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "yes".to_owned(),
        Value::Bool(false) => "no".to_owned(),
        other => other.to_string(),
    };
    let mut chars = text.chars();
    let clipped = chars.by_ref().take(48).collect::<String>();
    if chars.next().is_some() {
        format!("{clipped}…")
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_list_is_a_table_and_json_stays_json() {
        let reply = ToolReply {
            is_error: false,
            text: String::new(),
            structured: Some(json!({
                "chats": [
                    {"name": "Ada", "recipient": "8801711111111"},
                    {"name": "Book group", "recipient": "120363"}
                ],
                "has_more": false
            })),
            pieces: Vec::new(),
        };
        let text = show(&reply, false).unwrap();
        assert!(text.stdout.contains("Ada"));
        assert!(text.stdout.contains("has_more"));
        assert!(text.approval.is_none());
        let json = show(&reply, true).unwrap();
        assert!(json.stdout.starts_with('{'));
    }

    #[test]
    fn waiting_for_approval_keeps_the_url() {
        let reply = ToolReply {
            is_error: false,
            text: String::new(),
            structured: Some(json!({
                "outcome": "waiting_for_approval",
                "approval_url": "https://whatomato.example/approvals/1",
                "message": "Ask the owner."
            })),
            pieces: Vec::new(),
        };
        let shown = show(&reply, true).unwrap();
        assert_eq!(
            shown.approval.as_deref(),
            Some("https://whatomato.example/approvals/1")
        );
    }

    #[test]
    fn a_tool_error_is_a_message() {
        let reply = ToolReply {
            is_error: true,
            text: "This connection can't send there.".to_owned(),
            structured: None,
            pieces: Vec::new(),
        };
        let error = show(&reply, false).unwrap_err();
        assert_eq!(
            error,
            Failure::Message("This connection can't send there.".to_owned())
        );
        assert_eq!(error.code(), 1);
    }
}
