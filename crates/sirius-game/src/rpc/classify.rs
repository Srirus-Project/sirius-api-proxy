//! What an answer means for the call and for the path, before its message is decoded. Rules only:
//! the same answer always means the same.
use crate::path_health::Outcome;
use hyper::{
    header::{HeaderMap, HeaderValue},
    StatusCode,
};
use sirius_core::error::AppError;

/// `x-sirius-error-code` of every call while the game is under maintenance.
pub(crate) const UNDER_MAINTENANCE: &str = "UNDER_MAINTENANCE";

/// An answer as it arrived.
pub(super) struct RawAnswer {
    pub(super) http_status: StatusCode,
    /// From the headers: no trailer changes what kind of server answered.
    pub(super) content_type: Option<HeaderValue>,
    /// The headers together with the trailers.
    pub(super) metadata: HeaderMap,
    pub(super) body: Vec<u8>,
}
impl RawAnswer {
    /// Whether a gRPC server answered, and not a proxy or an error page. The headers decide alone:
    /// without one, neither the body nor the trailers mean anything.
    pub(super) fn is_grpc(&self) -> bool {
        let content_type = self.content_type.as_ref();
        self.http_status.is_success()
            && content_type
                .and_then(|value| value.to_str().ok())
                .is_some_and(|s| s == "application/grpc" || s.starts_with("application/grpc+"))
    }
}
/// What an answer says about itself.
pub(super) struct Class<'a> {
    pub(super) grpc_status: Option<u16>,
    /// `x-sirius-error-code` when it is a bounded `[A-Z0-9_]` code; anything else is ignored.
    pub(super) code: Option<String>,
    /// Any gRPC answer shows the path works, except a bare 14 (UNAVAILABLE) without an application
    /// code; later decode or identity checks concern the call, not the path.
    pub(super) path: Outcome,
    /// The encoded message of a success, otherwise the error of the call.
    pub(super) message: Result<&'a [u8], AppError>,
}
pub(super) fn classify(answer: &RawAnswer) -> Class<'_> {
    let grpc_status = grpc_status(&answer.metadata);
    let code = application_code(&answer.metadata);
    let answered = grpc_status.filter(|_| answer.is_grpc());
    let (path, message) = match (answered, code.as_deref()) {
        (None, _) => (
            Outcome::Fault(AppError::Protocol.code()),
            Err(AppError::Protocol),
        ),
        (Some(0), _) => (Outcome::Healthy, message(answer)),
        // Maintenance is a game-wide state, not an account or node fault (503, no retry).
        (Some(status), Some(UNDER_MAINTENANCE)) => {
            (Outcome::Healthy, Err(AppError::Maintenance(status)))
        }
        (Some(14), None) => (
            Outcome::Fault(AppError::Grpc(14).code()),
            Err(AppError::Grpc(14)),
        ),
        (Some(status), _) => (Outcome::Healthy, Err(AppError::Grpc(status))),
    };
    Class {
        grpc_status,
        code,
        path,
        message,
    }
}
pub(crate) fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key)?.to_str().ok()
}
fn grpc_status(metadata: &HeaderMap) -> Option<u16> {
    header(metadata, "grpc-status")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| *s <= 16)
}
fn application_code(metadata: &HeaderMap) -> Option<String> {
    header(metadata, "x-sirius-error-code")
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        })
        .map(str::to_owned)
}
/// The one uncompressed message that the body has to hold.
fn message(answer: &RawAnswer) -> Result<&[u8], AppError> {
    if header(&answer.metadata, "grpc-encoding").is_some_and(|s| s != "identity") {
        return Err(AppError::Protocol);
    }
    match answer.body.split_first_chunk::<5>() {
        Some(([0, length @ ..], message))
            if u32::from_be_bytes(*length) as usize == message.len() =>
        {
            Ok(message)
        }
        _ => Err(AppError::Protocol),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRPC: &str = "application/grpc+proto";
    const EMPTY_MESSAGE: &[u8] = &[0, 0, 0, 0, 0];

    fn answer(http: u16, content_type: &str, metadata: &[(&'static str, &str)]) -> RawAnswer {
        let metadata = metadata.iter();
        RawAnswer {
            http_status: StatusCode::from_u16(http).unwrap(),
            content_type: (!content_type.is_empty()).then(|| content_type.parse().unwrap()),
            metadata: metadata
                .map(|(name, value)| {
                    let value = HeaderValue::from_bytes(value.as_bytes());
                    (name.parse().unwrap(), value.unwrap())
                })
                .collect(),
            body: EMPTY_MESSAGE.into(),
        }
    }
    /// The stable code of the path fault, if any, and the error of the call.
    fn judged(answer: &RawAnswer) -> (Option<&'static str>, String) {
        let class = classify(answer);
        let fault = match class.path {
            Outcome::Fault(code) => Some(code),
            Outcome::Healthy => None,
        };
        (fault, format!("{:?}", class.message.map(<[u8]>::len)))
    }

    #[test]
    fn only_a_grpc_answer_with_a_status_counts() {
        for http in [200, 204, 301, 403, 502] {
            for (content_type, known) in [
                ("application/grpc", true),
                (GRPC, true),
                ("application/grpc-web", false),
                ("application/grpc; charset=utf-8", false),
                ("text/html", false),
                ("", false),
            ] {
                for (status, valid) in [
                    ("0", true),
                    ("13", true),
                    ("16", true),
                    ("17", false),
                    ("-1", false),
                    ("OK", false),
                    ("", false),
                ] {
                    let sent = [
                        ("grpc-status", status),
                        ("x-sirius-error-code", "ANY_CODE_1"),
                    ];
                    let answer = answer(http, content_type, &sent);
                    let class = classify(&answer);
                    // Both are reported whatever answered.
                    assert_eq!(class.grpc_status.is_some(), valid, "{status}");
                    assert_eq!(class.code.as_deref(), Some("ANY_CODE_1"));
                    let expected = match (known && valid && http < 300, status) {
                        (false, _) => (Some("upstream_protocol"), "Err(Protocol)".into()),
                        (true, "0") => (None, "Ok(0)".into()),
                        (true, status) => (None, format!("Err(Grpc({status}))")),
                    };
                    let context = format!("{http} {content_type} {status}");
                    assert_eq!(judged(&answer), expected, "{context}");
                }
            }
        }
        let silent = answer(200, GRPC, &[]);
        assert_eq!(classify(&silent).grpc_status, None);
        let expected = (Some("upstream_protocol"), "Err(Protocol)".into());
        assert_eq!(judged(&silent), expected);
    }

    #[test]
    fn the_application_code_tells_maintenance_and_an_answer_from_an_outage() {
        let fault = Some("upstream_grpc");
        for (status, code, expected) in [
            ("14", "", (fault, "Err(Grpc(14))")),
            ("14", "AEGIS_SERVER_FULL", (None, "Err(Grpc(14))")),
            ("14", "UNDER_MAINTENANCE", (None, "Err(Maintenance(14))")),
            ("2", "UNDER_MAINTENANCE", (None, "Err(Maintenance(2))")),
            // Maintenance beside a complete answer: the caller sees the answer and the code.
            ("0", "UNDER_MAINTENANCE", (None, "Ok(0)")),
            ("16", "", (None, "Err(Grpc(16))")),
            ("16", "MASTER_VERSION_MISMATCH", (None, "Err(Grpc(16))")),
            // Not a code of the game, so the same as none.
            ("14", "lower_case", (fault, "Err(Grpc(14))")),
            ("14", "WITH SPACE", (fault, "Err(Grpc(14))")),
        ] {
            let sent = [("grpc-status", status), ("x-sirius-error-code", code)];
            let (path, message) = judged(&answer(200, GRPC, &sent));
            assert_eq!((path, message.as_str()), expected, "{status} {code}");
        }
    }

    #[test]
    fn a_code_is_bounded_and_never_text() {
        let code = |value: &str| {
            let sent = [("grpc-status", "2"), ("x-sirius-error-code", value)];
            classify(&answer(200, GRPC, &sent)).code
        };
        let longest = "A".repeat(64);
        assert_eq!(code(&longest), Some(longest.clone()));
        for ignored in [&*format!("{longest}A"), "", "player@example", "Ünicode"] {
            assert_eq!(code(ignored), None, "{ignored}");
        }
    }

    #[test]
    fn a_success_holds_exactly_one_uncompressed_message() {
        let read = |body: &[u8], encoding: &str| {
            let sent = [("grpc-status", "0"), ("grpc-encoding", encoding)];
            let mut answer = answer(200, GRPC, &sent);
            answer.body = body.into();
            classify(&answer).message.map(<[u8]>::to_vec).ok()
        };
        assert_eq!(read(&[0, 0, 0, 0, 2, 7, 8], "identity"), Some(vec![7, 8]));
        for (body, encoding) in [
            (&[0, 0, 0, 0, 2, 7, 8][..], "gzip"),
            (&[1, 0, 0, 0, 2, 7, 8], "identity"),
            (&[0, 0, 0, 0, 2, 7], "identity"),
            (&[0, 0, 0, 0, 2, 7, 8, 9], "identity"),
            (&[0, 0, 0, 0], "identity"),
            (&[], "identity"),
        ] {
            assert_eq!(read(body, encoding), None, "{body:?} {encoding}");
        }
        // A server that says nothing about the encoding did not use one.
        assert!(classify(&answer(200, GRPC, &[("grpc-status", "0")]))
            .message
            .is_ok());
    }
}
