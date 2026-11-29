//! How the app's service wants its requests signed and encrypted once
//! someone is signed in. All of it is the service's own scheme, read from
//! Tuya's open-source SDK (`tuya_sharing/customerapi.py`, see the module
//! docs of [`crate::account`]); TLS is what protects the connection.
//!
//! For one request with a fresh request ID `rid`:
//!
//! ```text
//! hash_key = hex(MD5(rid ‖ refresh_token))
//! secret   = first 16 hex characters of hex(HMAC-SHA256(key = rid, message = hash_key))
//! encdata  = base64(nonce) ‖ base64(AES-128-GCM(secret, nonce, JSON))      (nonce: 12 characters)
//! X-sign   = hex(HMAC-SHA256(key = hash_key,
//!                message = "X-appKey=…||X-requestId=…||X-time=…||X-token=…" ‖ query encdata ‖ body encdata))
//! answer   = base64(nonce ‖ AES-128-GCM(secret, nonce, JSON))
//! ```
//!
//! Headers with an empty value (`X-sid` always is) are left out of the
//! signed text. The `secret`'s 16 characters are used as the AES key as
//! they are (ASCII).

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use md5::{Digest, Md5};

use crate::crypto::{self, CryptoError, GCM_NONCE_LEN, Key};

/// The characters the SDK draws its nonces from.
const NONCE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTWXYZabcdefhijkmnprstwxyz2345678";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a String cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// A request ID in the shape the SDK sends (a random UUID, version 4).
pub(crate) fn request_id() -> Result<String, CryptoError> {
    let mut bytes: [u8; 16] = crypto::random()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let text = hex(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..]
    ))
}

/// `hex(MD5(request ID ‖ refresh token))`: the key requests are signed
/// with. MD5 because the service says so.
pub(crate) fn hash_key(request_id: &str, refresh_token: &str) -> String {
    let mut md5 = Md5::new();
    md5.update(request_id.as_bytes());
    md5.update(refresh_token.as_bytes());
    hex(&md5.finalize())
}

/// The AES key of one request and its answer.
pub(crate) fn secret(request_id: &str, hash_key: &str) -> Key {
    let digest = crypto::hmac_sha256(request_id.as_bytes(), &[hash_key.as_bytes()]);
    let text = hex(&digest[..8]);
    let mut key = [0; 16];
    key.copy_from_slice(text.as_bytes());
    key
}

/// Twelve random characters.
pub(crate) fn nonce() -> Result<[u8; GCM_NONCE_LEN], CryptoError> {
    let random: [u8; GCM_NONCE_LEN] = crypto::random()?;
    Ok(random.map(|byte| NONCE_ALPHABET[usize::from(byte) % NONCE_ALPHABET.len()]))
}

/// `encdata` for a request's parameters or body.
pub(crate) fn encrypt(
    plain: &str,
    secret: &Key,
    nonce: &[u8; GCM_NONCE_LEN],
) -> Result<String, CryptoError> {
    let sealed = crypto::gcm_encrypt(secret, nonce, &[], plain.as_bytes())?;
    Ok(BASE64.encode(nonce) + &BASE64.encode(sealed))
}

/// The `result` of an answer.
pub(crate) fn decrypt(result: &str, secret: &Key) -> Result<Vec<u8>, CryptoError> {
    let raw = BASE64
        .decode(result.trim())
        .map_err(|_| CryptoError::Authentication)?;
    let (nonce, sealed) = raw
        .split_first_chunk::<GCM_NONCE_LEN>()
        .ok_or(CryptoError::Authentication)?;
    crypto::gcm_decrypt(secret, nonce, &[], sealed)
}

/// `X-sign`. `headers` in the service's order: `X-appKey`, `X-requestId`,
/// `X-sid`, `X-time`, `X-token`.
pub(crate) fn sign(hash_key: &str, headers: &[(&str, &str)], query: &str, body: &str) -> String {
    let mut text = headers
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("||");
    text.push_str(query);
    text.push_str(body);
    hex(&crypto::hmac_sha256(
        hash_key.as_bytes(),
        &[text.as_bytes()],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made-up values. The expected results were worked out apart from this
    // code, following the SDK's steps: keys and signatures with Python's
    // `hashlib` and `hmac`, AES-GCM with Node's built-in `crypto`.
    //
    // They encode this crate's reading of the SDK's algorithm. They are
    // not answers captured from the service: they show that this code
    // does what the SDK's source says, not that the service accepts it.
    const RID: &str = "00000000-0000-4000-8000-000000000001";
    const REFRESH: &str = "fake-refresh-token";
    const HASH_KEY: &str = "609e7cdfb1c3900ae66c94b3a1edb763";

    #[test]
    fn keys_match_the_worked_example() {
        assert_eq!(hash_key(RID, REFRESH), HASH_KEY);
        assert_eq!(&secret(RID, HASH_KEY), b"3f234d3fdcee3b23");
    }

    #[test]
    fn signatures_match_the_worked_example() {
        let headers = |token: &'static str| {
            [
                ("X-appKey", "vesta-test-client"),
                ("X-requestId", RID),
                ("X-sid", ""),
                ("X-time", "1700000000000"),
                ("X-token", token),
            ]
        };
        // No parameters, no body; the empty `X-sid` is left out.
        assert_eq!(
            sign(HASH_KEY, &headers("fake-access-token"), "", ""),
            "8f306240914148faa7a1a0262322c466ab25ee72f3982d079b8b0af379c8f7d7"
        );
        // Parameters and body follow the headers, in that order.
        assert_eq!(
            sign(
                HASH_KEY,
                &headers("fake-access-token"),
                "QUJDREVGR0hKS01OZmFrZQ==",
                "Ym9keQ=="
            ),
            "52f493006508408d9ff78479d55488cf88f6d85cb44a289899055a08ebac1447"
        );
        // Without a token there is no `X-token` in the signed text.
        assert_eq!(
            sign(HASH_KEY, &headers(""), "", ""),
            "4675484ace2b498c9dd24d4679b6a32133f82786c1a5608ddaed178cc87c33a6"
        );
    }

    #[test]
    fn encdata_is_two_base64_parts_and_answers_open() {
        let key = secret(RID, HASH_KEY);
        let nonce = *b"ABCDEFGHJKMN";
        let plain = r#"{"homeId":"1234"}"#;
        let encdata = encrypt(plain, &key, &nonce).unwrap();
        // base64 of the 12 nonce characters comes first, unpadded; the
        // whole value as Node's built-in AES-128-GCM gives it for the same
        // key, nonce and text (ciphertext, then the 16-byte tag).
        assert_eq!(
            encdata,
            "QUJDREVGR0hKS01OZAFoLlAK+Uo1S3qTTHA8KKuZEp3ajd3LHh6Y6bZYJS80"
        );
        // And an answer sealed there (nonce `0123456789ab`) opens here.
        assert_eq!(
            decrypt(
                "MDEyMzQ1Njc4OWFi5VFy4MgMJaRKLLu6tIq7wdZZQZ8UDMxEIzbZ53r3sDK1vST/wF9JDEYAfId/fUq4",
                &key
            )
            .unwrap(),
            br#"[{"ownerId":1234,"name":"Home"}]"#
        );
        // An answer is one base64 run of nonce ‖ ciphertext ‖ tag: the
        // same bytes, since 12 bytes encode without padding.
        assert_eq!(decrypt(&encdata, &key).unwrap(), plain.as_bytes());
        assert_eq!(
            BASE64.decode(&encdata).unwrap().len(),
            GCM_NONCE_LEN + plain.len() + crypto::GCM_TAG_LEN
        );
    }

    #[test]
    fn answers_that_were_changed_or_cut_do_not_open() {
        let key = secret(RID, HASH_KEY);
        let encdata = encrypt("{}", &key, b"ABCDEFGHJKMN").unwrap();
        let other = secret("another-request", HASH_KEY);
        assert_eq!(decrypt(&encdata, &other), Err(CryptoError::Authentication));
        let mut raw = BASE64.decode(&encdata).unwrap();
        raw[14] ^= 1;
        assert_eq!(
            decrypt(&BASE64.encode(&raw), &key),
            Err(CryptoError::Authentication)
        );
        assert_eq!(decrypt("QUJD", &key), Err(CryptoError::Authentication));
        assert_eq!(
            decrypt("not base64!", &key),
            Err(CryptoError::Authentication)
        );
    }

    #[test]
    fn request_ids_and_nonces_have_the_sdk_shape() {
        let id = request_id().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(
            id.chars()
                .all(|c| c == '-' || c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(id, request_id().unwrap());
        let nonce = nonce().unwrap();
        assert!(nonce.iter().all(|byte| NONCE_ALPHABET.contains(byte)));
    }
}
