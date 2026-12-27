//! One thought sent as several messages is answered once: a second line typed
//! after the first, the pictures of an album, a paste Telegram cut in pieces,
//! a handful of forwards.

use stick_core::types::AttachmentKind;
use stick_core::{InboundEvent, InboundKind};

/// Messages sent further apart than this are separate.
const ONE_THOUGHT_S: f64 = 20.0;
/// How long a message that is plainly not the whole thing waits for the rest.
pub(crate) const MORE_COMING_S: f64 = 1.5;
/// Telegram cuts a longer paste near its limit of 4096 characters.
const CUT_PASTE_CHARS: usize = 3_900;
/// What is answered at once still has to fit a model.
const MOST_CHARS: usize = 24_000;
const MOST_MESSAGES: usize = 12;

/// Whether `next` carries on what the messages in `held` began.
pub(crate) fn carries_on(held: &[&InboundEvent], next: &InboundEvent) -> bool {
    let Some(last) = held.last() else { return false };
    let voice = |e: &InboundEvent| e.attachment.as_ref().is_some_and(|a| a.kind == AttachmentKind::Voice);
    let chars: usize = held.iter().map(|e| e.text.chars().count()).sum::<usize>() + next.text.chars().count();
    matches!(last.kind, InboundKind::Message)
        && matches!(next.kind, InboundKind::Message)
        && next.chat_id > 0
        && (next.chat_id, next.from_id, next.thread_id) == (last.chat_id, last.from_id, last.thread_id)
        && !last.edited
        && !next.edited
        && next.reply_to_mid.is_none()
        && next.is_forwarded() == last.is_forwarded()
        && !voice(last)
        && !voice(next)
        && matches!((last.ts, next.ts), (Some(a), Some(b)) if (b - a).abs() <= ONE_THOUGHT_S)
        && held.len() < MOST_MESSAGES
        && chars <= MOST_CHARS
}

/// How long a plain message waits, while nothing else runs, in case a second
/// line follows it: he chose a short wait over two replies to one thought.
pub(crate) const SETTLE_S: f64 = 1.0;

/// How long the newest waiting message is held before its turn starts, or
/// `None` for one that goes at once (a button, a group, a voice note).
pub(crate) fn hold_for(ev: &InboundEvent) -> Option<f64> {
    if unfinished(ev) {
        return Some(MORE_COMING_S);
    }
    let voice = ev.attachment.as_ref().is_some_and(|a| a.kind == AttachmentKind::Voice);
    (matches!(ev.kind, InboundKind::Message) && ev.chat_id > 0 && !ev.edited && !voice).then_some(SETTLE_S)
}

/// Whether more is very likely on its way: a picture or file (albums arrive
/// one by one), a forward, a cut paste, or a line that trails off.
pub(crate) fn unfinished(ev: &InboundEvent) -> bool {
    let text = ev.text.trim_end();
    matches!(ev.kind, InboundKind::Message)
        && ev.chat_id > 0
        && (ev.attachment.as_ref().is_some_and(|a| a.kind != AttachmentKind::Voice)
            || ev.is_forwarded()
            || text.chars().count() >= CUT_PASTE_CHARS
            || text.ends_with(':')
            || text.ends_with(','))
}

/// The messages as one. Attachments have been read already; `bare` is the
/// stand-in text of a picture sent without words.
pub(crate) fn merge(parts: Vec<InboundEvent>, bare: &str) -> Option<InboundEvent> {
    let origins: Vec<Option<String>> = parts.iter().map(|p| p.forwarded_from.clone()).collect();
    let mixed = origins.windows(2).any(|w| w[0] != w[1]);
    let worded = parts.iter().any(|p| !p.text.trim().is_empty() && p.text.trim() != bare);
    let mut lines: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();
    for part in &parts {
        let said = part.text.trim();
        if !said.is_empty() && !(said == bare && (worded || lines.iter().any(|l| l == bare))) {
            match part.forwarded_from.as_deref().filter(|_| mixed) {
                Some(who) => lines.push(format!("From {who}: {said}")),
                None => lines.push(said.to_string()),
            }
        }
        if let Some(a) = part.attachment.as_ref() {
            if !a.note.is_empty() {
                notes.push(a.note.clone());
            }
            if !a.image.is_empty() {
                images.push(a.image.clone());
            }
        }
    }
    let attachment = parts.iter().find_map(|p| p.attachment.clone()).map(|mut a| {
        a.note = notes.join("\n\n");
        // A data URL holds no line break, so one parts the pictures.
        a.image = images.join("\n");
        a
    });
    let mut whole = parts.into_iter().last()?;
    whole.text = lines.join("\n");
    whole.attachment = attachment;
    if mixed {
        whole.forwarded_from = Some("several people".to_string());
    }
    Some(whole)
}

#[cfg(test)]
mod tests {
    use super::{carries_on, merge, unfinished};
    use stick_core::{InboundEvent, InboundKind};

    fn said(mid: i64, text: &str, ts: f64) -> InboundEvent {
        InboundEvent {
            update_id: mid,
            kind: InboundKind::Message,
            message_id: Some(mid),
            chat_id: 1,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 1,
            from_name: String::new(),
            text: text.to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: Some(ts),
            attachment: None,
        }
    }

    #[test]
    fn only_messages_close_together_from_him_carry_on() {
        let first = said(1, "find me a flat in Baner", 100.0);
        assert!(carries_on(&[&first], &said(2, "under 30k", 110.0)));
        assert!(!carries_on(&[&first], &said(2, "under 30k", 200.0)));
        let mut reply = said(2, "under 30k", 101.0);
        reply.reply_to_mid = Some(9);
        assert!(!carries_on(&[&first], &reply));
        let mut forward = said(2, "rent is due", 101.0);
        forward.forwarded_from = Some("Ravi".to_string());
        assert!(!carries_on(&[&first], &forward));
        assert!(unfinished(&said(1, "translate this:", 0.0)));
        assert!(!unfinished(&first));
    }

    #[test]
    fn the_pictures_of_an_album_go_to_the_model_together() {
        let photo = |mid: i64, caption: &str| {
            let mut e = said(mid, caption, 100.0);
            e.attachment = Some(stick_core::types::Attachment {
                kind: stick_core::types::AttachmentKind::Photo,
                file_id: mid.to_string(),
                name: "a.jpg".to_string(),
                mime: "image/jpeg".to_string(),
                size: 1,
                duration_s: 0,
                note: format!("picture {mid}"),
                image: format!("data:{mid}"),
            });
            e
        };
        let whole = merge(vec![photo(1, "which is nicer?"), photo(2, "(bare)")], "(bare)").unwrap();
        assert_eq!(whole.text, "which is nicer?");
        let seen = whole.attachment.unwrap();
        assert_eq!(seen.image, "data:1\ndata:2");
        assert_eq!(seen.note, "picture 1\n\npicture 2");
    }

    #[test]
    fn forwards_from_two_people_keep_their_names() {
        let mut a = said(1, "come at 5", 100.0);
        a.forwarded_from = Some("Ravi".to_string());
        let mut b = said(2, "no, 6", 101.0);
        b.forwarded_from = Some("Meera".to_string());
        let whole = merge(vec![a, b], "?").unwrap();
        assert_eq!(whole.text, "From Ravi: come at 5\nFrom Meera: no, 6");
        assert_eq!(whole.forwarded_from.as_deref(), Some("several people"));
        assert_eq!(whole.message_id, Some(2));
    }
}
