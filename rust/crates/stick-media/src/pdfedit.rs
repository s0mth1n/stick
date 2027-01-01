//! Change a PDF he already has: merge several, keep or delete pages, rotate
//! pages, and fill ordinary form fields. Every function takes the original
//! bytes and returns new bytes; nothing here writes over a file.
//!
//! The page tree is rebuilt flat for every change: attributes a page inherits
//! from its parents (resources, page size, crop box, rotation) are copied onto
//! the page first, so a page looks the same after it moves.

use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::BTreeSet;

/// Most files one merge takes.
pub const MAX_MERGE: usize = 30;

const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

fn load(bytes: &[u8]) -> Result<Document, String> {
    let owned = bytes.to_vec();
    let doc = std::panic::catch_unwind(move || Document::load_mem(&owned))
        .map_err(|_| "the PDF could not be read".to_string())?
        .map_err(|e| format!("the PDF could not be read ({e})"))?;
    if doc.is_encrypted() {
        return Err("the PDF is password-protected, so it can't be changed here".to_string());
    }
    if doc.get_pages().is_empty() {
        return Err("the PDF has no pages".to_string());
    }
    Ok(doc)
}

fn save(doc: &mut Document) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| format!("the PDF could not be written ({e})"))?;
    Ok(out)
}

/// Number of pages in a PDF.
pub fn page_count(bytes: &[u8]) -> Result<u32, String> {
    Ok(load(bytes)?.get_pages().len() as u32)
}

/// The rotation of every page, in order (0, 90, 180 or 270), counting what a
/// page inherits from its parents.
pub fn page_rotations(bytes: &[u8]) -> Result<Vec<i64>, String> {
    let doc = load(bytes)?;
    Ok(doc
        .get_pages()
        .values()
        .map(|id| inherited(&doc, *id, b"Rotate").and_then(|o| o.as_i64().ok()).unwrap_or(0).rem_euclid(360))
        .collect())
}

/// Parse "1-3, 5, 8-", "last" or "all" into 1-based page numbers, in the
/// order given, without repeats.
pub fn parse_pages(spec: &str, count: u32) -> Result<Vec<u32>, String> {
    let spec = spec.trim().to_ascii_lowercase();
    if spec.is_empty() || spec == "all" {
        return Ok((1..=count).collect());
    }
    let num = |s: &str| -> Result<u32, String> {
        let s = s.trim();
        if s == "last" || s == "end" {
            return Ok(count);
        }
        s.parse::<u32>().map_err(|_| format!("\"{s}\" is not a page number"))
    };
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (num(a)?, if b.trim().is_empty() { count } else { num(b)? }),
            None => {
                let n = num(part)?;
                (n, n)
            }
        };
        if a == 0 || b == 0 || a > count || b > count {
            return Err(format!(
                "page {} does not exist: the PDF has {count} page(s)",
                if a == 0 || a > count { a } else { b }
            ));
        }
        let range: Vec<u32> = if a <= b { (a..=b).collect() } else { (b..=a).rev().collect() };
        for n in range {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    if out.is_empty() {
        return Err("no pages were named".to_string());
    }
    Ok(out)
}

/// Split a page spec into its comma-separated groups ("1-3,4-6" -> two files).
/// An empty spec gives one group per page.
pub fn parse_groups(spec: &str, count: u32) -> Result<Vec<Vec<u32>>, String> {
    if spec.trim().is_empty() {
        return Ok((1..=count).map(|n| vec![n]).collect());
    }
    spec.split(',').map(str::trim).filter(|p| !p.is_empty()).map(|g| parse_pages(g, count)).collect()
}

fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut id = page;
    for _ in 0..64 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(v) = dict.get(key) {
            return Some(v);
        }
        id = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

/// Copy inherited attributes onto each page so it no longer needs its parents.
fn materialize(doc: &mut Document, pages: &[ObjectId]) {
    for &pid in pages {
        let mut found: Vec<(&[u8], Object)> = Vec::new();
        for key in INHERITED {
            let own = doc.get_dictionary(pid).map(|d| d.has(key)).unwrap_or(true);
            if !own {
                if let Some(v) = inherited(doc, pid, key) {
                    found.push((key, v.clone()));
                }
            }
        }
        if let Ok(d) = doc.get_dictionary_mut(pid) {
            for (k, v) in found {
                d.set(k.to_vec(), v);
            }
        }
    }
}

/// Point the catalog at one flat page list, drop every old page-tree node and
/// every page left out, then drop what nothing refers to any more.
fn rebuild(doc: &mut Document, keep: &[ObjectId]) -> Result<(), String> {
    let all: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    materialize(doc, &all);
    let old_nodes: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter(|(_, o)| o.as_dict().map(|d| d.has_type(b"Pages")).unwrap_or(false))
        .map(|(id, _)| *id)
        .collect();
    let kept: BTreeSet<ObjectId> = keep.iter().copied().collect();
    for id in all.iter().filter(|id| !kept.contains(id)) {
        // a left-out page's words must not stay in the file
        doc.objects.remove(id);
    }
    for id in old_nodes {
        doc.objects.remove(&id);
    }
    doc.max_id = doc.objects.keys().map(|k| k.0).max().unwrap_or(0).max(doc.max_id);
    let pages_id = doc.new_object_id();
    for &pid in keep {
        doc.get_dictionary_mut(pid).map_err(|e| format!("a page could not be read ({e})"))?.set("Parent", pages_id);
    }
    let mut pages = Dictionary::new();
    pages.set("Type", Object::Name(b"Pages".to_vec()));
    pages.set("Kids", keep.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>());
    pages.set("Count", keep.len() as i64);
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    let root =
        doc.trailer.get(b"Root").and_then(Object::as_reference).map_err(|_| "the PDF has no catalog".to_string())?;
    doc.get_dictionary_mut(root).map_err(|_| "the PDF has no catalog".to_string())?.set("Pages", pages_id);
    doc.prune_objects();
    Ok(())
}

/// A new PDF with only the named pages, in the order given.
pub fn keep_pages(bytes: &[u8], pages: &[u32]) -> Result<Vec<u8>, String> {
    let mut doc = load(bytes)?;
    let map = doc.get_pages();
    let keep: Vec<ObjectId> = pages
        .iter()
        .map(|n| map.get(n).copied().ok_or_else(|| format!("page {n} does not exist")))
        .collect::<Result<_, _>>()?;
    if keep.is_empty() {
        return Err("no pages were named".to_string());
    }
    rebuild(&mut doc, &keep)?;
    save(&mut doc)
}

/// A new PDF without the named pages.
pub fn delete_pages(bytes: &[u8], pages: &[u32]) -> Result<Vec<u8>, String> {
    let mut doc = load(bytes)?;
    let map = doc.get_pages();
    for n in pages {
        if !map.contains_key(n) {
            return Err(format!("page {n} does not exist: the PDF has {} page(s)", map.len()));
        }
    }
    let keep: Vec<ObjectId> = map.iter().filter(|(n, _)| !pages.contains(n)).map(|(_, id)| *id).collect();
    if keep.is_empty() {
        return Err("that would delete every page".to_string());
    }
    rebuild(&mut doc, &keep)?;
    save(&mut doc)
}

/// A new PDF with the named pages turned clockwise by `angle` degrees.
pub fn rotate_pages(bytes: &[u8], pages: &[u32], angle: i64) -> Result<Vec<u8>, String> {
    if angle % 90 != 0 || angle.rem_euclid(360) == 0 {
        return Err("the angle must be 90, 180 or 270 degrees".to_string());
    }
    let mut doc = load(bytes)?;
    let map = doc.get_pages();
    let all: Vec<ObjectId> = map.values().copied().collect();
    materialize(&mut doc, &all);
    for n in pages {
        let id = *map.get(n).ok_or_else(|| format!("page {n} does not exist: the PDF has {} page(s)", map.len()))?;
        let d = doc.get_dictionary_mut(id).map_err(|e| format!("page {n} could not be read ({e})"))?;
        let now = d.get(b"Rotate").and_then(Object::as_i64).unwrap_or(0);
        d.set("Rotate", (now + angle).rem_euclid(360));
    }
    rebuild(&mut doc, &all)?;
    save(&mut doc)
}

/// One PDF with every page of each input, in the order given.
pub fn merge(inputs: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    if inputs.len() < 2 {
        return Err("merging needs at least two PDFs".to_string());
    }
    if inputs.len() > MAX_MERGE {
        return Err(format!("too many files to merge at once (most is {MAX_MERGE})"));
    }
    let mut out = Document::with_version("1.7");
    let mut next_id = 1u32;
    let mut all_pages = Vec::new();
    for (i, bytes) in inputs.iter().enumerate() {
        let mut d = load(bytes).map_err(|e| format!("file {}: {e}", i + 1))?;
        d.renumber_objects_with(next_id);
        let pages: Vec<ObjectId> = d.get_pages().values().copied().collect();
        materialize(&mut d, &pages);
        next_id = d.objects.keys().map(|k| k.0).max().unwrap_or(next_id) + 1;
        for (id, obj) in d.objects {
            let is_tree = obj.as_dict().map(|x| x.has_type(b"Catalog") || x.has_type(b"Pages")).unwrap_or(false);
            if !is_tree {
                out.objects.insert(id, obj);
            }
        }
        all_pages.extend(pages);
    }
    out.max_id = next_id;
    let pages_id = out.new_object_id();
    for &pid in &all_pages {
        out.get_dictionary_mut(pid).map_err(|e| format!("a page could not be read ({e})"))?.set("Parent", pages_id);
    }
    let mut pages = Dictionary::new();
    pages.set("Type", Object::Name(b"Pages".to_vec()));
    pages.set("Kids", all_pages.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>());
    pages.set("Count", all_pages.len() as i64);
    out.objects.insert(pages_id, Object::Dictionary(pages));
    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", pages_id);
    let root = out.add_object(Object::Dictionary(catalog));
    out.trailer.set("Root", root);
    out.prune_objects();
    save(&mut out)
}

// ---------------------------------------------------------------- forms

/// One field of a PDF form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    pub name: String,
    /// text, checkbox, radio, choice, signature or button
    pub kind: String,
    pub value: String,
    /// Other names a person might call it by (its tooltip).
    pub label: String,
    /// Left for him: a signature, or a box that certifies or agrees to something.
    pub his_to_do: bool,
}

/// What a fill did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FillOutcome {
    pub filled: Vec<String>,
    /// Fields he has to fill himself, with the reason.
    pub left: Vec<String>,
    /// Names given that match no field.
    pub unknown: Vec<String>,
}

fn text_of(o: &Object) -> String {
    let Ok(b) = o.as_str() else {
        return o.as_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    };
    if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
        let units: Vec<u16> =
            b[2..].chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        b.iter().map(|&c| c as char).collect()
    }
}

fn pdf_text(s: &str) -> Object {
    if s.is_ascii() {
        Object::string_literal(s.as_bytes().to_vec())
    } else {
        let mut b = vec![0xFE, 0xFF];
        for u in s.encode_utf16() {
            b.extend_from_slice(&u.to_be_bytes());
        }
        Object::String(b, lopdf::StringFormat::Hexadecimal)
    }
}

/// A box that signs, certifies, declares or agrees for him is his to tick.
fn is_his(name: &str, label: &str) -> bool {
    let low = format!("{name} {label}").to_ascii_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    words.iter().any(|w| {
        w.starts_with("sign")
            || w.starts_with("certif")
            || w.starts_with("attest")
            || w.starts_with("declar")
            || w.starts_with("swear")
            || w.starts_with("sworn")
            || w.starts_with("affirm")
            || w.starts_with("agree")
            || w.starts_with("consent")
            || w.starts_with("perjury")
            || *w == "initials"
    })
}

struct RawField {
    id: ObjectId,
    name: String,
    kind: String,
    label: String,
    widgets: Vec<ObjectId>,
}

fn field_kind(doc: &Document, id: ObjectId) -> String {
    let mut cur = Some(id);
    let mut ft = None;
    let mut flags = 0i64;
    for _ in 0..32 {
        let Some(c) = cur else { break };
        let Ok(d) = doc.get_dictionary(c) else { break };
        if ft.is_none() {
            ft = d.get(b"FT").and_then(Object::as_name).ok().map(<[u8]>::to_vec);
        }
        if flags == 0 {
            flags = d.get(b"Ff").and_then(Object::as_i64).unwrap_or(0);
        }
        cur = d.get(b"Parent").and_then(Object::as_reference).ok();
    }
    match ft.as_deref() {
        Some(b"Tx") => "text",
        Some(b"Ch") => "choice",
        Some(b"Sig") => "signature",
        Some(b"Btn") if flags & (1 << 16) != 0 => "button",
        Some(b"Btn") if flags & (1 << 15) != 0 => "radio",
        Some(b"Btn") => "checkbox",
        _ => "unknown",
    }
    .to_string()
}

fn collect_fields(doc: &Document) -> Vec<RawField> {
    let Ok(root) = doc.trailer.get(b"Root").and_then(Object::as_reference) else { return Vec::new() };
    let Ok(cat) = doc.get_dictionary(root) else { return Vec::new() };
    let form = match cat.get(b"AcroForm") {
        Ok(Object::Reference(id)) => doc.get_dictionary(*id).ok(),
        Ok(Object::Dictionary(d)) => Some(d),
        _ => None,
    };
    let Some(form) = form else { return Vec::new() };
    let Ok(fields) = form.get(b"Fields").and_then(|o| doc.dereference(o).map(|(_, o)| o)).and_then(Object::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack: Vec<(ObjectId, String)> =
        fields.iter().rev().filter_map(|o| o.as_reference().ok()).map(|id| (id, String::new())).collect();
    let mut seen = BTreeSet::new();
    while let Some((id, prefix)) = stack.pop() {
        if !seen.insert(id) || seen.len() > 5000 {
            continue;
        }
        let Ok(d) = doc.get_dictionary(id) else { continue };
        let part = d.get(b"T").map(text_of).unwrap_or_default();
        let name = match (prefix.is_empty(), part.is_empty()) {
            (true, _) => part.clone(),
            (false, true) => prefix.clone(),
            (false, false) => format!("{prefix}.{part}"),
        };
        let kids: Vec<ObjectId> = d
            .get(b"Kids")
            .and_then(Object::as_array)
            .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
            .unwrap_or_default();
        // kids with a name of their own are fields; kids without are its widgets
        let (child_fields, widgets): (Vec<ObjectId>, Vec<ObjectId>) =
            kids.iter().partition(|k| doc.get_dictionary(**k).map(|kd| kd.has(b"T")).unwrap_or(false));
        if !child_fields.is_empty() {
            for k in child_fields.into_iter().rev() {
                stack.push((k, name.clone()));
            }
            continue;
        }
        let widgets = if widgets.is_empty() { vec![id] } else { widgets };
        let label = d.get(b"TU").map(text_of).unwrap_or_default();
        out.push(RawField { id, kind: field_kind(doc, id), name, label, widgets });
    }
    out
}

/// The fields of a PDF form; empty when it has none.
pub fn list_fields(bytes: &[u8]) -> Result<Vec<FormField>, String> {
    let doc = load(bytes)?;
    Ok(collect_fields(&doc)
        .into_iter()
        .map(|f| {
            let value = doc.get_dictionary(f.id).ok().and_then(|d| d.get(b"V").ok()).map(text_of).unwrap_or_default();
            let his = f.kind == "signature" || is_his(&f.name, &f.label);
            FormField { name: f.name, kind: f.kind, value, label: f.label, his_to_do: his }
        })
        .collect())
}

fn on_state(doc: &Document, widget: ObjectId) -> Option<Vec<u8>> {
    let d = doc.get_dictionary(widget).ok()?;
    let ap = doc.dereference(d.get(b"AP").ok()?).ok()?.1.as_dict().ok()?;
    let n = doc.dereference(ap.get(b"N").ok()?).ok()?.1.as_dict().ok()?;
    n.iter().map(|(k, _)| k.clone()).find(|k| k.as_slice() != b"Off")
}

fn truthy(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "yes" | "y" | "true" | "on" | "checked" | "tick" | "ticked" | "x" | "1" => Some(true),
        "no" | "n" | "false" | "off" | "unchecked" | "" | "0" => Some(false),
        _ => None,
    }
}

/// Fill ordinary fields. A signature field, a box that certifies or agrees to
/// something, and a push button are left for him and listed in `left`.
/// Fails when nothing could be filled, so no unchanged file is handed back.
pub fn fill_fields(bytes: &[u8], values: &[(String, String)]) -> Result<(Vec<u8>, FillOutcome), String> {
    let mut doc = load(bytes)?;
    let fields = collect_fields(&doc);
    if fields.is_empty() {
        return Err("this PDF has no form fields to fill".to_string());
    }
    let mut outcome = FillOutcome::default();
    for (want, value) in values {
        let w = want.trim().to_lowercase();
        let hit = fields
            .iter()
            .find(|f| f.name.to_lowercase() == w)
            .or_else(|| fields.iter().find(|f| f.name.rsplit('.').next().unwrap_or("").to_lowercase() == w))
            .or_else(|| fields.iter().find(|f| !f.label.is_empty() && f.label.to_lowercase() == w));
        let Some(f) = hit else {
            outcome.unknown.push(want.clone());
            continue;
        };
        if f.kind == "signature" {
            outcome.left.push(format!("{} (a signature field: yours to sign)", f.name));
            continue;
        }
        if is_his(&f.name, &f.label) {
            outcome.left.push(format!("{} (it signs, certifies or agrees to something for you)", f.name));
            continue;
        }
        match f.kind.as_str() {
            "text" | "choice" => {
                if let Ok(d) = doc.get_dictionary_mut(f.id) {
                    d.set("V", pdf_text(value));
                }
                if f.kind == "text" {
                    // a stale picture of the old value would hide the new one
                    for w in &f.widgets {
                        if let Ok(d) = doc.get_dictionary_mut(*w) {
                            d.remove(b"AP");
                        }
                    }
                }
                outcome.filled.push(format!("{}: {value}", f.name));
            }
            "checkbox" | "radio" => {
                let chosen: Option<Vec<u8>>;
                let mut widget_states = Vec::new();
                for w in &f.widgets {
                    let on = on_state(&doc, *w);
                    widget_states.push((*w, on));
                }
                if f.kind == "checkbox" {
                    match truthy(value) {
                        Some(true) => {
                            chosen = widget_states.iter().find_map(|(_, s)| s.clone()).or(Some(b"Yes".to_vec()))
                        }
                        Some(false) => chosen = Some(b"Off".to_vec()),
                        None => {
                            outcome.left.push(format!("{} (a tick box: say yes or no)", f.name));
                            continue;
                        }
                    }
                } else {
                    let v = value.trim().to_lowercase();
                    chosen = widget_states
                        .iter()
                        .filter_map(|(_, s)| s.clone())
                        .find(|s| String::from_utf8_lossy(s).to_lowercase() == v);
                    if chosen.is_none() {
                        let opts: Vec<String> = widget_states
                            .iter()
                            .filter_map(|(_, s)| s.as_ref().map(|s| String::from_utf8_lossy(s).into_owned()))
                            .collect();
                        outcome.left.push(format!("{} (choices are: {})", f.name, opts.join(", ")));
                        continue;
                    }
                }
                let state = chosen.unwrap_or_else(|| b"Off".to_vec());
                if let Ok(d) = doc.get_dictionary_mut(f.id) {
                    d.set("V", Object::Name(state.clone()));
                }
                for (w, on) in widget_states {
                    let s = if on.as_ref() == Some(&state) { state.clone() } else { b"Off".to_vec() };
                    if let Ok(d) = doc.get_dictionary_mut(w) {
                        d.set("AS", Object::Name(s));
                    }
                }
                outcome.filled.push(format!("{}: {}", f.name, String::from_utf8_lossy(&state)));
            }
            _ => outcome.left.push(format!("{} (a {} field, not filled)", f.name, f.kind)),
        }
    }
    if outcome.filled.is_empty() {
        let mut why = Vec::new();
        if !outcome.unknown.is_empty() {
            let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).take(40).collect();
            why.push(format!(
                "no field is called {} (the fields are: {})",
                outcome.unknown.join(", "),
                names.join(", ")
            ));
        }
        if !outcome.left.is_empty() {
            why.push(format!("left for you: {}", outcome.left.join("; ")));
        }
        return Err(format!("nothing was filled: {}", why.join("; ")));
    }
    // viewers redraw the fields from their new values
    let root =
        doc.trailer.get(b"Root").and_then(Object::as_reference).map_err(|_| "the PDF has no catalog".to_string())?;
    let form_ref = doc.get_dictionary(root).ok().and_then(|c| c.get(b"AcroForm").ok().cloned());
    match form_ref {
        Some(Object::Reference(id)) => {
            if let Ok(d) = doc.get_dictionary_mut(id) {
                d.set("NeedAppearances", true);
            }
        }
        Some(Object::Dictionary(mut d)) => {
            d.set("NeedAppearances", true);
            if let Ok(c) = doc.get_dictionary_mut(root) {
                c.set("AcroForm", Object::Dictionary(d));
            }
        }
        _ => {}
    }
    Ok((save(&mut doc)?, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_specs_read_the_way_people_write_them() {
        assert_eq!(parse_pages("1-3, 5", 6).unwrap(), vec![1, 2, 3, 5]);
        assert_eq!(parse_pages("4-", 6).unwrap(), vec![4, 5, 6]);
        assert_eq!(parse_pages("last", 6).unwrap(), vec![6]);
        assert_eq!(parse_pages("", 3).unwrap(), vec![1, 2, 3]);
        assert!(parse_pages("7", 6).is_err());
        assert!(parse_pages("0", 6).is_err());
        assert_eq!(parse_groups("1-2,3", 3).unwrap(), vec![vec![1, 2], vec![3]]);
        assert_eq!(parse_groups("", 2).unwrap(), vec![vec![1], vec![2]]);
    }

    #[test]
    fn boxes_that_sign_or_certify_are_his() {
        assert!(is_his("Signature1", ""));
        assert!(is_his("cb_3", "I certify the above is true"));
        assert!(is_his("agree_terms", ""));
        assert!(!is_his("first_name", "First name"));
        assert!(!is_his("initial_deposit", ""));
    }
}
