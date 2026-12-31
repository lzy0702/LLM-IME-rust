use crate::ProtoError;

pub fn utf8_to_wide_strict(input: &str) -> Vec<u16> {
    input.encode_utf16().collect()
}

pub fn wide_to_utf8_strict(input: &[u16]) -> Result<String, ProtoError> {
    char::decode_utf16(input.iter().copied())
        .collect::<Result<String, _>>()
        .map_err(|e| ProtoError::InvalidUtf16(format!("unpaired surrogate 0x{:04X}", e.unpaired_surrogate())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_ascii_cjk_and_surrogate_pair() {
        let s = "hello 你好 😀";
        let wide = utf8_to_wide_strict(s);
        assert_eq!(wide_to_utf8_strict(&wide).unwrap(), s);
        assert_eq!(utf8_to_wide_strict(""), Vec::<u16>::new());
        assert_eq!(wide_to_utf8_strict(&[]).unwrap(), "");
    }

    #[test]
    fn wide_to_utf8_strict_rejects_lone_surrogates() {
        assert!(wide_to_utf8_strict(&[0xD800]).is_err());
        assert!(wide_to_utf8_strict(&[0xDC00]).is_err());
        assert!(wide_to_utf8_strict(&[b'a' as u16, 0xD83D]).is_err());
        assert!(wide_to_utf8_strict(&[0xD83D, b'a' as u16]).is_err());
        assert!(wide_to_utf8_strict(&[0xDE00, 0xD83D]).is_err());
    }
}
