//! Signature and claim checks of client tokens.

use crate::tests::support::{client_token, CLIENT_KEY};
use serde_json::json;

#[test]
fn client_token_hmac_matches_rfc4231_and_verification_is_strict() {
    use crate::client_auth::{hmac_sha256, verify};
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
    let key = CLIENT_KEY.as_bytes();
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
    use base64::Engine;
    let forged = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(br#"{"uid":"admin","credential":"c1"}"#);
    assert!(verify(&format!("{head}.{forged}.{signature}"), key, 1000).is_none());
    assert!(verify(&format!("{good}.extra"), key, 1000).is_none());
    assert!(verify(&format!("{head}.{}", "a".repeat(9000)), key, 1000).is_none());
}
