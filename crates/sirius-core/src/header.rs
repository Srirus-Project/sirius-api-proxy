//! Text as the value of an HTTP header.
use http::HeaderValue;

/// `text` as a header, unless it has a control character other than a tab. Letters outside of ASCII
/// are sent as their UTF-8 bytes.
///
/// The conversions from text in `http` refuse such letters since 1.6. Credentials with them have
/// always been accepted here, and many of them never get into a header.
pub fn header_value(text: &str) -> Option<HeaderValue> {
    HeaderValue::from_bytes(text.as_bytes()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_may_have_every_letter_but_no_control_character() {
        for text in ["", "token", "two words", "tab\there", "pässword", "密码"] {
            assert_eq!(header_value(text).unwrap().as_bytes(), text.as_bytes());
        }
        for text in ["line\nbreak", "\r", "\0", "\u{1b}[0m", "\u{7f}"] {
            assert!(header_value(text).is_none(), "{text:?}");
        }
    }
}
