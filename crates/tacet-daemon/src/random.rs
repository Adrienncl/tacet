//! Cross-platform cryptographically secure random bytes for tokens and IDs.

use std::io;

/// Fills `bytes` with random bytes from the operating system CSPRNG.
pub(crate) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    getrandom::fill(bytes).map_err(|err| io::Error::other(err.to_string()))
}

/// Returns `len` random bytes encoded as lowercase hexadecimal.
pub(crate) fn random_hex(len: usize) -> io::Result<String> {
    let mut bytes = vec![0u8; len];
    fill_random(&mut bytes)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(len * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::random_hex;

    #[test]
    fn random_hex_returns_lowercase_hex_of_requested_length() {
        let first = random_hex(32).expect("OS CSPRNG must be available");
        let second = random_hex(32).expect("OS CSPRNG must be available");
        assert_eq!(first.len(), 64);
        assert!(first
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_ne!(first, second);
    }
}
