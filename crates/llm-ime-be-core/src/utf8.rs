use crate::engine::{InferenceEngine, TokenId};

/// Returns true if `b` is a UTF-8 continuation byte (`10xxxxxx`).
#[inline]
pub fn is_utf8_continuation_byte(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// Advances `start` past any tokens whose raw leading byte is a UTF-8 continuation byte
/// (`(b[0] & 0xC0) == 0x80`), preventing truncated multi-byte BPE byte-fallback characters.
pub fn align_utf8_token_start<E: InferenceEngine + ?Sized>(
    engine: &E,
    tokens: &[TokenId],
    start: usize,
) -> usize {
    let mut idx = start.min(tokens.len());
    while idx < tokens.len() {
        let bytes = engine.token_piece_bytes(tokens[idx]);
        if bytes.first().is_some_and(|&b| is_utf8_continuation_byte(b)) {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::MockInferenceEngine;

    #[test]
    fn align_utf8_token_start_skips_bpe_continuation_bytes() {
        // "中" = [0xE4, 0xB8, 0xAD], "文" = [0xE6, 0x96, 0x87]
        let vocab = vec![
            vec![0xE4],
            vec![0xB8],
            vec![0xAD],
            vec![0xE6],
            vec![0x96],
            vec![0x87],
        ];
        let engine = MockInferenceEngine::with_vocab(vocab, 64, 8);
        let tokens = vec![0, 1, 2, 3, 4, 5];

        assert_eq!(align_utf8_token_start(&engine, &tokens, 0), 0);
        assert_eq!(align_utf8_token_start(&engine, &tokens, 1), 3);
        assert_eq!(align_utf8_token_start(&engine, &tokens, 2), 3);
        assert_eq!(align_utf8_token_start(&engine, &tokens, 3), 3);
        assert_eq!(align_utf8_token_start(&engine, &tokens, 4), 6);

        let aligned = align_utf8_token_start(&engine, &tokens, 1);
        let text = engine.detokenize(&tokens[aligned..]);
        assert_eq!(text, "文");
        assert!(!text.contains('\u{FFFD}'));
    }
}
