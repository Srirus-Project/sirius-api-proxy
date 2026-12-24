//! Compact HS256 tokens.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Claims {
    pub uid: String,
    pub credential: String,
}
/// Strict compact HS256 verification. Only `alg: HS256` is accepted (never `none` or
/// asymmetric algorithms), the signature is compared in constant time, and `exp`, when
/// present, must be in the future. The original ignored `exp`; tokens without it still work.
pub(crate) fn verify(token: &str, key: &[u8], now: u64) -> Option<Claims> {
    if token.len() > 8192 {
        return None;
    }
    let mut parts = token.split('.');
    let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let expected = hmac_sha256(key, format!("{header}.{payload}").as_bytes());
    if !constant_time_eq(&URL_SAFE_NO_PAD.decode(signature).ok()?, &expected) {
        return None;
    }
    #[derive(Deserialize)]
    struct Header {
        alg: String,
        #[serde(default)]
        typ: Option<String>,
    }
    let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    if header.alg != "HS256" || header.typ.as_deref().is_some_and(|t| t != "JWT") {
        return None;
    }
    #[derive(Deserialize)]
    struct Payload {
        uid: String,
        credential: String,
        #[serde(default)]
        exp: Option<u64>,
    }
    let payload: Payload = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    if payload.uid.is_empty()
        || payload.uid.len() > 256
        || payload.credential.is_empty()
        || payload.credential.len() > 4096
        || payload.exp.is_some_and(|exp| exp <= now)
    {
        return None;
    }
    Some(Claims {
        uid: payload.uid,
        credential: payload.credential,
    })
}
/// RFC 2104 HMAC over SHA-256 using the already-present `sha2` crate.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}
/// For signatures: their length is no secret.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A token as an issuer with `key` writes it, also one that is not acceptable.
#[cfg(any(test, feature = "test-support"))]
pub fn client_token(key: &[u8], header: serde_json::Value, claims: serde_json::Value) -> String {
    let part = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let signed = format!("{}.{}", part(header), part(claims));
    let signature = hmac_sha256(key, signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn client_token_hmac_matches_rfc4231_and_verification_is_strict() {
        let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(
            hex(hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        let key = b"client-signing-key-0123456789abcdef";
        let hs256 = json!({"alg":"HS256","typ":"JWT"});
        let good = client_token(
            key,
            hs256.clone(),
            json!({"uid":"u1","credential":"c1","iat":1}),
        );
        let claims = verify(&good, key, 1000).unwrap();
        assert_eq!(
            (claims.uid.as_str(), claims.credential.as_str()),
            ("u1", "c1")
        );
        // Future expiry passes; past or current expiry fails (the original ignored `exp`).
        assert!(verify(
            &client_token(
                key,
                hs256.clone(),
                json!({"uid":"u","credential":"c","exp":1001})
            ),
            key,
            1000
        )
        .is_some());
        assert!(verify(
            &client_token(
                key,
                hs256.clone(),
                json!({"uid":"u","credential":"c","exp":1000})
            ),
            key,
            1000
        )
        .is_none());
        for (header, claims) in [
            (json!({"alg":"none"}), json!({"uid":"u","credential":"c"})),
            (json!({"alg":"HS512"}), json!({"uid":"u","credential":"c"})),
            (
                json!({"alg":"HS256","typ":"JWS"}),
                json!({"uid":"u","credential":"c"}),
            ),
            (hs256.clone(), json!({"uid":"","credential":"c"})),
            (hs256.clone(), json!({"uid":"u"})),
            (hs256.clone(), json!({"uid":"u","credential":7})),
        ] {
            assert!(verify(&client_token(key, header, claims), key, 1000).is_none());
        }
        assert!(verify(&good, b"another-key-another-key-another-key", 1000).is_none());
        let (head, rest) = good.split_once('.').unwrap();
        let (_, signature) = rest.split_once('.').unwrap();
        let forged = URL_SAFE_NO_PAD.encode(br#"{"uid":"admin","credential":"c1"}"#);
        assert!(verify(&format!("{head}.{forged}.{signature}"), key, 1000).is_none());
        assert!(verify(&format!("{good}.extra"), key, 1000).is_none());
        assert!(verify(&format!("{head}.{}", "a".repeat(9000)), key, 1000).is_none());
    }
}
