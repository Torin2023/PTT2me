use sha2::{digest::Output, Sha256};

/// Render the library's binary digest in the existing lowercase manifest format.
pub(crate) fn sha256_hex(digest: Output<Sha256>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(64);
    for &byte in digest.as_slice() {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    #[test]
    fn renders_the_standard_sha256_digest_in_lowercase() {
        assert_eq!(
            sha256_hex(Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        );
    }
}
