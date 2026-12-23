//! SHA-256 as this project writes it: 64 lower-case hexadecimal digits.
use sha2::{Digest, Sha256};

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn hash_valid(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_lower_case_hexadecimal_and_nothing_else_is_a_digest() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(digest(b"abc"), abc);
        assert!(hash_valid(abc));
        for bad in [
            abc.to_uppercase(),
            abc[1..].into(),
            format!("{abc}0"),
            abc.replacen('b', "g", 1),
            String::new(),
        ] {
            assert!(!hash_valid(&bad), "{bad}");
        }
    }
}
