//! The Fernet format (AES-128-CBC with HMAC-SHA256), so the secret store the
//! Python build encrypted can be read and written back. The token layout is
//! version 0x80, 8 bytes of time, a 16-byte IV, the ciphertext, then the MAC.

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::engine::general_purpose::URL_SAFE;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

const VERSION: u8 = 0x80;
const HEADER: usize = 1 + 8 + 16;
const MAC_LEN: usize = 32;

/// `key` is the key file's text: 32 bytes in URL-safe base64.
fn split_key(key: &[u8]) -> Option<([u8; 16], [u8; 16])> {
    let raw = URL_SAFE.decode(key).ok()?;
    if raw.len() != 32 {
        return None;
    }
    let mut sign = [0u8; 16];
    let mut enc = [0u8; 16];
    sign.copy_from_slice(&raw[..16]);
    enc.copy_from_slice(&raw[16..]);
    Some((sign, enc))
}

pub fn new_key() -> Option<String> {
    Some(URL_SAFE.encode(crate::crypto::random_bytes(32).ok()?))
}

pub fn encrypt(key: &[u8], plain: &[u8], now: u64) -> Option<String> {
    let (sign, enc) = split_key(key)?;
    let iv: [u8; 16] = crate::crypto::random_bytes(16).ok()?.try_into().ok()?;
    let mut token = vec![VERSION];
    token.extend_from_slice(&now.to_be_bytes());
    token.extend_from_slice(&iv);
    token.extend(cbc::Encryptor::<aes::Aes128>::new(&enc.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(plain));
    let mut mac = Hmac::<Sha256>::new_from_slice(&sign).ok()?;
    mac.update(&token);
    token.extend_from_slice(&mac.finalize().into_bytes());
    Some(URL_SAFE.encode(token))
}

/// A Fernet key made from a password he chose (PBKDF2-HMAC-SHA256, RFC
/// 8018), so a backup can be opened again with the password alone. `salt`
/// is random per backup and kept beside it; it is not a secret.
pub fn key_from_password(password: &str, salt: &[u8], rounds: u32) -> String {
    let mut out = [0u8; 32];
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mac = Hmac::<Sha256>::new_from_slice(password.as_bytes()).expect("hmac takes any key length");
    let mut u = {
        let mut m = mac.clone();
        m.update(&block);
        m.finalize().into_bytes()
    };
    out.copy_from_slice(&u);
    for _ in 1..rounds.max(1) {
        let mut m = mac.clone();
        m.update(&u);
        u = m.finalize().into_bytes();
        for (o, b) in out.iter_mut().zip(u.iter()) {
            *o ^= b;
        }
    }
    URL_SAFE.encode(out)
}

/// None for a wrong key or an altered token.
pub fn decrypt(key: &[u8], token: &str) -> Option<Vec<u8>> {
    let (sign, enc) = split_key(key)?;
    let raw = URL_SAFE.decode(token.trim()).ok()?;
    if raw.len() < HEADER + 16 + MAC_LEN || raw[0] != VERSION {
        return None;
    }
    let (signed, tag) = raw.split_at(raw.len() - MAC_LEN);
    let mut mac = Hmac::<Sha256>::new_from_slice(&sign).ok()?;
    mac.update(signed);
    mac.verify_slice(tag).ok()?;
    let iv: [u8; 16] = signed[9..HEADER].try_into().ok()?;
    cbc::Decryptor::<aes::Aes128>::new(&enc.into(), &iv.into()).decrypt_padded_vec_mut::<Pkcs7>(&signed[HEADER..]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made by Python's `cryptography` with a made-up key and value.
    const KEY: &[u8] = b"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const TOKEN: &str = "gAAAAABrLvea-xkYG-mlUSTA2H3JNeYbuFbBZnIjrV6OIzBYK21mpt73w9BovC706z_Q4_V_vlUCNOf18S6BTsMNaqDZ2Kdkkk_HdY4RnzVdIEE8zhhF21M6fRUt_d0WKYUmzOHJuYLr8elpMptSJSWG9nxKkxMr6Q==";

    #[test]
    fn reads_what_python_wrote_and_refuses_what_was_changed() {
        let plain = decrypt(KEY, TOKEN).expect("python's token");
        assert!(String::from_utf8(plain).unwrap().contains("made-up-value"));
        let mut altered = TOKEN.to_string();
        altered.replace_range(30..31, if &TOKEN[30..31] == "A" { "B" } else { "A" });
        assert!(decrypt(KEY, &altered).is_none());
        assert!(decrypt(new_key().unwrap().as_bytes(), TOKEN).is_none());
        let again = encrypt(KEY, b"round trip", 1).unwrap();
        assert_eq!(decrypt(KEY, &again).unwrap(), b"round trip");
    }

    /// RFC 7914 section 11's PBKDF2-HMAC-SHA256 vector ("passwd", "salt", 1
    /// round), so a password opens the same backup anywhere.
    #[test]
    fn a_password_makes_the_known_key_and_opens_what_it_locked() {
        let raw = URL_SAFE.decode(key_from_password("passwd", b"salt", 1)).unwrap();
        assert_eq!(crate::crypto::hex_encode(&raw), "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc");
        let key = key_from_password("made-up words", b"0123456789abcdef", 1000);
        let token = encrypt(key.as_bytes(), b"notes", 1).unwrap();
        assert_eq!(
            decrypt(key_from_password("made-up words", b"0123456789abcdef", 1000).as_bytes(), &token).unwrap(),
            b"notes"
        );
        assert!(decrypt(key_from_password("other words", b"0123456789abcdef", 1000).as_bytes(), &token).is_none());
    }
}
