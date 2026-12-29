//! Devanagari script detection mirroring `backend/stick/translit.py`.
//! shortcut: `indic-transliteration` is not in the offline Cargo workspace, so
//! `to_latin` returns the input unchanged while `has_devanagari` remains exact.

pub fn has_devanagari(text: &str) -> bool {
    text.chars().any(|c| ('\u{0900}'..='\u{097f}').contains(&c))
}

/// The Latin form of a transcript, or the text unchanged when it already is
/// Latin. Everything behind a voice note (dates, names, tool arguments) reads
/// Latin. The inherent "a" Hindi does not pronounce at the end of a word is
/// left out.
pub fn to_latin(text: &str) -> String {
    if !has_devanagari(text) {
        return text.to_string();
    }
    let mut out = String::new();
    // Where the current word starts, and whether its last sound is the
    // unwritten "a" of a bare consonant.
    let (mut word, mut bare) = (0usize, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(mut sound) = consonant(c) {
            if chars.next_if_eq(&'\u{093c}').is_some() {
                sound = dotted(c).unwrap_or(sound);
            }
            out.push_str(sound);
            bare = false;
            match chars.peek().copied() {
                Some('\u{094d}') => {
                    chars.next();
                }
                Some(next) if matra(next).is_some() => {}
                _ => {
                    out.push('a');
                    bare = true;
                }
            }
            continue;
        }
        if let Some(sound) = matra(c).or_else(|| other(c)) {
            out.push_str(sound);
            bare = false;
            continue;
        }
        // The full stop of a Devanagari sentence ends a word like any other.
        let c = if matches!(c, '\u{0964}' | '\u{0965}') { '.' } else { c };
        if ('\u{0900}'..='\u{097f}').contains(&c) {
            continue;
        }
        if !c.is_alphanumeric() {
            end_word(&mut out, word, bare);
        }
        out.push(c);
        if !c.is_alphanumeric() {
            word = out.len();
        }
        bare = false;
    }
    end_word(&mut out, word, bare);
    out
}

fn end_word(out: &mut String, start: usize, bare: bool) {
    if bare && out.len().saturating_sub(start) > 2 {
        out.pop();
    }
}

fn consonant(c: char) -> Option<&'static str> {
    Some(match c {
        'क' => "k",
        'ख' => "kh",
        'ग' => "g",
        'घ' => "gh",
        'ङ' | 'ञ' | 'ण' | 'न' => "n",
        'च' => "ch",
        'छ' => "chh",
        'ज' => "j",
        'झ' => "jh",
        'ट' | 'त' => "t",
        'ठ' | 'थ' => "th",
        'ड' | 'द' => "d",
        'ढ' | 'ध' => "dh",
        'प' => "p",
        'फ' => "ph",
        'ब' => "b",
        'भ' => "bh",
        'म' => "m",
        'य' => "y",
        'र' => "r",
        'ल' | 'ळ' => "l",
        'व' => "v",
        'श' | 'ष' => "sh",
        'स' => "s",
        'ह' => "h",
        '\u{0958}' => "q",
        '\u{0959}' => "kh",
        '\u{095a}' => "g",
        '\u{095b}' => "z",
        '\u{095c}' => "r",
        '\u{095d}' => "rh",
        '\u{095e}' => "f",
        '\u{095f}' => "y",
        _ => return None,
    })
}

/// A consonant with the dot under it.
fn dotted(c: char) -> Option<&'static str> {
    Some(match c {
        'क' => "q",
        'ज' => "z",
        'ड' => "r",
        'ढ' => "rh",
        'फ' => "f",
        _ => return None,
    })
}

fn matra(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{093e}' => "a",
        '\u{093f}' | '\u{0940}' => "i",
        '\u{0941}' | '\u{0942}' => "u",
        '\u{0943}' => "ri",
        '\u{0945}' | '\u{0947}' => "e",
        '\u{0948}' => "ai",
        '\u{0949}' | '\u{094b}' => "o",
        '\u{094c}' => "au",
        _ => return None,
    })
}

/// Independent vowels, nasal and breath marks, digits and the full stop.
fn other(c: char) -> Option<&'static str> {
    Some(match c {
        'अ' | 'आ' => "a",
        'इ' | 'ई' => "i",
        'उ' | 'ऊ' => "u",
        'ऋ' => "ri",
        'ऍ' | 'ए' => "e",
        'ऐ' => "ai",
        'ऑ' | 'ओ' => "o",
        'औ' => "au",
        '\u{0901}' | '\u{0902}' => "n",
        '\u{0903}' => "h",
        '०' => "0",
        '१' => "1",
        '२' => "2",
        '३' => "3",
        '४' => "4",
        '५' => "5",
        '६' => "6",
        '७' => "7",
        '८' => "8",
        '९' => "9",
        _ => return None,
    })
}

#[cfg(test)]
mod latin_tests {
    use super::to_latin;

    #[test]
    fn devanagari_comes_back_as_the_latin_he_would_type() {
        assert_eq!(to_latin("कल दोपहर मीटिंग है।"), "kal dopahar miting hai.");
        assert_eq!(to_latin("मेरा ५ बजे call, न?"), "mera 5 baje call, na?");
        assert_eq!(to_latin("ज़रूर पढ़ो"), "zarur parho");
        assert_eq!(to_latin("already Latin"), "already Latin");
    }
}
