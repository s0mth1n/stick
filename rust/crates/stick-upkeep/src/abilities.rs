//! What each configured model can do, read from the same public catalogue the
//! prices come from (`https://models.dev/api.json`): how much it can read at
//! once, how long it may answer, whether it sees pictures and whether it can
//! call tools. A value the owner wrote in the config always wins; the
//! catalogue only fills what was left out. Hermes reads models.dev the same
//! way (idea only, no code taken).

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use stick_core::config::ProviderConfig;

pub const CACHE_NAME: &str = "model-abilities.json";

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Abilities {
    pub context: Option<usize>,
    pub output: Option<usize>,
    pub vision: Option<bool>,
    pub tools: Option<bool>,
}

impl Abilities {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

pub type Catalog = HashMap<String, HashMap<String, Abilities>>;

fn count(v: Option<&Value>) -> Option<usize> {
    let n = v?.as_f64()?;
    (n >= 1.0 && n < 1e9).then_some(n as usize)
}

/// Parse models.dev `api.json`: `provider -> { models: { id -> { limit, modalities, tool_call } } }`.
pub fn parse(payload: &Value) -> Catalog {
    let mut out: Catalog = HashMap::new();
    let Some(obj) = payload.as_object() else { return out };
    for (prov, entry) in obj {
        let Some(models) = entry.get("models").and_then(Value::as_object) else { continue };
        for (id, m) in models {
            let limit = m.get("limit");
            let vision = m
                .get("modalities")
                .and_then(|x| x.get("input"))
                .and_then(Value::as_array)
                .map(|inputs| inputs.iter().any(|i| i.as_str() == Some("image")));
            let a = Abilities {
                context: count(limit.and_then(|l| l.get("context"))),
                output: count(limit.and_then(|l| l.get("output"))),
                vision,
                tools: m.get("tool_call").and_then(Value::as_bool),
            };
            if !a.is_empty() {
                out.entry(prov.clone()).or_default().insert(id.clone(), a);
            }
        }
    }
    out
}

/// The catalogue's name for where a model is served, from its address.
fn host_key(base_url: &str) -> Option<&'static str> {
    let host = base_url.split("://").nth(1).unwrap_or(base_url).split('/').next().unwrap_or("");
    [
        ("openrouter.ai", "openrouter"),
        ("anthropic.com", "anthropic"),
        ("nvidia.com", "nvidia"),
        ("groq.com", "groq"),
        ("openai.com", "openai"),
        ("mistral.ai", "mistral"),
        ("deepseek.com", "deepseek"),
        ("googleapis.com", "google"),
        ("together.xyz", "togetherai"),
        ("fireworks.ai", "fireworks-ai"),
        ("cerebras.ai", "cerebras"),
        ("z.ai", "zai"),
    ]
    .into_iter()
    .find(|(end, _)| host == *end || host.ends_with(&format!(".{end}")))
    .map(|(_, key)| key)
}

/// Where the catalogue knows this provider's model, by its name, by the
/// address it is served from, then anywhere the same model id is listed.
pub fn lookup(cat: &Catalog, p: &ProviderConfig) -> Abilities {
    let cands = crate::pricing::candidates(&p.model);
    let mut keys: Vec<String> = vec![p.name.clone()];
    if let Some(k) = host_key(&p.base_url) {
        keys.push(k.to_string());
    }
    for key in &keys {
        if let Some(models) = cat.get(key) {
            for c in &cands {
                if let Some(a) = models.get(c) {
                    return *a;
                }
            }
        }
    }
    // the same model under another host's name: only the exact id
    let mut hosts: Vec<&String> = cat.keys().collect();
    hosts.sort();
    for h in hosts {
        if let Some(a) = cat[h].get(&p.model) {
            return *a;
        }
    }
    Abilities::default()
}

/// Fills what the config left out. Returns one line per change, for the log.
pub fn fill(providers: &mut [ProviderConfig], cat: &Catalog) -> Vec<String> {
    let mut said = Vec::new();
    for p in providers.iter_mut() {
        let a = lookup(cat, p);
        if p.context == 0 {
            if let Some(c) = a.context {
                p.context = c;
                said.push(format!("{}: reads {c} tokens at once", p.name));
            }
        }
        if !p.vision && a.vision == Some(true) {
            p.vision = true;
            said.push(format!("{}: sees pictures", p.name));
        }
    }
    said
}

pub fn save(data_dir: &Path, cat: &Catalog, now: f64) {
    let mut provs = Map::new();
    for (prov, models) in cat {
        let mut m = Map::new();
        for (id, a) in models {
            m.insert(
                id.clone(),
                json!({"context": a.context, "output": a.output, "vision": a.vision, "tools": a.tools}),
            );
        }
        provs.insert(prov.clone(), Value::Object(m));
    }
    let blob = json!({"fetched_at": now, "catalog": provs});
    let _ = stick_core::atomicwrite::atomic_write_text(&data_dir.join(CACHE_NAME), &blob.to_string());
}

/// What the last fetch saved. Abilities change rarely, so an old copy is kept.
pub fn load(data_dir: &Path) -> Catalog {
    let Ok(raw) = fs::read_to_string(data_dir.join(CACHE_NAME)) else { return Catalog::new() };
    let Ok(blob) = serde_json::from_str::<Value>(&raw) else { return Catalog::new() };
    let mut out: Catalog = HashMap::new();
    for (prov, models) in blob.get("catalog").and_then(Value::as_object).into_iter().flatten() {
        for (id, a) in models.as_object().into_iter().flatten() {
            let ab = Abilities {
                context: count(a.get("context")),
                output: count(a.get("output")),
                vision: a.get("vision").and_then(Value::as_bool),
                tools: a.get("tools").and_then(Value::as_bool),
            };
            if !ab.is_empty() {
                out.entry(prov.clone()).or_default().insert(id.clone(), ab);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, base: &str, model: &str) -> ProviderConfig {
        let yaml = format!(
            "services:\n  app_api: true\nproviders:\n  - name: {name}\n    base_url: {base}\n    api_key_env: K\n    model: {model}\n"
        );
        let env = stick_core::env::MapEnv::from_pairs([("K", "k")]);
        stick_core::config::Config::parse_str(&yaml, false, &env).unwrap().providers.remove(0)
    }

    fn catalogue() -> Value {
        json!({
            "openrouter": {"models": {
                "nvidia/nemotron-3-nano-30b-a3b:free": {"limit": {"context": 256000, "output": 32000}, "modalities": {"input": ["text"]}, "tool_call": true}
            }},
            "anthropic": {"models": {
                "claude-opus-5-6": {"limit": {"context": 200000, "output": 64000}, "modalities": {"input": ["text", "image", "pdf"]}, "tool_call": true}
            }},
            "groq": {"models": {"llama-x": {"cost": {"input": 0.1}}}}
        })
    }

    #[test]
    fn the_catalogue_fills_what_the_config_left_out_and_never_overrides_it() {
        let cat = parse(&catalogue());
        assert_eq!(cat["anthropic"]["claude-opus-5-6"].vision, Some(true));
        assert!(!cat.contains_key("groq"), "a model with no abilities listed is left out");
        let mut ps = vec![
            provider("openrouter-free", "https://openrouter.ai/api/v1", "nvidia/nemotron-3-nano-30b-a3b:free"),
            provider("claude", "https://api.anthropic.com", "claude-opus-5-6"),
            provider("mine", "http://127.0.0.1:9/v1", "local-model"),
        ];
        ps[1].context = 100_000;
        let said = fill(&mut ps, &cat);
        assert_eq!(ps[0].context, 256_000, "found by the address it is served from");
        assert!(!ps[0].vision);
        assert_eq!(ps[1].context, 100_000, "his own number stays");
        assert!(ps[1].vision, "pictures go to a model the catalogue says can see");
        assert_eq!(ps[2].context, 0, "an unknown model is left as it was");
        assert_eq!(said.len(), 2, "{said:?}");
    }

    #[test]
    fn what_was_fetched_is_kept_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("stick-abilities-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cat = parse(&catalogue());
        save(&dir, &cat, 1.0);
        assert_eq!(load(&dir), cat);
        let _ = fs::remove_dir_all(&dir);
    }
}
