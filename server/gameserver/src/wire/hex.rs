pub fn encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

/// Accepts upper- or lower-case digits; whitespace is ignored.
pub fn decode(text: &str) -> anyhow::Result<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
    anyhow::ensure!(digits.len().is_multiple_of(2), "odd number of hex digits");
    digits
        .chunks(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair)?;
            u8::from_str_radix(text, 16).map_err(|_| anyhow::anyhow!("invalid hex digits {text:?}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trips_and_ignores_whitespace() {
        assert_eq!(super::encode(&[0, 0xab, 0x7f]), "00ab7f");
        assert_eq!(super::decode(" 00AB\r\n7f ").unwrap(), [0, 0xab, 0x7f]);
        assert!(super::decode("abc").is_err());
        assert!(super::decode("zz").is_err());
    }
}
