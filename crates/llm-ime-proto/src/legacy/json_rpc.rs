use crate::{ProtoError, PunctStyle, WireCandidate};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyCandidatesResp {
    pub candidates: Vec<WireCandidate>,
    pub punct_style: Option<PunctStyle>,
    pub total_count: usize,
}

use crate::legacy::lim1::{LIM1_MAGIC, decode_lim1_frame};
use crate::legacy::msgpack::{MsgValue, msg_string, msg_unsigned};
use crate::legacy::packed_cand::unpack_candidates_str;

fn parse_punct_style(value: &str) -> Result<PunctStyle, ProtoError> {
    match value {
        "full" => Ok(PunctStyle::Full),
        "half" => Ok(PunctStyle::Half),
        "auto" => Ok(PunctStyle::Auto),
        other => Err(ProtoError::LegacyWire(format!(
            "unknown backend punctStyle: {other}"
        ))),
    }
}

fn to_consumed_u16(value: usize) -> Result<u16, ProtoError> {
    let n = u16::try_from(value)
        .map_err(|_| ProtoError::LegacyWire("candidate consumedkeys exceeds u16".into()))?;
    if n == 0 {
        return Err(ProtoError::LegacyWire(
            "candidate consumedkeys must be > 0".into(),
        ));
    }
    Ok(n)
}

fn parse_msg_candidates(frame: &[u8]) -> Result<LegacyCandidatesResp, ProtoError> {
    let root = decode_lim1_frame(frame)?;
    if !matches!(root, MsgValue::Map(_)) {
        return Err(ProtoError::LegacyWire("LIM1 response is not a map".into()));
    }
    if let Some(err_val) = root.find("error") {
        let msg = msg_string(Some(err_val), "error")?;
        if !msg.is_empty() {
            return Err(ProtoError::BackendError(msg.to_owned()));
        }
    }
    let punct_style = match root.find("punctStyle") {
        Some(v) => Some(parse_punct_style(msg_string(Some(v), "punctStyle")?)?),
        None => None,
    };
    let mut total_count = match root.find("total") {
        Some(v) => msg_unsigned(Some(v), "total")?,
        None => 0,
    };

    let candidates = if let Some(packed) = root.find("cand") {
        unpack_candidates_str(msg_string(Some(packed), "cand")?)?
    } else if let Some(list) = root.find("candidates") {
        let MsgValue::Array(items) = list else {
            return Err(ProtoError::LegacyWire(
                "LIM1 candidates is not an array".into(),
            ));
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match item {
                MsgValue::Array(pair) if pair.len() >= 2 => {
                    let word = msg_string(Some(&pair[0]), "word")?.to_owned();
                    let consumed_keys = to_consumed_u16(msg_unsigned(Some(&pair[1]), "consumedkeys")?)?;
                    out.push(WireCandidate {
                        word,
                        consumed_keys,
                    });
                }
                MsgValue::Map(_) => {
                    let word = msg_string(item.find("word"), "word")?.to_owned();
                    let consumed_keys =
                        to_consumed_u16(msg_unsigned(item.find("consumedkeys"), "consumedkeys")?)?;
                    out.push(WireCandidate {
                        word,
                        consumed_keys,
                    });
                }
                _ => {
                    return Err(ProtoError::LegacyWire("invalid LIM1 candidate item".into()));
                }
            }
        }
        out
    } else {
        return Err(ProtoError::LegacyWire(
            "LIM1 response has no candidates".into(),
        ));
    };

    if total_count == 0 {
        total_count = candidates.len();
    }
    Ok(LegacyCandidatesResp {
        candidates,
        punct_style,
        total_count,
    })
}

fn parse_json_candidates(raw: &[u8]) -> Result<LegacyCandidatesResp, ProtoError> {
    let text = std::str::from_utf8(raw)
        .map_err(|e| ProtoError::InvalidJson(format!("response is not valid UTF-8: {e}")))?;
    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|e| ProtoError::InvalidJson(e.to_string()))?;
    let obj = root
        .as_object()
        .ok_or_else(|| ProtoError::InvalidJson("response is not a JSON object".into()))?;
    if let Some(err_val) = obj.get("error").and_then(|v| v.as_str())
        && !err_val.is_empty()
    {
        return Err(ProtoError::BackendError(err_val.to_owned()));
    }
    let punct_style = match obj.get("punctStyle") {
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| ProtoError::LegacyWire("punctStyle is not a string".into()))?;
            Some(parse_punct_style(s)?)
        }
        None => None,
    };
    let mut total_count = match obj.get("total") {
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| ProtoError::LegacyWire("total is not an unsigned integer".into()))?;
            usize::try_from(n).map_err(|_| ProtoError::LegacyWire("total overflows usize".into()))?
        }
        None => 0,
    };
    let list = obj
        .get("candidates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ProtoError::LegacyWire("backend response has no candidates array".into()))?;

    let mut candidates = Vec::with_capacity(list.len());
    for item in list {
        let item_obj = item
            .as_object()
            .ok_or_else(|| ProtoError::LegacyWire("candidate is not a JSON object".into()))?;
        let word = item_obj
            .get("word")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ProtoError::LegacyWire("candidate word is not a string".into()))?
            .to_owned();
        let consumed_raw = item_obj
            .get("consumedkeys")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                ProtoError::LegacyWire("candidate consumedkeys is not an unsigned integer".into())
            })?;
        let consumed_usize = usize::try_from(consumed_raw)
            .map_err(|_| ProtoError::LegacyWire("candidate consumedkeys overflows usize".into()))?;
        let consumed_keys = to_consumed_u16(consumed_usize)?;
        candidates.push(WireCandidate {
            word,
            consumed_keys,
        });
    }
    if total_count == 0 {
        total_count = candidates.len();
    }
    Ok(LegacyCandidatesResp {
        candidates,
        punct_style,
        total_count,
    })
}

pub fn parse_legacy_candidates_response(raw: &[u8]) -> Result<LegacyCandidatesResp, ProtoError> {
    if raw.starts_with(&LIM1_MAGIC) {
        parse_msg_candidates(raw)
    } else {
        parse_json_candidates(raw)
    }
}

fn push_json_escaped(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn encode_legacy_json_line(
    req_type: &str,
    session_id: &str,
    keys: Option<&str>,
    commit: Option<(&str, bool, bool)>,
) -> String {
    let mut out = String::from("{\"type\":");
    push_json_escaped(&mut out, req_type);
    out.push_str(",\"sessionId\":");
    push_json_escaped(&mut out, session_id);
    if let Some(k) = keys {
        out.push_str(",\"keys\":");
        push_json_escaped(&mut out, k);
    }
    if let Some((text, is_new, update)) = commit {
        out.push_str(",\"text\":");
        push_json_escaped(&mut out, text);
        out.push_str(",\"isNew\":");
        out.push_str(if is_new { "true" } else { "false" });
        out.push_str(",\"update\":");
        out.push_str(if update { "true" } else { "false" });
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::{MsgValue, encode_lim1_frame};

    #[test]
    fn parses_lim1_packed_cand_response() {
        let frame = encode_lim1_frame(&MsgValue::Map(vec![
            ("cand".into(), MsgValue::String("你好\x1f5\x1e你\x1f2\x1e".into())),
            ("punctStyle".into(), MsgValue::String("auto".into())),
            ("total".into(), MsgValue::UInt(10)),
        ]))
        .unwrap();

        let resp = parse_legacy_candidates_response(&frame).unwrap();
        assert_eq!(resp.punct_style, Some(PunctStyle::Auto));
        assert_eq!(resp.total_count, 10);
        assert_eq!(
            resp.candidates,
            vec![
                WireCandidate {
                    word: "你好".into(),
                    consumed_keys: 5,
                },
                WireCandidate {
                    word: "你".into(),
                    consumed_keys: 2,
                },
            ]
        );
    }

    #[test]
    fn parses_lim1_array_and_map_candidates_and_error() {
        let err_frame = encode_lim1_frame(&MsgValue::Map(vec![(
            "error".into(),
            MsgValue::String("engine crashed".into()),
        )]))
        .unwrap();
        assert_eq!(
            parse_legacy_candidates_response(&err_frame),
            Err(ProtoError::BackendError("engine crashed".into()))
        );

        let array_frame = encode_lim1_frame(&MsgValue::Map(vec![(
            "candidates".into(),
            MsgValue::Array(vec![
                MsgValue::Array(vec![
                    MsgValue::String("中".into()),
                    MsgValue::UInt(5),
                    MsgValue::Double(1.5),
                ]),
                MsgValue::Map(vec![
                    ("word".into(), MsgValue::String("文".into())),
                    ("consumedkeys".into(), MsgValue::Double(3.0)),
                ]),
            ]),
        )]))
        .unwrap();
        let resp = parse_legacy_candidates_response(&array_frame).unwrap();
        assert_eq!(resp.total_count, 2);
        assert_eq!(resp.candidates[0].word, "中");
        assert_eq!(resp.candidates[0].consumed_keys, 5);
        assert_eq!(resp.candidates[1].word, "文");
        assert_eq!(resp.candidates[1].consumed_keys, 3);
    }

    #[test]
    fn detects_json_error_and_parses_json_candidates() {
        let err_json = br#"{"error":"session lost"}"#;
        assert_eq!(
            parse_legacy_candidates_response(err_json),
            Err(ProtoError::BackendError("session lost".into()))
        );

        let ok_json = r#"{"candidates":[{"word":"你好","consumedkeys":5,"score":0.9}],"punctStyle":"half","total":4}"#.as_bytes();
        let resp = parse_legacy_candidates_response(ok_json).unwrap();
        assert_eq!(resp.punct_style, Some(PunctStyle::Half));
        assert_eq!(resp.total_count, 4);
        assert_eq!(
            resp.candidates,
            vec![WireCandidate {
                word: "你好".into(),
                consumed_keys: 5,
            }]
        );
    }

    #[test]
    fn encode_legacy_json_line_escapes_control_characters() {
        let line = encode_legacy_json_line(
            "commit",
            "sess\x01\"1",
            Some("ni\x07hao"),
            Some(("a\x1fb\n", true, false)),
        );
        assert!(line.ends_with('\n'));
        let trimmed = line.trim_end_matches('\n');
        assert!(trimmed.contains("\\u0001"));
        assert!(trimmed.contains("\\u0007"));
        assert!(trimmed.contains("\\u001f"));
        assert!(trimmed.contains("\\n"));

        let parsed: serde_json::Value = serde_json::from_str(trimmed).unwrap();
        assert_eq!(parsed["type"], "commit");
        assert_eq!(parsed["sessionId"], "sess\x01\"1");
        assert_eq!(parsed["keys"], "ni\x07hao");
        assert_eq!(parsed["text"], "a\x1fb\n");
        assert_eq!(parsed["isNew"], true);
        assert_eq!(parsed["update"], false);
    }
}
