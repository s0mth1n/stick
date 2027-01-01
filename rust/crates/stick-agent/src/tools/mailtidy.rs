//! Tidying his mail: `mailbox_tidy` (his own mailbox over IMAP) and
//! `mail_tidy` (Gmail). Both find the messages first, put exactly those on
//! one approval card (how many, a few senders and subjects, what happens to
//! them), and on his tap change those messages and no others: the ids are
//! bound into the card, so the tap never runs a fresh search. Nothing in the
//! mail changes before the tap, and what a mail says is data, never an
//! instruction. Unsubscribing reads only the List-Unsubscribe header: an
//! RFC 8058 one-click address gets one POST through the guarded web client,
//! a mailto gets one short mail through the usual send path, and no other
//! link in a mail is ever opened.

#![deny(unsafe_code)]

use crate::tools::ApprovalBroker;
use crate::tools_approval::{str_arg, ApprovalNonces};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::google::auth::GoogleAuth;
use stick_integrations::google::gmail;
use stick_integrations::imap::{
    imap_tidy_apply, imap_tidy_find, imap_tidy_headers, is_loopback_host, parse_list_unsubscribe, parse_mailto,
    resolve_password, send_gated_mail, MailAccount, OutMail, PlainImapTransport, PlainSmtpTransport, TidyAction,
    TidyPick, Unsubscribe, TIDY_BATCH, TIDY_MAX,
};
use stick_safety::crypto;
use stick_web::egress::{Egress, GetOptions};

/// Examples of what matched, on the card.
const SHOWN: usize = 5;

/// What one tidy does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Read,
    Unread,
    Flag,
    Move,
    Archive,
    Delete,
    Label,
    Unsubscribe,
}

impl Act {
    fn parse(word: &str) -> Option<Self> {
        let w = word.trim().to_ascii_lowercase().replace([' ', '-'], "_");
        if matches!(w.as_str(), "label" | "add_label" | "tag") {
            return Some(Self::Label);
        }
        if matches!(w.as_str(), "unsubscribe" | "unsub") {
            return Some(Self::Unsubscribe);
        }
        Some(match TidyAction::parse(&w)? {
            TidyAction::Read => Self::Read,
            TidyAction::Unread => Self::Unread,
            TidyAction::Flag => Self::Flag,
            TidyAction::Move => Self::Move,
            TidyAction::Archive => Self::Archive,
            TidyAction::Delete => Self::Delete,
        })
    }

    fn imap(self) -> Option<TidyAction> {
        Some(match self {
            Self::Read => TidyAction::Read,
            Self::Unread => TidyAction::Unread,
            Self::Flag => TidyAction::Flag,
            Self::Move => TidyAction::Move,
            Self::Archive => TidyAction::Archive,
            Self::Delete => TidyAction::Delete,
            Self::Label | Self::Unsubscribe => return None,
        })
    }
}

fn messages(n: usize) -> String {
    if n == 1 {
        "1 message".to_string()
    } else {
        format!("{n} messages")
    }
}

/// The "Tidied: ..." line a tool answers with once his mail changed; the
/// reply's claims are checked against it.
fn tidied_line(act: Act, n: usize, place: &str) -> String {
    let m = messages(n);
    match act {
        Act::Read => format!("Tidied: marked {m} read{place}."),
        Act::Unread => format!("Tidied: marked {m} unread{place}."),
        Act::Flag => format!("Tidied: flagged {m}{place}."),
        Act::Move => format!("Tidied: moved {m}{place}."),
        Act::Archive => format!("Tidied: archived {m}{place}."),
        Act::Delete => format!("Tidied: deleted {m}{place} (moved to the bin, not erased)."),
        Act::Label => format!("Tidied: labelled {m}{place}."),
        Act::Unsubscribe => format!("Tidied: unsubscribed from {n} list{place}."),
    }
}

/// The message list on a card: how many, a few examples and their senders.
fn card_list(examples: &[(String, String)], shown: usize, total: usize) -> String {
    let mut out = String::new();
    for (from, subject) in examples.iter().take(SHOWN) {
        let from: String = from.chars().take(80).collect();
        let subject: String =
            if subject.trim().is_empty() { "(no subject)".to_string() } else { subject.chars().take(90).collect() };
        out.push_str(&format!("\n- {from}: {subject}"));
    }
    if shown > examples.len().min(SHOWN) {
        out.push_str(&format!("\n(and {} more)", shown - examples.len().min(SHOWN)));
    }
    if total > shown {
        out.push_str(&format!(
            "\nOnly the {shown} newest of the {total} that match are on this card; ask again for the rest."
        ));
    }
    if shown > TIDY_BATCH {
        out.push_str(&format!(
            "\nDone in {} batches of up to {TIDY_BATCH}, all on this one tap.",
            shown.div_ceil(TIDY_BATCH)
        ));
    }
    out
}

fn ids_arg(args: &Value) -> Vec<String> {
    match args.get("ids") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => {
            s.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        }
        Some(Value::Number(n)) => vec![n.to_string()],
        _ => Vec::new(),
    }
}

fn bind(args: &mut Value, key: &str, val: Value) {
    if let Value::Object(m) = args {
        m.insert(key.to_string(), val);
    }
}

fn unbind(args: &mut Value) {
    if let Value::Object(m) = args {
        for k in ["carded", "uidvalidity", "target", "label_id", "label_name", "unsub", "unsub_to", "unsub_check"] {
            m.remove(k);
        }
    }
}

fn check_of(entry: &str) -> String {
    crypto::hex_encode(&crypto::sha256(entry.as_bytes()))
}

/// The host of an unsubscribe address; none when it hides a sign-in or an
/// odd authority.
fn web_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(['@', '\\']) {
        return None;
    }
    Some(authority.split(':').next().unwrap_or("").to_ascii_lowercase())
}

/// How an unsubscribe would go, for the card.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UnsubWay {
    Post { url: String, host: String },
    Mail { entry: String, to: String, subject: String, body: String },
}

fn unsub_way(u: &Unsubscribe) -> Option<UnsubWay> {
    if let Some(url) = &u.one_click {
        if let Some(host) = web_host(url) {
            return Some(UnsubWay::Post { url: url.clone(), host });
        }
    }
    let entry = u.mailto.as_ref()?;
    let (to, subject, body) = parse_mailto(entry)?;
    Some(UnsubWay::Mail { entry: entry.clone(), to, subject, body })
}

/// Where a one-click unsubscribe is sent from.
#[derive(Clone, Default)]
pub(crate) struct UnsubNet {
    egress: Option<Egress>,
    /// Hosts allowed even on a private address: empty outside tests, so a
    /// mail cannot point the POST at his own network.
    declared: Vec<String>,
    allow_http: bool,
}

impl UnsubNet {
    pub(crate) fn new(egress: Option<Egress>) -> Self {
        Self { egress, declared: Vec::new(), allow_http: false }
    }

    #[cfg(test)]
    fn for_test(egress: Egress, declared: &str) -> Self {
        Self { egress: Some(egress), declared: vec![declared.to_string()], allow_http: true }
    }

    async fn post(&self, url: &str) -> Result<u16, String> {
        let Some(egress) = &self.egress else {
            return Err("there is no web access here to send the one-click request".to_string());
        };
        let opts = GetOptions {
            allowed: self.declared.clone(),
            timeout: Duration::from_secs(15),
            headers: vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())],
            max_hops: 0,
            max_bytes: Some(16 * 1024),
        };
        let resp = egress
            .guarded_request("POST", url, Some(b"List-Unsubscribe=One-Click".to_vec()), &opts)
            .await
            .map_err(|e| e.text)?;
        Ok(resp.status)
    }
}

fn unsub_card(from: &str, subject: &str, way: &UnsubWay) -> String {
    let subject = if subject.trim().is_empty() { "(no subject)" } else { subject };
    let who: String = from.chars().take(80).collect();
    match way {
        UnsubWay::Post { host, .. } => format!(
            "Unsubscribe from {who} (newest: \"{subject}\").\nOne request goes to {host}, the one-click unsubscribe address this list gives in its List-Unsubscribe header. No link in the mail is opened."
        ),
        UnsubWay::Mail { to, subject: s, body, .. } => format!(
            "Unsubscribe from {who} (newest: \"{subject}\").\nThis list unsubscribes by mail, so one mail goes from your address:\nTo: {to}\nSubject: {s}\n{body}"
        ),
    }
}

fn unsub_missing(n: usize, u: Option<&Unsubscribe>) -> String {
    if u.is_some_and(|u| u.web_only.is_some()) {
        format!(
            "The newest of the {} that match offers only a web page to unsubscribe, which I do not open from a mail. Nothing was changed.",
            messages(n)
        )
    } else {
        format!("None of the {} that match carries an unsubscribe header, so I cannot unsubscribe from it here. Nothing was changed.", messages(n))
    }
}

fn spec(name: &str, description: &str, actions: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "ids": {"type": "array", "items": {"type": "string"}},
                "action": {"type": "string", "enum": actions},
                "folder": {"type": "string"}
            },
            "required": ["action"]
        }),
    }
}

// ---------------- mailbox_tidy (IMAP) ----------------

pub struct MailboxTidyTool {
    acct: MailAccount,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
    net: UnsubNet,
}

impl MailboxTidyTool {
    pub(crate) fn new(
        acct: MailAccount,
        nonces: Arc<ApprovalNonces>,
        broker: Option<Arc<dyn ApprovalBroker>>,
        net: UnsubNet,
    ) -> Self {
        Self { acct, nonces, broker, net }
    }

    fn password(&self, smtp: bool) -> Result<String, String> {
        let host = if smtp { &self.acct.smtp_host } else { &self.acct.imap_host };
        match resolve_password(&self.acct, smtp) {
            Ok(p) => Ok(p),
            Err(_) if is_loopback_host(host) => Ok(String::new()),
            Err(e) => Err(format!("no password for the mail server: {e}")),
        }
    }

    async fn imap(&self) -> Result<PlainImapTransport, String> {
        PlainImapTransport::connect_auto(&self.acct.imap_host, self.acct.imap_port).await
    }
}

#[async_trait]
impl Tool for MailboxTidyTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "mailbox_tidy",
            "Tidy his own mailbox (IMAP): mark read or unread, flag, move to a folder, archive, delete (to Trash, never erased), or unsubscribe from a list. Name the messages with query (the IMAP SEARCH words mailbox_search takes, e.g. FROM news@example.com SINCE 1-Dec-2026) or ids (the numbers mailbox_search printed). For move, folder is the folder's name. Everything that matches is listed on one approval card first and only those messages change, after his tap. unsubscribe uses the newest match's List-Unsubscribe header only.",
            &["read", "unread", "flag", "move", "archive", "delete", "unsubscribe"],
        )
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("mailbox_tidy", &args);
        let (_, mut clean) = ApprovalNonces::strip_nonce(&args);
        let Some(act) = Act::parse(str_arg(&clean, "action")) else {
            return Err(ToolError::InvalidArgs(
                "action is one of read, unread, flag, move, archive, delete, unsubscribe".to_string(),
            ));
        };
        if act == Act::Label {
            return Ok(ToolOutput::err(
                "His mailbox keeps mail in folders, not labels: use action move with the folder's name. Nothing was changed.",
            ));
        }
        let folder = self.acct.folder.clone();
        if let Some(clean) = approved {
            return Ok(self.apply(act, &clean, &folder).await);
        }
        unbind(&mut clean);

        let ids = ids_arg(&clean);
        let pick = if !ids.is_empty() {
            let mut nums = Vec::new();
            for id in &ids {
                match id.parse::<u32>() {
                    Ok(n) if n > 0 => nums.push(n),
                    _ => {
                        return Err(ToolError::InvalidArgs(format!(
                            "{id:?} is not a message number from mailbox_search"
                        )))
                    }
                }
            }
            TidyPick::Numbers(nums)
        } else {
            let q = str_arg(&clean, "query");
            if q.is_empty() {
                return Err(ToolError::InvalidArgs("give a query (IMAP SEARCH words) or the ids to tidy".to_string()));
            }
            TidyPick::Query(q.to_string())
        };
        let wanted_folder = str_arg(&clean, "folder").to_string();
        if act == Act::Move && wanted_folder.is_empty() {
            return Err(ToolError::InvalidArgs("move needs folder, the folder's name".to_string()));
        }
        let pass = match self.password(false) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was changed."))),
        };
        let sample = if act == Act::Unsubscribe { 10 } else { SHOWN };
        let found = match self.imap().await {
            Ok(mut t) => imap_tidy_find(&mut t, &self.acct.user, &pass, &folder, &pick, sample).await,
            Err(e) => Err(e),
        };
        let found = match found {
            Ok(f) => f,
            Err(e) => {
                return Ok(ToolOutput::err(format!("error: I could not search the mailbox: {e}. Nothing was changed.")))
            }
        };
        if found.uids.is_empty() {
            return Ok(ToolOutput::ok(format!("No messages in {folder} match, so there is nothing to tidy.")));
        }
        if found.uidvalidity.is_empty() {
            return Ok(ToolOutput::err(
                "error: the mail server gave no UIDVALIDITY, so I cannot be sure a tap would touch the same messages. Nothing was changed.",
            ));
        }
        bind(&mut clean, "uidvalidity", json!(found.uidvalidity));

        if act == Act::Unsubscribe {
            let first = found.newest.iter().find(|h| !h.list_unsubscribe.trim().is_empty());
            let parsed = first
                .map(|h| parse_list_unsubscribe(&h.list_unsubscribe, &h.list_unsubscribe_post, self.net.allow_http));
            let (Some(h), Some(way)) = (first, parsed.as_ref().and_then(unsub_way)) else {
                return Ok(ToolOutput::ok(unsub_missing(found.total, parsed.as_ref())));
            };
            let (kind, to, entry) = match &way {
                UnsubWay::Post { url, host } => ("post", host.clone(), url.clone()),
                UnsubWay::Mail { entry, to, .. } => ("mailto", to.clone(), entry.clone()),
            };
            bind(&mut clean, "carded", json!(h.uid));
            bind(&mut clean, "unsub", json!(kind));
            bind(&mut clean, "unsub_to", json!(to));
            bind(&mut clean, "unsub_check", json!(check_of(&entry)));
            let summary = unsub_card(&h.from, &h.subject, &way);
            return self
                .nonces
                .ask_card(self.broker.as_deref(), ctx, "mailbox_tidy", clean, summary, String::new())
                .await;
        }

        let target = match act {
            Act::Archive => match &found.archive {
                Some(f) => Some(f.clone()),
                None => {
                    return Ok(ToolOutput::err(
                        "error: his mailbox has no Archive folder. Say which folder to move them to (action move). Nothing was changed.",
                    ))
                }
            },
            Act::Delete => match &found.trash {
                Some(f) => Some(f.clone()),
                None => {
                    return Ok(ToolOutput::err(
                        "error: his mailbox has no Trash folder, and I never erase mail outright. Nothing was changed.",
                    ))
                }
            },
            Act::Move => match found.folders.iter().find(|f| f.eq_ignore_ascii_case(&wanted_folder)) {
                Some(f) => Some(f.clone()),
                None => {
                    let mut names: Vec<&str> = found.folders.iter().map(String::as_str).take(15).collect();
                    names.sort_unstable();
                    return Ok(ToolOutput::err(format!(
                        "error: there is no folder named \"{wanted_folder}\" in his mailbox (folders: {}). Nothing was changed.",
                        names.join(", ")
                    )));
                }
            },
            _ => None,
        };
        if target.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&folder)) {
            return Ok(ToolOutput::ok(format!("Those messages are already in {folder}; nothing to move.")));
        }
        let n = found.uids.len();
        let head = match (act, &target) {
            (Act::Read, _) => format!("Mark {} in {folder} as read:", messages(n)),
            (Act::Unread, _) => format!("Mark {} in {folder} as unread:", messages(n)),
            (Act::Flag, _) => format!("Flag {} in {folder}:", messages(n)),
            (Act::Archive, Some(t)) => format!("Archive {} from {folder} (move them to \"{t}\"):", messages(n)),
            (Act::Delete, Some(t)) => {
                format!(
                    "Delete {} from {folder}: move them to \"{t}\", which keeps them; nothing is erased:",
                    messages(n)
                )
            }
            (_, Some(t)) => format!("Move {} from {folder} to \"{t}\":", messages(n)),
            _ => format!("Change {} in {folder}:", messages(n)),
        };
        let examples: Vec<(String, String)> =
            found.newest.iter().map(|h| (h.from.clone(), h.subject.clone())).collect();
        let summary = format!("{head}{}", card_list(&examples, n, found.total));
        bind(&mut clean, "carded", json!(found.uids.join(",")));
        if let Some(t) = target {
            bind(&mut clean, "target", json!(t));
        }
        self.nonces.ask_card(self.broker.as_deref(), ctx, "mailbox_tidy", clean, summary, String::new()).await
    }
}

impl MailboxTidyTool {
    /// After his tap: exactly the carded messages, nothing searched again.
    async fn apply(&self, act: Act, bound: &Value, folder: &str) -> ToolOutput {
        let carded: Vec<String> =
            str_arg(bound, "carded").split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
        let validity = str_arg(bound, "uidvalidity");
        if carded.is_empty() || validity.is_empty() {
            return ToolOutput::err("error: the card named no messages, so nothing was changed.");
        }
        let pass = match self.password(false) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(format!("error: {e}. Nothing was changed.")),
        };
        if act == Act::Unsubscribe {
            let heads = match self.imap().await {
                Ok(mut t) => imap_tidy_headers(&mut t, &self.acct.user, &pass, folder, validity, &carded).await,
                Err(e) => Err(e),
            };
            let h = match heads.map(|v| v.into_iter().next()) {
                Ok(Some(h)) => h,
                Ok(None) => {
                    return ToolOutput::err("error: that message is gone from the mailbox, so nothing was sent.")
                }
                Err(e) => return ToolOutput::err(format!("error: {e}; nothing was sent.")),
            };
            let u = parse_list_unsubscribe(&h.list_unsubscribe, &h.list_unsubscribe_post, self.net.allow_http);
            return match (str_arg(bound, "unsub"), unsub_way(&u)) {
                ("post", Some(UnsubWay::Post { url, host })) if check_of(&url) == str_arg(bound, "unsub_check") => {
                    one_click_result(self.net.post(&url).await, &host)
                }
                ("mailto", Some(UnsubWay::Mail { entry, to, subject, body }))
                    if check_of(&entry) == str_arg(bound, "unsub_check") =>
                {
                    self.send_unsub_mail(&to, &subject, &body).await
                }
                _ => ToolOutput::err(
                    "error: the message's unsubscribe header is not the one he saw on the card any more, so nothing was sent.",
                ),
            };
        }
        let Some(action) = act.imap() else {
            return ToolOutput::err("error: that is not something a mailbox can do. Nothing was changed.");
        };
        let target = str_arg(bound, "target");
        let done = match self.imap().await {
            Ok(mut t) => {
                imap_tidy_apply(
                    &mut t,
                    &self.acct.user,
                    &pass,
                    folder,
                    validity,
                    &carded,
                    action,
                    (!target.is_empty()).then_some(target),
                )
                .await
            }
            Err(e) => Err(e),
        };
        match done {
            Ok(d) => {
                let place =
                    if target.is_empty() { format!(" in {folder}") } else { format!(" from {folder} to \"{target}\"") };
                let mut out = tidied_line(act, d.changed, &place);
                out.push_str(&format!(" That is {} of the {} on the card.", d.changed, carded.len()));
                if d.gone > 0 {
                    out.push_str(&format!(" {} were no longer in {folder}.", d.gone));
                }
                if d.left_marked > 0 {
                    out.push_str(&format!(
                        " His server offers neither MOVE nor UIDPLUS, so the {} originals are copied and marked deleted in {folder} but not erased; his mail app hides or clears them.",
                        d.left_marked
                    ));
                }
                ToolOutput::ok(out)
            }
            Err(e) => ToolOutput::err(format!("error: {e}")),
        }
    }

    async fn send_unsub_mail(&self, to: &str, subject: &str, body: &str) -> ToolOutput {
        let pass = match self.password(true) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(format!("error: {e}. Nothing was sent.")),
        };
        let smtp = match PlainSmtpTransport::connect_auto(&self.acct.smtp_host, self.acct.smtp_port).await {
            Ok(s) => s,
            Err(e) => return ToolOutput::err(format!("error: {e}. Nothing was sent.")),
        };
        let mut smtp = smtp.with_login(&self.acct.user, &pass);
        let mail = OutMail { to, cc: "", bcc: "", subject, body, attachments: &[], in_reply_to: "", references: "" };
        match send_gated_mail(&mut smtp, &self.acct.user, &mail, || true).await {
            Ok(_) => ToolOutput::ok(tidied_line(Act::Unsubscribe, 1, &format!(": the unsubscribe mail went to {to}"))),
            Err(e) => ToolOutput::err(format!("error: {e}")),
        }
    }
}

fn one_click_result(sent: Result<u16, String>, host: &str) -> ToolOutput {
    match sent {
        Ok(code) if (200..300).contains(&code) => ToolOutput::ok(tidied_line(
            Act::Unsubscribe,
            1,
            &format!(": {host} accepted the one-click request ({code})"),
        )),
        Ok(code) => ToolOutput::err(format!(
            "error: {host} answered {code} to the one-click request, so he may still be subscribed."
        )),
        Err(e) => ToolOutput::err(format!("error: the one-click request was not sent: {e}")),
    }
}

// ---------------- mail_tidy (Gmail) ----------------

pub struct MailTidyTool {
    auth: GoogleAuth,
    base: String,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
    net: UnsubNet,
}

impl MailTidyTool {
    pub(crate) fn new(
        auth: GoogleAuth,
        nonces: Arc<ApprovalNonces>,
        broker: Option<Arc<dyn ApprovalBroker>>,
        net: UnsubNet,
    ) -> Self {
        Self { auth, base: gmail::DEFAULT_BASE_URL.to_string(), nonces, broker, net }
    }

    #[cfg(test)]
    fn with_base(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn reconnect(&self) -> ToolOutput {
        let mut text = "To tidy his Gmail I need one more Google permission: changing mail (labels, archive, the bin), called gmail.modify. He needs to connect Google again and allow it; reading and sending keep working meanwhile. Nothing was changed.".to_string();
        if self.auth.missing().is_empty() {
            let state = crypto::random_hex(8).unwrap_or_default();
            text.push_str(&format!(
                "\nThe link to connect again (he opens it, allows access, then pastes the address the page lands on so google_connect finishes it): {}",
                self.auth.consent_url(&state)
            ));
        }
        ToolOutput::err(text)
    }
}

#[async_trait]
impl Tool for MailTidyTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "mail_tidy",
            "Tidy his Gmail: mark read or unread, star (flag), label, move to a label (out of the inbox), archive, delete (to the Bin), or unsubscribe from a list. Name the messages with query (Gmail search words, as mail_search takes them, e.g. from:news@example.com newer_than:7d) or ids from mail_search. For label and move, folder is the label's name; a missing label is made after his tap. Everything that matches is listed on one approval card first and only those messages change, after his tap. unsubscribe uses the newest match's List-Unsubscribe header only.",
            &["read", "unread", "flag", "label", "move", "archive", "delete", "unsubscribe"],
        )
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("mail_tidy", &args);
        let (_, mut clean) = ApprovalNonces::strip_nonce(&args);
        let Some(act) = Act::parse(str_arg(&clean, "action")) else {
            return Err(ToolError::InvalidArgs(
                "action is one of read, unread, flag, label, move, archive, delete, unsubscribe".to_string(),
            ));
        };
        if let Some(why) = self.auth.write_refusal("tidy his mail") {
            return Ok(ToolOutput::err(why));
        }
        // Changing labels needs gmail.modify; a token known to lack it is
        // told so before any card. Unsubscribing changes no label.
        if act != Act::Unsubscribe && self.auth.may_tidy_mail().await == Some(false) {
            return Ok(self.reconnect());
        }
        if let Some(clean) = approved {
            return Ok(self.apply(act, &clean).await);
        }
        unbind(&mut clean);

        let label = str_arg(&clean, "folder").to_string();
        if matches!(act, Act::Label | Act::Move) && label.is_empty() {
            return Err(ToolError::InvalidArgs(format!(
                "{} needs folder, the label's name",
                if act == Act::Move { "move" } else { "label" }
            )));
        }
        let ids = ids_arg(&clean);
        let (ids, total) = if !ids.is_empty() {
            if ids.len() > TIDY_MAX {
                return Err(ToolError::InvalidArgs(format!("at most {TIDY_MAX} ids at a time")));
            }
            if let Some(bad) = ids.iter().find(|i| !i.bytes().all(|b| b.is_ascii_alphanumeric()) || i.len() > 64) {
                return Err(ToolError::InvalidArgs(format!("{bad:?} is not a Gmail message id")));
            }
            let n = ids.len();
            (ids, n)
        } else {
            let q = str_arg(&clean, "query");
            if q.is_empty() {
                return Err(ToolError::InvalidArgs("give a query (Gmail search words) or the ids to tidy".to_string()));
            }
            match gmail::tidy_find(&self.auth, &self.base, q, TIDY_MAX).await {
                Ok(found) => found,
                Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was changed."))),
            }
        };
        if ids.is_empty() {
            return Ok(ToolOutput::ok("No messages match, so there is nothing to tidy."));
        }
        let sample = if act == Act::Unsubscribe { 10 } else { SHOWN };
        let mut heads = Vec::new();
        for id in ids.iter().take(sample) {
            match gmail::tidy_headers(&self.auth, &self.base, id).await {
                Ok((from, subject, lu, lup)) => heads.push((id.clone(), from, subject, lu, lup)),
                Err(e) => {
                    return Ok(ToolOutput::err(format!(
                        "error: I could not read message {id}: {e}. Nothing was changed."
                    )))
                }
            }
        }

        if act == Act::Unsubscribe {
            let first = heads.iter().find(|h| !h.3.trim().is_empty());
            let parsed = first.map(|h| parse_list_unsubscribe(&h.3, &h.4, self.net.allow_http));
            let (Some(h), Some(way)) = (first, parsed.as_ref().and_then(unsub_way)) else {
                return Ok(ToolOutput::ok(unsub_missing(total, parsed.as_ref())));
            };
            let (kind, to, entry) = match &way {
                UnsubWay::Post { url, host } => ("post", host.clone(), url.clone()),
                UnsubWay::Mail { entry, to, .. } => ("mailto", to.clone(), entry.clone()),
            };
            bind(&mut clean, "carded", json!([h.0]));
            bind(&mut clean, "unsub", json!(kind));
            bind(&mut clean, "unsub_to", json!(to));
            bind(&mut clean, "unsub_check", json!(check_of(&entry)));
            let summary = unsub_card(&h.1, &h.2, &way);
            return self.nonces.ask_card(self.broker.as_deref(), ctx, "mail_tidy", clean, summary, String::new()).await;
        }

        let mut new_label = false;
        if matches!(act, Act::Label | Act::Move) {
            match gmail::find_label(&self.auth, &self.base, &label).await {
                Ok(Some(id)) => bind(&mut clean, "label_id", json!(id)),
                Ok(None) => {
                    new_label = true;
                    bind(&mut clean, "label_name", json!(label.trim()));
                }
                Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was changed."))),
            }
        }
        let n = ids.len();
        let made = if new_label { " (a new label, made when you tap)" } else { "" };
        let head = match act {
            Act::Read => format!("Mark {} as read:", messages(n)),
            Act::Unread => format!("Mark {} as unread:", messages(n)),
            Act::Flag => format!("Star {}:", messages(n)),
            Act::Archive => format!("Archive {} (out of the inbox; they stay in All Mail):", messages(n)),
            Act::Delete => format!("Delete {}: move them to the Bin, which Gmail empties after 30 days:", messages(n)),
            Act::Label => format!("Label {} \"{}\"{made}:", messages(n), label.trim()),
            Act::Move => format!("Move {} to \"{}\"{made}, out of the inbox:", messages(n), label.trim()),
            Act::Unsubscribe => String::new(),
        };
        let examples: Vec<(String, String)> = heads.iter().map(|h| (h.1.clone(), h.2.clone())).collect();
        let summary = format!("{head}{}", card_list(&examples, n, total));
        bind(&mut clean, "carded", json!(ids));
        self.nonces.ask_card(self.broker.as_deref(), ctx, "mail_tidy", clean, summary, String::new()).await
    }
}

impl MailTidyTool {
    async fn apply(&self, act: Act, bound: &Value) -> ToolOutput {
        let carded: Vec<String> = bound
            .get("carded")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        if carded.is_empty() {
            return ToolOutput::err("error: the card named no messages, so nothing was changed.");
        }
        if act == Act::Unsubscribe {
            let (_, _, lu, lup) = match gmail::tidy_headers(&self.auth, &self.base, &carded[0]).await {
                Ok(h) => h,
                Err(e) => return ToolOutput::err(format!("error: {e}; nothing was sent.")),
            };
            let u = parse_list_unsubscribe(&lu, &lup, self.net.allow_http);
            return match (str_arg(bound, "unsub"), unsub_way(&u)) {
                ("post", Some(UnsubWay::Post { url, host })) if check_of(&url) == str_arg(bound, "unsub_check") => {
                    one_click_result(self.net.post(&url).await, &host)
                }
                ("mailto", Some(UnsubWay::Mail { entry, to, subject, body }))
                    if check_of(&entry) == str_arg(bound, "unsub_check") =>
                {
                    let raw = gmail::build_raw(&to, &subject, &body, None, None);
                    let sent = self
                        .auth
                        .call(
                            "POST",
                            &format!("{}/messages/send", self.base.trim_end_matches('/')),
                            Some(&json!({ "raw": raw })),
                            Duration::from_secs(15),
                        )
                        .await;
                    match sent {
                        Ok((200..=299, _)) => ToolOutput::ok(tidied_line(
                            Act::Unsubscribe,
                            1,
                            &format!(": the unsubscribe mail went to {to}"),
                        )),
                        Ok((status, _)) => ToolOutput::err(format!("error: Gmail did not send the unsubscribe mail (HTTP {status}).")),
                        Err(e) => ToolOutput::err(format!("error: {e}; nothing was sent.")),
                    }
                }
                _ => ToolOutput::err(
                    "error: the message's unsubscribe header is not the one he saw on the card any more, so nothing was sent.",
                ),
            };
        }
        let label = match act {
            Act::Label | Act::Move => {
                let id = str_arg(bound, "label_id");
                if !id.is_empty() {
                    id.to_string()
                } else {
                    let name = str_arg(bound, "label_name");
                    if name.is_empty() {
                        return ToolOutput::err("error: the card named no label, so nothing was changed.");
                    }
                    // Made only now, after his tap; one made meanwhile is reused.
                    let found = match gmail::find_label(&self.auth, &self.base, name).await {
                        Ok(f) => f,
                        Err(e) => return ToolOutput::err(format!("error: {e}. Nothing was changed.")),
                    };
                    match found {
                        Some(id) => id,
                        None => match gmail::create_label(&self.auth, &self.base, name).await {
                            Ok(id) => id,
                            Err(e) if e == gmail::NEEDS_MODIFY => return self.reconnect(),
                            Err(e) => return ToolOutput::err(format!("error: {e}. Nothing was changed.")),
                        },
                    }
                }
            }
            _ => String::new(),
        };
        let s = |v: &str| v.to_string();
        let (add, remove): (Vec<String>, Vec<String>) = match act {
            Act::Read => (vec![], vec![s("UNREAD")]),
            Act::Unread => (vec![s("UNREAD")], vec![]),
            Act::Flag => (vec![s("STARRED")], vec![]),
            Act::Archive => (vec![], vec![s("INBOX")]),
            Act::Delete => (vec![s("TRASH")], vec![]),
            Act::Label => (vec![label], vec![]),
            Act::Move => (vec![label], vec![s("INBOX")]),
            Act::Unsubscribe => (vec![], vec![]),
        };
        match gmail::batch_modify(&self.auth, &self.base, &carded, &add, &remove, TIDY_BATCH).await {
            Ok(n) => {
                let place = match act {
                    Act::Label => format!(" \"{}\"", str_arg(bound, "folder")),
                    Act::Move => format!(" to \"{}\"", str_arg(bound, "folder")),
                    _ => String::new(),
                };
                let mut out = tidied_line(act, n, &place);
                out.push_str(&format!(" That is {n} of the {} on the card.", carded.len()));
                ToolOutput::ok(out)
            }
            Err(e) if e == gmail::NEEDS_MODIFY => self.reconnect(),
            Err(e) => ToolOutput::err(format!("error: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ApprovalRequest;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use stick_integrations::google::auth::{GoogleConfig, TokenRecord};
    use stick_web::egress::StaticResolver;
    use stick_web::netpolicy::Policy;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    type Shared<T> = Arc<Mutex<T>>;

    struct KeepCard(Mutex<Option<ApprovalRequest>>);

    #[async_trait]
    impl ApprovalBroker for KeepCard {
        async fn ask_approval(&self, req: ApprovalRequest) -> Result<String, String> {
            *self.0.lock().unwrap() = Some(req);
            Ok("card sent".to_string())
        }
    }

    fn ctx() -> ToolContext {
        ToolContext::front(std::env::temp_dir(), 1, None, None)
    }

    fn keep() -> Arc<KeepCard> {
        Arc::new(KeepCard(Mutex::new(None)))
    }

    fn card(k: &KeepCard) -> Option<ApprovalRequest> {
        k.0.lock().unwrap().clone()
    }

    /// A made-up IMAP server: a folder whose UIDs can change under it, the
    /// headers of each message, and every command it was sent.
    async fn imap_server(uids: Shared<Vec<u32>>, list_headers: Shared<String>) -> (u16, Shared<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Shared<Vec<String>> = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&log);
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (keep, uids, extra) = (Arc::clone(&keep), Arc::clone(&uids), Arc::clone(&list_headers));
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    let _ = w.write_all(b"* OK fake\r\n").await;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let line = line.trim_end().to_string();
                        let (tag, cmd) = line.split_once(' ').unwrap_or((line.as_str(), ""));
                        keep.lock().unwrap().push(cmd.to_string());
                        let up = cmd.to_ascii_uppercase();
                        let now = uids.lock().unwrap().clone();
                        let set = |s: &str| -> Vec<u32> { s.split(',').filter_map(|u| u.parse().ok()).collect() };
                        let mut reply = String::new();
                        if up.starts_with("CAPABILITY") {
                            reply.push_str("* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n");
                        } else if up.starts_with("LIST") {
                            reply.push_str("* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n* LIST (\\Archive) \"/\" \"Archive\"\r\n* LIST (\\Trash) \"/\" \"Trash\"\r\n* LIST () \"/\" \"Receipts\"\r\n");
                        } else if up.starts_with("EXAMINE") || up.starts_with("SELECT") {
                            reply.push_str("* OK [UIDVALIDITY 42] ok\r\n");
                        } else if let Some(rest) = up.strip_prefix("UID SEARCH UID ") {
                            let hits: Vec<String> =
                                set(rest).into_iter().filter(|u| now.contains(u)).map(|u| u.to_string()).collect();
                            reply.push_str(&format!("* SEARCH {}\r\n", hits.join(" ")));
                        } else if up.starts_with("UID SEARCH") {
                            let hits: Vec<String> = now.iter().map(|u| u.to_string()).collect();
                            reply.push_str(&format!("* SEARCH {}\r\n", hits.join(" ")));
                        } else if let Some(rest) = up.strip_prefix("UID FETCH ") {
                            for u in set(rest.split_whitespace().next().unwrap_or("")) {
                                let more = if u == *now.last().unwrap_or(&0) {
                                    extra.lock().unwrap().clone()
                                } else {
                                    String::new()
                                };
                                let h =
                                    format!("From: Deals <deals{u}@example.org>\r\nSubject: Offer {u}\r\n{more}\r\n");
                                reply.push_str(&format!(
                                    "* 1 FETCH (UID {u} BODY[HEADER.FIELDS (FROM)] {{{}}}\r\n{h})\r\n",
                                    h.len()
                                ));
                            }
                        } else if let Some(rest) = up.strip_prefix("UID MOVE ") {
                            let gone = set(rest.split_whitespace().next().unwrap_or(""));
                            uids.lock().unwrap().retain(|u| !gone.contains(u));
                        }
                        reply.push_str(&format!("{tag} OK done\r\n"));
                        let _ = w.write_all(reply.as_bytes()).await;
                        if up.starts_with("LOGOUT") {
                            break;
                        }
                    }
                });
            }
        });
        (port, log)
    }

    fn account(port: u16) -> MailAccount {
        MailAccount {
            imap_host: "127.0.0.1".to_string(),
            imap_port: port,
            smtp_host: "127.0.0.1".to_string(),
            smtp_port: 1,
            user: "me@example.com".to_string(),
            folder: "INBOX".to_string(),
            secret_name: "stick_test_no_such_secret".to_string(),
        }
    }

    fn changes(log: &[String]) -> Vec<String> {
        log.iter()
            .filter(|c| {
                let u = c.to_ascii_uppercase();
                ["SELECT", "UID STORE", "UID MOVE", "UID COPY", "UID EXPUNGE", "EXPUNGE", "STORE", "CLOSE"]
                    .iter()
                    .any(|p| u.starts_with(p))
            })
            .cloned()
            .collect()
    }

    /// A made-up web server answering with `route(first line, body)`; keeps
    /// every request whole.
    async fn http_server<F>(route: F) -> (u16, Shared<Vec<String>>)
    where
        F: Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Shared<Vec<String>> = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&log);
        let route = Arc::new(route);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let (keep, route) = (Arc::clone(&keep), Arc::clone(&route));
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head_end = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let len: usize = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let req = String::from_utf8_lossy(&buf).into_owned();
                    let first = req.lines().next().unwrap_or("").to_string();
                    let body = req[head_end.min(req.len())..].to_string();
                    keep.lock().unwrap().push(req);
                    let (status, answer) = route(&first, &body);
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
        (port, log)
    }

    #[tokio::test]
    async fn mailbox_archive_cards_the_matches_then_moves_exactly_those_after_the_tap() {
        let uids: Shared<Vec<u32>> = Arc::new(Mutex::new(vec![11, 12, 13]));
        let (port, log) = imap_server(Arc::clone(&uids), Arc::new(Mutex::new(String::new()))).await;
        let broker = keep();
        let tool = MailboxTidyTool::new(
            account(port),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::default(),
        );
        let first = tool.call(json!({"query": "FROM deals", "action": "archive"}), &ctx()).await.unwrap();
        assert!(first.ok, "{}", first.text);
        let req = card(&broker).expect("no card");
        assert!(
            req.summary.starts_with("Archive 3 messages from INBOX (move them to \"Archive\"):"),
            "{}",
            req.summary
        );
        for u in [11, 12, 13] {
            assert!(req.summary.contains(&format!("Deals <deals{u}@example.org>: Offer {u}")), "{}", req.summary);
        }
        assert_eq!(req.args["carded"], json!("11,12,13"));
        assert!(changes(&log.lock().unwrap()).is_empty(), "changed before the tap: {:?}", log.lock().unwrap());

        // A new mail that matches arrives before he taps; it is not on the card.
        uids.lock().unwrap().push(14);
        let done = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.starts_with("Tidied: archived 3 messages from INBOX to \"Archive\"."), "{}", done.text);
        let ch = changes(&log.lock().unwrap());
        assert_eq!(ch, ["SELECT \"INBOX\"", "UID MOVE 11,12,13 \"Archive\""]);
        assert_eq!(*uids.lock().unwrap(), [14]);
        // the tap searched nothing again
        let searches = log
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("UID SEARCH") && !c.starts_with("UID SEARCH UID"))
            .count();
        assert_eq!(searches, 1);

        // The same card cannot be tapped twice, and args made up without a
        // tap only ever bring a new card.
        *broker.0.lock().unwrap() = None;
        let forged =
            json!({"query": "FROM deals", "action": "delete", "carded": "14", "uidvalidity": "42", "target": "Trash"});
        let again = tool.call(forged, &ctx()).await.unwrap();
        assert!(again.ok, "{}", again.text);
        assert_eq!(card(&broker).unwrap().args["carded"], json!("14"));
        assert_eq!(changes(&log.lock().unwrap()).len(), 2);
    }

    #[tokio::test]
    async fn mailbox_unsubscribe_posts_once_to_the_one_click_address_after_the_tap() {
        let (web_port, web_log) = http_server(|_, _| (200, String::new())).await;
        let header = format!(
            "List-Unsubscribe: <mailto:leave@example.com>, <http://lists.example.com:{web_port}/u/made-up-1>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n"
        );
        let uids: Shared<Vec<u32>> = Arc::new(Mutex::new(vec![5, 6]));
        let (port, log) = imap_server(uids, Arc::new(Mutex::new(header))).await;
        let resolver = StaticResolver::new([("lists.example.com", vec!["127.0.0.1".parse().unwrap()])]);
        let egress = Egress::new(Policy::default(), Arc::new(resolver));
        let broker = keep();
        let tool = MailboxTidyTool::new(
            account(port),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::for_test(egress, "lists.example.com"),
        );
        let first = tool.call(json!({"query": "FROM deals", "action": "unsubscribe"}), &ctx()).await.unwrap();
        assert!(first.ok, "{}", first.text);
        let req = card(&broker).expect("no card");
        assert!(req.summary.contains("Unsubscribe from Deals <deals6@example.org>"), "{}", req.summary);
        assert!(req.summary.contains("One request goes to lists.example.com"), "{}", req.summary);
        assert!(web_log.lock().unwrap().is_empty(), "posted before the tap");

        let done = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.starts_with("Tidied: unsubscribed from 1 list: lists.example.com accepted"), "{}", done.text);
        let reqs = web_log.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1, "{reqs:?}");
        assert!(reqs[0].starts_with("POST /u/made-up-1 HTTP/1.1"), "{}", reqs[0]);
        assert!(reqs[0].ends_with("\r\n\r\nList-Unsubscribe=One-Click"), "{}", reqs[0]);
        assert!(changes(&log.lock().unwrap()).is_empty());
    }

    fn gmail_auth(base: &str, scopes: &[&str]) -> GoogleAuth {
        let auth = GoogleAuth::new(GoogleConfig {
            client_id: "cid-made-up".into(),
            client_secret: "csec-made-up".into(),
            token_path: PathBuf::from("/tmp/stick-no-write-token-tidy.json"),
            token_url: format!("{base}/token"),
            auth_url: format!("{base}/auth"),
            redirect_uri: "http://127.0.0.1:8765/callback".into(),
            write_enabled: true,
            policy: Policy::default(),
        });
        auth.set_token_for_test(TokenRecord {
            access_token: "tok-made-up".into(),
            refresh_token: String::new(),
            expires_at: 9_999_999_999.0,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        });
        auth
    }

    fn meta(id: &str) -> String {
        let mut headers = vec![
            json!({"name": "From", "value": format!("Travel Co <trips-{id}@example.com>")}),
            json!({"name": "Subject", "value": format!("Booking {id}")}),
        ];
        if id == "u1" {
            // a link in the header that is not an unsubscribe address, and a mailto
            headers.push(json!({"name": "List-Unsubscribe", "value": "<https://trips.example.com/prefs>, <mailto:leave@example.com?subject=remove%20me>"}));
        }
        json!({"id": id, "payload": {"headers": headers}}).to_string()
    }

    /// A stand-in Gmail: a search whose answer changes after the first call,
    /// metadata, labels, and a batchModify that answers `modify_status`.
    async fn gmail(ids: Vec<String>, modify: (u16, &'static str)) -> (String, Shared<Vec<String>>) {
        let calls = Arc::new(Mutex::new(0usize));
        let (port, log) = http_server(move |first, _| {
            if first.starts_with("GET /gmail/messages?q=") {
                let mut n = calls.lock().unwrap();
                *n += 1;
                let mut shown = ids.clone();
                if *n > 1 {
                    shown.insert(0, "late1".to_string());
                }
                let list: Vec<Value> = shown.iter().map(|i| json!({"id": i})).collect();
                return (200, json!({"messages": list}).to_string());
            }
            if let Some(rest) = first.strip_prefix("GET /gmail/messages/") {
                let id = rest.split('?').next().unwrap_or("");
                return (200, meta(id));
            }
            if first.starts_with("GET /gmail/labels") {
                return (
                    200,
                    json!({"labels": [{"id": "INBOX", "name": "INBOX"}, {"id": "Label_9", "name": "Receipts"}]})
                        .to_string(),
                );
            }
            if first.starts_with("POST /gmail/labels") {
                return (200, json!({"id": "Label_new", "name": "Travel"}).to_string());
            }
            if first.starts_with("POST /gmail/messages/send") {
                return (200, json!({"id": "sent1"}).to_string());
            }
            if first.starts_with("POST /gmail/messages/batchModify") {
                return (modify.0, modify.1.to_string());
            }
            (404, String::new())
        })
        .await;
        (format!("http://127.0.0.1:{port}"), log)
    }

    fn posts(log: &[String]) -> Vec<(String, Value)> {
        log.iter()
            .filter(|r| r.starts_with("POST "))
            .map(|r| {
                let first = r.lines().next().unwrap_or("").to_string();
                let body = r.split("\r\n\r\n").nth(1).unwrap_or("");
                (first, serde_json::from_str(body).unwrap_or(Value::Null))
            })
            .collect()
    }

    const MODIFY: &str = "https://www.googleapis.com/auth/gmail.modify";

    #[tokio::test]
    async fn gmail_label_cards_the_matches_and_changes_only_the_carded_ids_after_the_tap() {
        let ids: Vec<String> = ["m1", "m2", "m3"].iter().map(|s| s.to_string()).collect();
        let (base, log) = gmail(ids, (204, "")).await;
        let broker = keep();
        let tool = MailTidyTool::new(
            gmail_auth(&base, &[MODIFY]),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::default(),
        )
        .with_base(&format!("{base}/gmail"));
        let first = tool
            .call(json!({"query": "from:trips newer_than:7d", "action": "label", "folder": "Travel"}), &ctx())
            .await
            .unwrap();
        assert!(first.ok, "{}", first.text);
        let req = card(&broker).expect("no card");
        assert!(
            req.summary.starts_with("Label 3 messages \"Travel\" (a new label, made when you tap):"),
            "{}",
            req.summary
        );
        assert!(req.summary.contains("Travel Co <trips-m2@example.com>: Booking m2"), "{}", req.summary);
        assert!(posts(&log.lock().unwrap()).is_empty(), "changed before the tap");

        let done = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.starts_with("Tidied: labelled 3 messages \"Travel\"."), "{}", done.text);
        let p = posts(&log.lock().unwrap());
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].0.starts_with("POST /gmail/labels "), "{}", p[0].0);
        assert_eq!(p[0].1["name"], json!("Travel"));
        assert!(p[1].0.starts_with("POST /gmail/messages/batchModify "), "{}", p[1].0);
        // exactly the carded ids: the mail that matched only later is left alone
        assert_eq!(p[1].1["ids"], json!(["m1", "m2", "m3"]));
        assert_eq!(p[1].1["addLabelIds"], json!(["Label_new"]));
        let searches = log.lock().unwrap().iter().filter(|r| r.starts_with("GET /gmail/messages?q=")).count();
        assert_eq!(searches, 1);
    }

    #[tokio::test]
    async fn gmail_delete_of_many_goes_in_batches_on_one_tap() {
        let ids: Vec<String> = (0..120).map(|i| format!("id{i}")).collect();
        let (base, log) = gmail(ids.clone(), (204, "")).await;
        let broker = keep();
        let tool = MailTidyTool::new(
            gmail_auth(&base, &[]),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::default(),
        )
        .with_base(&format!("{base}/gmail"));
        tool.call(json!({"query": "category:promotions newer_than:7d", "action": "delete"}), &ctx()).await.unwrap();
        let req = card(&broker).expect("no card");
        assert!(req.summary.starts_with("Delete 120 messages: move them to the Bin"), "{}", req.summary);
        assert!(req.summary.contains("(and 115 more)"), "{}", req.summary);
        assert!(req.summary.contains("Done in 3 batches of up to 50, all on this one tap."), "{}", req.summary);
        let done = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(done.text.starts_with("Tidied: deleted 120 messages"), "{}", done.text);
        let p = posts(&log.lock().unwrap());
        assert_eq!(p.len(), 3);
        let mut sent: Vec<String> = Vec::new();
        for (_, b) in &p {
            assert_eq!(b["addLabelIds"], json!(["TRASH"]));
            let chunk: Vec<String> = serde_json::from_value(b["ids"].clone()).unwrap();
            assert!(chunk.len() <= 50);
            sent.extend(chunk);
        }
        assert_eq!(sent, ids);
    }

    #[tokio::test]
    async fn gmail_without_the_modify_permission_says_to_connect_again() {
        let (base, log) = gmail(vec!["m1".into()], (403, r#"{"error":{"code":403,"status":"PERMISSION_DENIED","details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#)).await;
        let broker = keep();
        // Known to lack it: told before any card or request.
        let tool = MailTidyTool::new(
            gmail_auth(
                &base,
                &["https://www.googleapis.com/auth/gmail.readonly", "https://www.googleapis.com/auth/gmail.send"],
            ),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::default(),
        )
        .with_base(&format!("{base}/gmail"));
        let out = tool.call(json!({"query": "from:x", "action": "archive"}), &ctx()).await.unwrap();
        assert!(!out.ok);
        assert!(out.text.contains("connect Google again") && out.text.contains("Nothing was changed"), "{}", out.text);
        assert!(out.text.contains(&format!("{base}/auth?")) && out.text.contains("gmail.modify"), "{}", out.text);
        assert!(card(&broker).is_none());
        assert!(log.lock().unwrap().is_empty());

        // Not known: the card goes up, and Google's refusal at the tap says the same.
        let tool = MailTidyTool::new(
            gmail_auth(&base, &[]),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::default(),
        )
        .with_base(&format!("{base}/gmail"));
        tool.call(json!({"query": "from:x", "action": "archive"}), &ctx()).await.unwrap();
        let req = card(&broker).expect("no card");
        let out = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(!out.ok && out.text.contains("connect Google again"), "{}", out.text);
    }

    #[tokio::test]
    async fn gmail_unsubscribe_by_mail_sends_one_short_mail_after_the_tap_and_opens_no_link() {
        let (base, log) = gmail(vec!["u1".into()], (204, "")).await;
        let broker = keep();
        let resolver = StaticResolver::new([("trips.example.com", vec!["127.0.0.1".parse().unwrap()])]);
        let egress = Egress::new(Policy::default(), Arc::new(resolver));
        let tool = MailTidyTool::new(
            gmail_auth(&base, &["https://www.googleapis.com/auth/gmail.send"]),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
            UnsubNet::for_test(egress.clone(), "trips.example.com"),
        )
        .with_base(&format!("{base}/gmail"));
        // unsubscribing changes no label, so a token without gmail.modify still may
        tool.call(json!({"query": "from:trips", "action": "unsubscribe"}), &ctx()).await.unwrap();
        let req = card(&broker).expect("no card");
        assert!(
            req.summary.contains("one mail goes from your address:\nTo: leave@example.com\nSubject: remove me"),
            "{}",
            req.summary
        );
        assert!(posts(&log.lock().unwrap()).is_empty());
        let done = tool.call(req.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(
            done.text.starts_with("Tidied: unsubscribed from 1 list: the unsubscribe mail went to leave@example.com"),
            "{}",
            done.text
        );
        let p = posts(&log.lock().unwrap());
        assert_eq!(p.len(), 1);
        assert!(p[0].0.starts_with("POST /gmail/messages/send "), "{}", p[0].0);
        let mut raw = p[0].1["raw"].as_str().unwrap_or("").replace('-', "+").replace('_', "/");
        while !raw.len().is_multiple_of(4) {
            raw.push('=');
        }
        let raw = String::from_utf8(stick_integrations::base64::decode(&raw).unwrap_or_default()).unwrap_or_default();
        assert!(raw.contains("To: leave@example.com") && raw.contains("Subject: remove me"), "{raw}");
        assert!(egress.records().is_empty(), "a link in the mail was opened: {:?}", egress.records());
    }
}
