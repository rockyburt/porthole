//! `mobile_app`'s webhook encryption: NaCl's `crypto_secretbox` (XSalsa20-Poly1305), as PyNaCl's `SecretBox`.
//!
//! - The payload is the JSON of the webhook's `data`, encrypted, and sent base64 as `encrypted_data`: the
//!   24-byte nonce, then the box (Poly1305 tag, then ciphertext), as PyNaCl's `encrypt` gives them.
//! - The key is the registration's `secret`, 64 hex digits, hex-decoded ([`KeyForm::Hex`]).
//! - Until HA has once decrypted a payload with that key it also answers with the legacy key: the secret's
//!   first 32 UTF-8 bytes, used raw ([`KeyForm::Legacy`]). [`decrypt`] tries the hex key, then the legacy one.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crypto_secretbox::aead::{Aead, AeadCore, KeyInit, OsRng};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};

const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyForm {
    /// The secret hex-decoded: what HA uses once a payload decrypts with it.
    Hex,
    /// The secret's UTF-8 bytes, cut or padded with NULs to 32: HA's original scheme.
    Legacy,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("the registration secret isn't 64 hex digits")]
    BadSecret,
    #[error("encrypted_data isn't base64")]
    BadBase64,
    #[error("encrypted_data doesn't decrypt with the registration secret")]
    Decrypt,
}

fn cipher(secret: &str, form: KeyForm) -> Result<XSalsa20Poly1305, CryptoError> {
    let bytes: [u8; KEY_LEN] = match form {
        KeyForm::Hex => {
            let raw = hex::decode(secret.trim()).map_err(|_| CryptoError::BadSecret)?;
            raw.try_into().map_err(|_| CryptoError::BadSecret)?
        }
        KeyForm::Legacy => {
            let mut key = [0u8; KEY_LEN];
            let raw = secret.as_bytes();
            let n = raw.len().min(KEY_LEN);
            key[..n].copy_from_slice(&raw[..n]);
            key
        }
    };
    Ok(XSalsa20Poly1305::new(Key::from_slice(&bytes)))
}

/// `plaintext` encrypted with the hex key and a fresh random nonce, base64.
pub fn encrypt(secret: &str, plaintext: &[u8]) -> Result<String, CryptoError> {
    let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
    seal(secret, KeyForm::Hex, &nonce, plaintext)
}

fn seal(
    secret: &str,
    form: KeyForm,
    nonce: &Nonce,
    plaintext: &[u8],
) -> Result<String, CryptoError> {
    let boxed = cipher(secret, form)?
        .encrypt(nonce, plaintext)
        // Encrypting into a Vec can't fail: there's no buffer to run out of.
        .map_err(|_| CryptoError::Decrypt)?;
    let mut out = Vec::with_capacity(NONCE_LEN + boxed.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&boxed);
    Ok(BASE64.encode(out))
}

/// `encrypted_data` decrypted: with the hex key, else the legacy key.
pub fn decrypt(secret: &str, encrypted: &str) -> Result<Vec<u8>, CryptoError> {
    let raw = BASE64
        .decode(encrypted.trim())
        .map_err(|_| CryptoError::BadBase64)?;
    if raw.len() < NONCE_LEN {
        return Err(CryptoError::Decrypt);
    }
    let (nonce, boxed) = raw.split_at(NONCE_LEN);
    let nonce = Nonce::from_slice(nonce);
    for form in [KeyForm::Hex, KeyForm::Legacy] {
        let Ok(cipher) = cipher(secret, form) else {
            continue;
        };
        if let Ok(plain) = cipher.decrypt(nonce, boxed) {
            return Ok(plain);
        }
    }
    Err(CryptoError::Decrypt)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    // Made with PyNaCl, as HA does: SecretBox(SECRET.encode(), encoder=HexEncoder)
    // .encrypt(b'{"hello": "porthole"}', nonce=bytes(range(24)), encoder=Base64Encoder)
    const PYNACL_HEX: &str =
        "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXW4YFlpKwR++nGObbJsuxulrP96Hy8J2FxHhEYwCd2/ptOVaQYQ==";
    // SecretBox(SECRET.encode()[:32].ljust(32, b"\0")).encrypt(b'{"legacy": true}', nonce=bytes(range(24)), ...)
    const PYNACL_LEGACY: &str =
        "AAECAwQFBgcICQoLDA0ODxAREhMUFRYX+Hnts5Cosn2CS1dmgvmYphA+YFlPH7DOwu3AYNygk28=";

    fn counting_nonce() -> Nonce {
        let bytes: Vec<u8> = (0..24).collect();
        *Nonce::from_slice(&bytes)
    }

    #[test]
    fn seals_as_pynacl_does() {
        let sealed = seal(
            SECRET,
            KeyForm::Hex,
            &counting_nonce(),
            br#"{"hello": "porthole"}"#,
        )
        .unwrap();
        assert_eq!(sealed, PYNACL_HEX);
        let legacy = seal(
            SECRET,
            KeyForm::Legacy,
            &counting_nonce(),
            br#"{"legacy": true}"#,
        )
        .unwrap();
        assert_eq!(legacy, PYNACL_LEGACY);
    }

    #[test]
    fn opens_both_key_forms() {
        assert_eq!(
            decrypt(SECRET, PYNACL_HEX).unwrap(),
            br#"{"hello": "porthole"}"#
        );
        assert_eq!(
            decrypt(SECRET, PYNACL_LEGACY).unwrap(),
            br#"{"legacy": true}"#
        );
    }

    #[test]
    fn round_trip_with_random_nonces() {
        let a = encrypt(SECRET, b"same").unwrap();
        let b = encrypt(SECRET, b"same").unwrap();
        assert_ne!(a, b, "a fresh nonce each time");
        assert_eq!(decrypt(SECRET, &a).unwrap(), b"same");
    }

    #[test]
    fn refuses_what_it_should() {
        assert_eq!(encrypt("not hex", b"x"), Err(CryptoError::BadSecret));
        assert_eq!(encrypt("abcd", b"x"), Err(CryptoError::BadSecret));
        assert_eq!(decrypt(SECRET, "%%%"), Err(CryptoError::BadBase64));
        assert_eq!(decrypt(SECRET, "AAEC"), Err(CryptoError::Decrypt));
        let other = "ff".repeat(32);
        assert_eq!(decrypt(&other, PYNACL_HEX), Err(CryptoError::Decrypt));
        let mut tampered = BASE64.decode(PYNACL_HEX).unwrap();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(
            decrypt(SECRET, &BASE64.encode(tampered)),
            Err(CryptoError::Decrypt)
        );
    }
}
