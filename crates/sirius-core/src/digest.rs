//! SHA-256, and how this project writes it: 64 lower-case hexadecimal digits. The other crates of the
//! program have no hash implementation of their own.
use sha2::{Digest, Sha256};

pub fn digest(bytes: &[u8]) -> String {
    hex(&sha256(bytes))
}
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
/// For content that comes in parts.
#[derive(Default)]
pub struct Hasher(Sha256);
impl Hasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}
pub fn hex(digest: &[u8; 32]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let halves = digest.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    halves
        .map(|half| char::from(DIGITS[usize::from(half)]))
        .collect()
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
        let mut parts = Hasher::default();
        parts.update(b"a");
        parts.update(b"bc");
        assert_eq!(hex(&parts.finish()), abc);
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
