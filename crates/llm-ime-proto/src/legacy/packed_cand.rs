use crate::{ProtoError, WireCandidate};

pub const MAX_PACKED_CANDIDATES: usize = 4096;

pub fn unpack_candidates_str(packed: &str) -> Result<Vec<WireCandidate>, ProtoError> {
    let mut candidates = Vec::new();
    if packed.is_empty() {
        return Ok(candidates);
    }
    let mut offset = 0;
    while offset < packed.len() {
        let rest = &packed[offset..];
        let (row, next_offset) = match rest.find('\x1e') {
            Some(pos) => (&rest[..pos], offset + pos + 1),
            None => (rest, packed.len()),
        };
        let Some(field) = row.find('\x1f') else {
            return Err(ProtoError::LegacyWire("invalid packed candidate row".into()));
        };
        if field == 0 || row[field + 1..].contains('\x1f') {
            return Err(ProtoError::LegacyWire("invalid packed candidate row".into()));
        }
        let word = &row[..field];
        let consumed_str = &row[field + 1..];
        if consumed_str.is_empty() || !consumed_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ProtoError::LegacyWire(
                "invalid packed consumedkeys".into(),
            ));
        }
        let consumed_keys: u16 = consumed_str
            .parse()
            .map_err(|_| ProtoError::LegacyWire("invalid packed consumedkeys".into()))?;
        if consumed_keys == 0 {
            return Err(ProtoError::LegacyWire(
                "packed candidate consumed_keys must be > 0".into(),
            ));
        }
        if candidates.len() >= MAX_PACKED_CANDIDATES {
            return Err(ProtoError::LegacyWire("too many packed candidates".into()));
        }
        candidates.push(WireCandidate {
            word: word.to_owned(),
            consumed_keys,
        });
        offset = next_offset;
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_valid_with_and_without_trailing_rs() {
        let with_trailing = unpack_candidates_str("你好\x1f5\x1e你\x1f2\x1e").unwrap();
        let expected = vec![
            WireCandidate {
                word: "你好".into(),
                consumed_keys: 5,
            },
            WireCandidate {
                word: "你".into(),
                consumed_keys: 2,
            },
        ];
        assert_eq!(with_trailing, expected);

        let without_trailing = unpack_candidates_str("你好\x1f5\x1e你\x1f2").unwrap();
        assert_eq!(without_trailing, expected);

        assert!(unpack_candidates_str("").unwrap().is_empty());
    }

    #[test]
    fn enforces_4096_row_limit() {
        let mut ok_input = String::new();
        for _ in 0..MAX_PACKED_CANDIDATES {
            ok_input.push_str("a\x1f1\x1e");
        }
        assert_eq!(
            unpack_candidates_str(&ok_input).unwrap().len(),
            MAX_PACKED_CANDIDATES
        );

        let mut too_many = ok_input;
        too_many.push_str("b\x1f1\x1e");
        assert!(unpack_candidates_str(&too_many).is_err());
    }

    #[test]
    fn rejects_zero_consumed_and_malformed_rows() {
        for bad in [
            "你好\x1f0\x1e",
            "\x1f2\x1e",
            "你好\x1e",
            "你好\x1f2\x1f3\x1e",
            "你好\x1f-1\x1e",
            "你好\x1f+1\x1e",
            "你好\x1fabc\x1e",
            "你好\x1f70000\x1e",
            "你好\x1f2\x1e\x1e",
        ] {
            assert!(
                unpack_candidates_str(bad).is_err(),
                "expected error for packed row: {bad:?}"
            );
        }
    }
}
