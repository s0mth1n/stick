//! Minimal read/write access to `<data_dir>/messaging.json` (mode 0600),
//! matching the WhatsApp entry stored by `backend/stick/messaging.py`.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const FILE_NAME: &str = "messaging.json";

pub fn load_whatsapp_fields(data_dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(data_dir.join(FILE_NAME)) else {
        return out;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };
    let Some(fields) = root
        .get("whatsapp")
        .and_then(Value::as_object)
        .and_then(|wa| wa.get("fields"))
        .and_then(Value::as_object)
    else {
        return out;
    };
    for (k, v) in fields {
        if let Some(s) = v.as_str() {
            out.insert(k.clone(), s.to_string());
        }
    }
    out
}

