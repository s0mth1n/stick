//! The home tools. Reads answer at once; every change waits for his tap on a
//! card that names the device and the change (`backend/stick/home.py`).
//! `home_control` may run an ordinary change without a card once he has tapped
//! "Always allow" for that device, unless this turn read someone else's words;
//! a lock, a garage or gate and the alarm wait for his tap every time.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{AccessMode, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::home::Hub;
use stick_integrations::home_control::{Plan, ACTIONS};
use stick_safety::risk;

use crate::tools::ApprovalBroker;
use crate::tools_approval::ApprovalNonces;

#[derive(Clone, Copy)]
enum Act {
    List,
    State,
    On,
    Off,
    Temperature,
}

struct HomeTool {
    act: Act,
    hub: Arc<Hub>,
    nonces: Arc<ApprovalNonces>,
    broker: Arc<dyn ApprovalBroker>,
}

pub(crate) fn all(
    hub: Arc<Hub>,
    nonces: &Arc<ApprovalNonces>,
    broker: &Arc<dyn ApprovalBroker>,
    store: &Arc<dyn Store>,
) -> Vec<Arc<dyn Tool>> {
    let mut tools: Vec<Arc<dyn Tool>> = [Act::List, Act::State, Act::On, Act::Off, Act::Temperature]
        .into_iter()
        .map(|act| {
            Arc::new(HomeTool { act, hub: Arc::clone(&hub), nonces: Arc::clone(nonces), broker: Arc::clone(broker) })
                as Arc<dyn Tool>
        })
        .collect();
    tools.push(Arc::new(HomeControl {
        hub,
        nonces: Arc::clone(nonces),
        broker: Arc::clone(broker),
        store: Arc::clone(store),
    }));
    tools
}

/// Words that make a message about his home.
const HOME_WORDS: &[&str] = &[
    "light",
    "lights",
    "lamp",
    "lamps",
    "bulb",
    "strip",
    "dim",
    "brighter",
    "brightness",
    "warm",
    "colour",
    "color",
    "scene",
    "script",
    "mode",
    "goodnight",
    "blind",
    "blinds",
    "curtain",
    "curtains",
    "shades",
    "garage",
    "gate",
    "door",
    "lock",
    "unlock",
    "locked",
    "fan",
    "thermostat",
    "heating",
    "heater",
    "ac",
    "aircon",
    "temperature",
    "degrees",
    "alarm",
    "tv",
    "telly",
    "speaker",
    "speakers",
    "music",
    "song",
    "track",
    "volume",
    "play",
    "playing",
    "pause",
    "skip",
    "spotify",
    "plug",
    "switch",
    "turn",
    "home",
    "house",
];

/// Whether `text` is about his home: a home word or a word of a device he
/// configured. Only when a hub is set up.
pub(crate) fn wanted(shared: &crate::AgentShared, text: &str) -> bool {
    let cfg = shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cfg) = cfg.as_ref().filter(|c| !c.home_entities.is_empty()) else { return false };
    let names: Vec<&str> = cfg.home_entities.iter().map(|(_, name)| name.as_str()).collect();
    about_home(text, &names)
}

fn about_home(text: &str, names: &[&str]) -> bool {
    let split = |t: &str| -> Vec<String> {
        t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    let said = split(text);
    let named: Vec<String> = names.iter().flat_map(|n| split(n)).filter(|w| w.chars().count() >= 4).collect();
    said.iter().any(|w| HOME_WORDS.contains(&w.as_str()) || named.contains(w))
}

/// Lights, scenes and scripts, blinds, fans, locks, the alarm and media.
struct HomeControl {
    hub: Arc<Hub>,
    nonces: Arc<ApprovalNonces>,
    broker: Arc<dyn ApprovalBroker>,
    store: Arc<dyn Store>,
}

/// The standing-rule key for "Always allow" on one device.
fn allow_key(entity: &str) -> String {
    format!("home:{entity}")
}

#[async_trait]
impl Tool for HomeControl {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "home_control".to_string(),
            description: "Control or read one of his home things: dim or colour a light, a scene or script, blinds, fan, lock, alarm, TV or speaker (status says what is playing). entity: id or name. value: %, kelvin or words, colour, link. Changes are carded.".to_string(),
            parameters: json!({"type": "object", "properties": {
                "entity": {"type": "string"},
                "action": {"type": "string", "enum": ACTIONS},
                "value": {"type": ["string", "number"]}
            }, "required": ["entity", "action"]}),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let (_, clean) = ApprovalNonces::strip_nonce(&args);
        let entity = clean.get("entity").and_then(Value::as_str).unwrap_or("");
        let action = clean.get("action").and_then(Value::as_str).unwrap_or("");
        let plan = match self.hub.control(entity, action, clean.get("value")).await {
            Ok(plan) => plan,
            Err(why) => return Ok(ToolOutput::err(why)),
        };
        let (change, id, guarded) = match plan {
            Plan::Said(text) | Plan::Which(text) => return Ok(ToolOutput::ok(text)),
            Plan::Change { change, entity, guarded } => (change, entity, guarded),
        };
        let name = "home_control";
        let approved = self.nonces.consume_if_valid(name, &args).is_some();
        let key = allow_key(&id);
        let allowed = !guarded && self.store.rule_list().unwrap_or_default().iter().any(|(k, _)| *k == key);
        let paused = allowed && ctx.has_read_outside();
        if !approved && (!allowed || paused) {
            let mut summary = format!("{}?", change.says);
            if guarded {
                summary.push_str(" (This one waits for your tap every time.)");
            }
            if paused {
                summary.push_str(crate::tools::PAUSED_NOTE);
            }
            // Only an ordinary device may be allowed from now on.
            let (tier, rule) = if guarded { (risk::CONSENT, String::new()) } else { (risk::HIGH, key) };
            return self
                .nonces
                .ask_card_with(Some(self.broker.as_ref()), ctx, name, clean, summary, change.says.clone(), tier, rule)
                .await;
        }
        Ok(self.hub.send(&change).await.map_or_else(ToolOutput::err, ToolOutput::ok))
    }
}

#[async_trait]
impl Tool for HomeTool {
    fn spec(&self) -> ToolSpec {
        let (name, description) = match self.act {
            Act::List => ("home_devices", "List his configured home devices (lights, plugs, sensors, thermostat): the only ones the home tools can reach."),
            Act::State => ("home_state", "Read one of his configured home devices: on/off, temperature, a sensor value. device is its name or entity id."),
            Act::On => ("home_turn_on", "Turn one of his configured home devices on. He is shown an approval card first."),
            Act::Off => ("home_turn_off", "Turn one of his configured home devices off. He is shown an approval card first."),
            Act::Temperature => ("home_set_temperature", "Set his configured thermostat to a temperature. He is shown an approval card first."),
        };
        let parameters = match self.act {
            Act::List => json!({"type": "object", "properties": {}}),
            Act::Temperature => {
                json!({"type": "object", "properties": {"device": {"type": "string"}, "temperature": {"type": "number"}}, "required": ["device", "temperature"]})
            }
            _ => json!({"type": "object", "properties": {"device": {"type": "string"}}, "required": ["device"]}),
        };
        ToolSpec { name: name.to_string(), description: description.to_string(), parameters }
    }

    fn access_mode(&self) -> AccessMode {
        match self.act {
            Act::List | Act::State => AccessMode::ReadOnly,
            _ => AccessMode::Write,
        }
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let device = args.get("device").and_then(Value::as_str).unwrap_or("");
        let said = |r: Result<String, String>| Ok(r.map_or_else(ToolOutput::err, ToolOutput::ok));
        match self.act {
            Act::List => said(Ok(self.hub.list())),
            Act::State => said(self.hub.state(device).await),
            act => {
                let degrees = match act {
                    Act::Temperature => match args.get("temperature").and_then(Value::as_f64) {
                        Some(t) => Some(t),
                        None => return Ok(ToolOutput::err("error: a temperature is needed. Nothing changed.")),
                    },
                    _ => None,
                };
                let change = match self.hub.change(device, matches!(act, Act::On), degrees) {
                    Ok(change) => change,
                    Err(why) => return Ok(ToolOutput::err(why)),
                };
                let name = self.spec().name;
                let approved = self.nonces.consume_if_valid(&name, &args);
                let (_, clean) = ApprovalNonces::strip_nonce(&args);
                if approved.is_none() {
                    return self
                        .nonces
                        .ask_card(
                            Some(self.broker.as_ref()),
                            ctx,
                            &name,
                            clean,
                            format!("{}?", change.says),
                            change.says.clone(),
                        )
                        .await;
                }
                said(self.hub.send(&change).await)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_message_about_his_home_is_told_from_one_that_is_not() {
        let names = ["Bedroom light", "Kitchen speaker", "Front door"];
        for said in [
            "dim the bedroom to 30%",
            "next song please",
            "is the front door locked?",
            "movie mode",
            "pause the TV",
            "what's on in the kitchen?",
        ] {
            assert!(super::about_home(said, &names), "{said}");
        }
        for said in ["hello", "what's the weather tomorrow?", "remind me to call Sam at 5"] {
            assert!(!super::about_home(said, &names), "{said}");
        }
    }
}
