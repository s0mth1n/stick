//! Detect tool calls written as prose or leaked protocol markup.
//! Ported from `backend/stick/leakguard.py` (originally from
//! senara-solutions/mika, `crates/mika-agent/src/agent.rs`).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

pub const LEAKED_MARKUP: &[&str] = &["<function=", "</tool_call>", "<tool_call>"];

fn prose_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\b(\w+)\s*\(\s*\{").unwrap())
}

pub fn prose_tool_call(text: &str, tool_names: &HashSet<&str>) -> Option<String> {
    if !text.contains('(') {
        return None;
    }
    for cap in prose_re().captures_iter(text) {
        let name = cap.get(1)?.as_str();
        if tool_names.contains(name) {
            return Some(name.to_string());
        }
    }
    None
}

pub fn leaked_markup(text: &str) -> Option<&'static str> {
    LEAKED_MARKUP
        .iter()
        .copied()
        .find(|frag| text.contains(frag))
        .or_else(|| crate::tooltokens::structured(text).then_some("<|tool_call|>"))
        .or_else(|| json_call(text).is_some().then_some("{\"name\": ..., \"arguments\": ...}"))
}

/// A reply that opens with a call as bare JSON, `{"name": "tool_search",
/// "arguments": {...}}`: small models write this instead of calling. On a free
/// model it went to him as the whole reply.
fn json_call(text: &str) -> Option<(String, Value)> {
    let body = text.trim_start();
    if !body.starts_with('{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_str(body).into_iter::<Value>();
    let call = stream.next()?.ok()?;
    let name = call.get("name")?.as_str()?.to_string();
    let args = match call.get("arguments").or_else(|| call.get("parameters"))? {
        Value::String(s) => serde_json::from_str(s).ok()?,
        other => other.clone(),
    };
    args.is_object().then_some((name, args))
}

pub fn looks_leaked(text: &str, tool_names: &HashSet<&str>) -> Option<String> {
    prose_tool_call(text, tool_names).or_else(|| leaked_markup(text).map(str::to_string))
}

/// A whole reply that is one call to an offered tool, written as text: small
/// models do this instead of calling it. Returns the name and the arguments as
/// JSON. A call inside a sentence, or to a tool not offered, is not one.
pub fn salvage(text: &str, offered: &HashSet<&str>) -> Option<(String, String)> {
    let mut body = text.trim();
    if let Some(inner) = body.strip_prefix("```") {
        let inner = inner.strip_suffix("```")?;
        body = inner.split_once('\n').map_or(inner, |(_, rest)| rest).trim();
    }
    let (name, args) = if body.starts_with('{') {
        json_call(body)?
    } else if let Some(inner) = body.strip_prefix("<tool_call>").and_then(|b| b.strip_suffix("</tool_call>")) {
        let call: Value = serde_json::from_str(inner.trim()).ok()?;
        let name = call.get("name")?.as_str()?.to_string();
        let args = match call.get("arguments")? {
            Value::String(s) => serde_json::from_str(s).ok()?,
            other => other.clone(),
        };
        (name, args)
    } else if let Some(inner) = body.strip_prefix("<function=").and_then(|b| b.strip_suffix("</function>")) {
        let (name, args) = inner.split_once('>')?;
        (name.trim().to_string(), serde_json::from_str(args.trim()).ok()?)
    } else {
        let (name, rest) = body.split_once('(')?;
        let inner = rest.strip_suffix(')')?.trim();
        let args = if inner.starts_with('{') {
            serde_json::from_str(inner).ok()?
        } else {
            Value::Object(keyword_args(inner)?)
        };
        (name.trim().to_string(), args)
    };
    (offered.contains(name.as_str()) && args.is_object()).then(|| (name, args.to_string()))
}

/// `text="Buy milk", minutes=5` into an object; `None` for anything else.
fn keyword_args(text: &str) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=')?;
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
        let (value, tail) = if let Some(quote) = quote {
            let mut value = String::new();
            let mut escaped = false;
            let mut end = None;
            for (i, c) in after.char_indices().skip(1) {
                if escaped {
                    value.push(match c {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == quote {
                    end = Some(i + 1);
                    break;
                } else {
                    value.push(c);
                }
            }
            (Value::String(value), &after[end?..])
        } else {
            let end = after.find(',').unwrap_or(after.len());
            let word = after[..end].trim();
            let value = match word {
                "True" => Value::Bool(true),
                "False" => Value::Bool(false),
                "None" => Value::Null,
                other => serde_json::from_str(other).ok()?,
            };
            (value, &after[end..])
        };
        out.insert(key.to_string(), value);
        let tail = tail.trim_start();
        rest = match tail.strip_prefix(',') {
            Some(next) => next.trim_start(),
            None if tail.is_empty() => "",
            None => return None,
        };
    }
    Some(out)
}

pub fn correction(what: &str) -> String {
    format!(
        "[Your reply contained a tool call written as text ({what}). Do not write tool calls as text - use the tool calling mechanism you were given. Answer the question in words, or call the tool properly.]"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_structured_tool_tokens_but_not_bare_quotation() {
        let names = HashSet::new();
        assert!(looks_leaked("<|tool_call|>x<|tool_call_close|>", &names).is_some());
        assert!(looks_leaked("about <|tool_call|> in docs", &names).is_none());
    }

    #[test]
    fn a_whole_call_written_as_text_is_read_back() {
        let offered = HashSet::from(["set_reminder"]);
        for text in [
            r#"set_reminder(text="Buy milk, eggs", minutes=5)"#,
            r#"set_reminder({"text": "Buy milk, eggs", "minutes": 5})"#,
            r#"<tool_call>{"name": "set_reminder", "arguments": {"text": "Buy milk, eggs", "minutes": 5}}</tool_call>"#,
            r#"<function=set_reminder>{"text": "Buy milk, eggs", "minutes": 5}</function>"#,
            "```python\nset_reminder(text='Buy milk, eggs', minutes=5)\n```",
        ] {
            let (name, args) = salvage(text, &offered).expect(text);
            assert_eq!(name, "set_reminder");
            let args: Value = serde_json::from_str(&args).unwrap();
            assert_eq!(args["text"], "Buy milk, eggs", "{text}");
            assert_eq!(args["minutes"], 5, "{text}");
        }
        for text in [
            "I would call set_reminder(text=\"x\") for that.",
            "delete_all(confirm=True)",
            "set_reminder(\"Buy milk\")",
            "set_reminder(text=buy)",
            "set_reminder(text=\"a\") and more (b)",
        ] {
            assert!(salvage(text, &offered).is_none(), "{text}");
        }
    }

    /// Seen on a free model on GitHub: the whole reply to "Open
    /// https://example.com in the browser and tell me the page's heading" was
    /// `{"name": "tool_search", "arguments": {"query": "make a spreadsheet"}}`.
    #[test]
    fn a_call_written_as_bare_json_is_caught_and_read_back() {
        let said = "{\"name\": \"tool_search\", \"arguments\": {\"query\": \"make a spreadsheet\"}}\n\nSources:\n- https://example.com";
        assert!(leaked_markup(said).is_some());
        let offered: HashSet<&str> = ["tool_search"].into_iter().collect();
        let (name, args) = salvage(said, &offered).unwrap();
        assert_eq!(name, "tool_search");
        assert_eq!(serde_json::from_str::<Value>(&args).unwrap()["query"], "make a spreadsheet");
        assert!(salvage(said, &HashSet::new()).is_none(), "a tool not offered is not called");
        for plain in ["{name} is a placeholder", "The page says {\"a\": 1} at the top.", "Here is the heading."] {
            assert!(leaked_markup(plain).is_none(), "{plain}");
        }
    }
}
