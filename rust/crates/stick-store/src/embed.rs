//! Text to a vector, so search can match meaning and not only shared words.
//! Runs a model2vec static model (a word list and one vector per word) in this
//! process: no service, no quota, nothing leaves the box. The model is three
//! files in a folder; without them search falls back to words alone.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

/// A word of more characters than this is not looked up (the BERT limit).
const LONGEST_WORD: usize = 100;

pub struct Embedder {
    vocab: HashMap<String, usize>,
    unknown: usize,
    lowercase: bool,
    dim: usize,
    /// One row per word, each scaled to fill a signed byte.
    rows: Vec<i8>,
    scale: Vec<f32>,
}

/// A vector squeezed to one byte a number, unit length before squeezing.
pub fn pack(v: &[f32]) -> Vec<u8> {
    v.iter().map(|x| (x * 127.0).round().clamp(-127.0, 127.0) as i8 as u8).collect()
}

/// Cosine of a unit vector and a packed one.
pub fn similarity(q: &[f32], packed: &[u8]) -> f32 {
    q.iter().zip(packed).map(|(a, &b)| a * f32::from(b as i8)).sum::<f32>() / 127.0
}

fn punctuation(c: char) -> bool {
    c.is_ascii_punctuation() || matches!(c, '\u{2010}'..='\u{205E}' | '\u{3000}'..='\u{303F}' | '¿' | '¡' | '«' | '»' | '·' | '।' | '॥')
}

fn cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

impl Embedder {
    /// `dir` holds `tokenizer.json` and `model.safetensors`.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        let tokenizer: Value = serde_json::from_slice(&read("tokenizer.json")?).map_err(|e| e.to_string())?;
        let words = tokenizer["model"]["vocab"].as_object().ok_or("tokenizer.json has no word list")?;
        let vocab: HashMap<String, usize> = words
            .iter()
            .filter_map(|(w, i)| Some((w.clone(), usize::try_from(i.as_u64()?).ok()?)))
            .collect();
        let unknown = vocab.get("[UNK]").copied().unwrap_or(usize::MAX);
        let lowercase = tokenizer["normalizer"]["lowercase"].as_bool().unwrap_or(true);

        let file = read("model.safetensors")?;
        let bad = || "model.safetensors is not a model this can read".to_string();
        let head = u64::from_le_bytes(file.get(..8).ok_or_else(bad)?.try_into().map_err(|_| bad())?);
        let head = usize::try_from(head).map_err(|_| bad())?;
        let body = 8usize.checked_add(head).ok_or_else(bad)?;
        let header: Value = serde_json::from_slice(file.get(8..body).ok_or_else(bad)?).map_err(|_| bad())?;
        let table = &header["embeddings"];
        if table["dtype"].as_str() != Some("F32") {
            return Err(bad());
        }
        let size = |v: &Value| v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(bad);
        let (count, dim) = (size(&table["shape"][0])?, size(&table["shape"][1])?);
        let start = body + size(&table["data_offsets"][0])?;
        let length = count.checked_mul(dim).and_then(|n| n.checked_mul(4)).ok_or_else(bad)?;
        let data = file.get(start..start.checked_add(length).ok_or_else(bad)?).ok_or_else(bad)?;
        if dim == 0 || vocab.values().any(|&i| i >= count) {
            return Err(bad());
        }
        let mut rows = Vec::with_capacity(count * dim);
        let mut scale = Vec::with_capacity(count);
        for row in data.chunks_exact(dim * 4) {
            let value = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let most = row.chunks_exact(4).map(|b| value(b).abs()).fold(0.0f32, f32::max);
            let step = if most > 0.0 { most / 127.0 } else { 1.0 };
            rows.extend(row.chunks_exact(4).map(|b| (value(b) / step).round() as i8));
            scale.push(step);
        }
        Ok(Self { vocab, unknown, lowercase, dim, rows, scale })
    }

    /// BERT's splitting: words and punctuation marks, then the longest pieces
    /// the word list knows.
    fn ids(&self, text: &str) -> Vec<usize> {
        let mut words: Vec<String> = Vec::new();
        let mut word = String::new();
        for c in text.chars() {
            if c.is_whitespace() || c.is_control() {
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            } else if punctuation(c) || cjk(c) {
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
                words.push(c.to_string());
            } else if self.lowercase {
                word.extend(c.to_lowercase());
            } else {
                word.push(c);
            }
        }
        words.extend((!word.is_empty()).then_some(word));

        let mut out = Vec::new();
        for word in words {
            let cuts: Vec<usize> = word.char_indices().map(|(i, _)| i).chain([word.len()]).collect();
            if cuts.len() > LONGEST_WORD + 1 {
                continue;
            }
            let mut pieces = Vec::new();
            let mut from = 0;
            while from + 1 < cuts.len() {
                let found = (from + 1..cuts.len()).rev().find_map(|to| {
                    let part = &word[cuts[from]..cuts[to]];
                    let id = if from == 0 {
                        self.vocab.get(part)
                    } else {
                        self.vocab.get(&format!("##{part}"))
                    };
                    id.map(|&id| (id, to))
                });
                let Some((id, to)) = found else {
                    pieces.clear();
                    break;
                };
                pieces.push(id);
                from = to;
            }
            out.extend(pieces.into_iter().filter(|&id| id != self.unknown));
        }
        out
    }

    /// The mean of the words' vectors, at unit length; `None` when no word of
    /// the text is known.
    pub fn embed(&self, text: &str) -> Option<Vec<f32>> {
        let ids = self.ids(text);
        if ids.is_empty() {
            return None;
        }
        let mut sum = vec![0.0f32; self.dim];
        for id in ids {
            let step = self.scale[id];
            for (s, &x) in sum.iter_mut().zip(&self.rows[id * self.dim..(id + 1) * self.dim]) {
                *s += f32::from(x) * step;
            }
        }
        let length = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
        if length <= 0.0 {
            return None;
        }
        sum.iter_mut().for_each(|x| *x /= length);
        Some(sum)
    }
}
