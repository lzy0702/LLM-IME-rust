use crate::ProtoError;

pub const MAX_NESTING_DEPTH: usize = 32;
pub const MAX_ARRAY_LEN: usize = 4096;
pub const MAX_MAP_LEN: usize = 8192;

#[derive(Debug, Clone, PartialEq)]
pub enum MsgValue {
    Nil,
    Bool(bool),
    UInt(u64),
    Int(i64),
    Double(f64),
    String(String),
    Binary(Vec<u8>),
    Array(Vec<MsgValue>),
    Map(Vec<(String, MsgValue)>),
}

impl MsgValue {
    pub fn find(&self, name: &str) -> Option<&MsgValue> {
        let Self::Map(members) = self else {
            return None;
        };
        members
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }
}

fn legacy_err(msg: impl Into<String>) -> ProtoError {
    ProtoError::LegacyWire(msg.into())
}

fn write_str_header(out: &mut Vec<u8>, len: usize) -> Result<(), ProtoError> {
    if len < 32 {
        out.push(0xa0 | (len as u8));
    } else if len <= 0xff {
        out.push(0xd9);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0xda);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else if let Ok(n) = u32::try_from(len) {
        out.push(0xdb);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        return Err(legacy_err("MessagePack string is too large"));
    }
    Ok(())
}

fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), ProtoError> {
    write_str_header(out, value.len())?;
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn write_uint(out: &mut Vec<u8>, number: u64) {
    if number < 0x80 {
        out.push(number as u8);
    } else if number <= 0xff {
        out.push(0xcc);
        out.push(number as u8);
    } else if number <= 0xffff {
        out.push(0xcd);
        out.extend_from_slice(&(number as u16).to_be_bytes());
    } else if number <= 0xffff_ffff {
        out.push(0xce);
        out.extend_from_slice(&(number as u32).to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&number.to_be_bytes());
    }
}

fn write_value(out: &mut Vec<u8>, value: &MsgValue, depth: usize) -> Result<(), ProtoError> {
    if depth > MAX_NESTING_DEPTH {
        return Err(legacy_err("MessagePack nesting is too deep"));
    }
    match value {
        MsgValue::Nil => out.push(0xc0),
        MsgValue::Bool(b) => out.push(if *b { 0xc3 } else { 0xc2 }),
        MsgValue::UInt(n) => write_uint(out, *n),
        MsgValue::Int(n) => {
            if *n >= 0 {
                write_uint(out, *n as u64);
            } else if *n >= -32 {
                out.push((*n as i8) as u8);
            } else if *n >= -128 {
                out.push(0xd0);
                out.push((*n as i8) as u8);
            } else if *n >= -32768 {
                out.push(0xd1);
                out.extend_from_slice(&(*n as i16).to_be_bytes());
            } else if *n >= i32::MIN as i64 {
                out.push(0xd2);
                out.extend_from_slice(&(*n as i32).to_be_bytes());
            } else {
                out.push(0xd3);
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        MsgValue::Double(d) => {
            out.push(0xcb);
            out.extend_from_slice(&d.to_bits().to_be_bytes());
        }
        MsgValue::String(s) => write_string(out, s)?,
        MsgValue::Binary(bytes) => {
            let len = bytes.len();
            if len <= 0xff {
                out.push(0xc4);
                out.push(len as u8);
            } else if len <= 0xffff {
                out.push(0xc5);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else if let Ok(n) = u32::try_from(len) {
                out.push(0xc6);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                return Err(legacy_err("MessagePack binary is too large"));
            }
            out.extend_from_slice(bytes);
        }
        MsgValue::Array(items) => {
            let len = items.len();
            if len < 16 {
                out.push(0x90 | (len as u8));
            } else if len <= 0xffff {
                out.push(0xdc);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else if let Ok(n) = u32::try_from(len) {
                out.push(0xdd);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                return Err(legacy_err("MessagePack array is too large"));
            }
            for item in items {
                write_value(out, item, depth + 1)?;
            }
        }
        MsgValue::Map(members) => {
            let len = members.len();
            if len < 16 {
                out.push(0x80 | (len as u8));
            } else if len <= 0xffff {
                out.push(0xde);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            } else if let Ok(n) = u32::try_from(len) {
                out.push(0xdf);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                return Err(legacy_err("MessagePack map is too large"));
            }
            for (k, v) in members {
                write_string(out, k)?;
                write_value(out, v, depth + 1)?;
            }
        }
    }
    Ok(())
}

struct Reader<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.input.len() - self.offset
    }

    fn read_byte(&mut self) -> Result<u8, ProtoError> {
        let Some(&b) = self.input.get(self.offset) else {
            return Err(legacy_err("MessagePack is truncated"));
        };
        self.offset += 1;
        Ok(b)
    }

    fn take(&mut self, size: usize) -> Result<&'a [u8], ProtoError> {
        if size > self.remaining() {
            return Err(legacy_err("MessagePack is truncated"));
        }
        let end = self.offset + size;
        let slice = &self.input[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16, ProtoError> {
        let bytes: [u8; 2] = self.take(2)?.try_into().expect("exact 2 bytes");
        Ok(u16::from_be_bytes(bytes))
    }

    fn read_u32(&mut self) -> Result<u32, ProtoError> {
        let bytes: [u8; 4] = self.take(4)?.try_into().expect("exact 4 bytes");
        Ok(u32::from_be_bytes(bytes))
    }

    fn read_u64(&mut self) -> Result<u64, ProtoError> {
        let bytes: [u8; 8] = self.take(8)?.try_into().expect("exact 8 bytes");
        Ok(u64::from_be_bytes(bytes))
    }

    fn read_string(&mut self, size: usize) -> Result<String, ProtoError> {
        let bytes = self.take(size)?;
        let s = std::str::from_utf8(bytes)
            .map_err(|e| legacy_err(format!("MessagePack string is invalid UTF-8: {e}")))?;
        Ok(s.to_owned())
    }

    fn read_binary(&mut self, size: usize) -> Result<Vec<u8>, ProtoError> {
        Ok(self.take(size)?.to_vec())
    }
}

fn read_array(reader: &mut Reader<'_>, size: usize, depth: usize) -> Result<MsgValue, ProtoError> {
    if size > MAX_ARRAY_LEN {
        return Err(legacy_err("MessagePack array is too large"));
    }
    let mut items = Vec::with_capacity(size.min(reader.remaining()));
    for _ in 0..size {
        items.push(read_value(reader, depth + 1)?);
    }
    Ok(MsgValue::Array(items))
}

fn read_map(reader: &mut Reader<'_>, size: usize, depth: usize) -> Result<MsgValue, ProtoError> {
    if size > MAX_MAP_LEN {
        return Err(legacy_err("MessagePack map is too large"));
    }
    let mut members = Vec::with_capacity(size.min(reader.remaining() / 2));
    for _ in 0..size {
        let key = match read_value(reader, depth + 1)? {
            MsgValue::String(s) => s,
            _ => return Err(legacy_err("MessagePack map key is not a string")),
        };
        let value = read_value(reader, depth + 1)?;
        members.push((key, value));
    }
    Ok(MsgValue::Map(members))
}

fn read_value(reader: &mut Reader<'_>, depth: usize) -> Result<MsgValue, ProtoError> {
    if depth > MAX_NESTING_DEPTH {
        return Err(legacy_err("MessagePack nesting is too deep"));
    }
    let prefix = reader.read_byte()?;
    match prefix {
        0x00..=0x7f => Ok(MsgValue::UInt(u64::from(prefix))),
        0xe0..=0xff => Ok(MsgValue::Int(i64::from(prefix as i8))),
        0x80..=0x8f => read_map(reader, usize::from(prefix & 0x0f), depth),
        0x90..=0x9f => read_array(reader, usize::from(prefix & 0x0f), depth),
        0xa0..=0xbf => Ok(MsgValue::String(
            reader.read_string(usize::from(prefix & 0x1f))?,
        )),
        0xc0 => Ok(MsgValue::Nil),
        0xc2 => Ok(MsgValue::Bool(false)),
        0xc3 => Ok(MsgValue::Bool(true)),
        0xc4 => {
            let n = usize::from(reader.read_byte()?);
            Ok(MsgValue::Binary(reader.read_binary(n)?))
        }
        0xc5 => {
            let n = usize::from(reader.read_u16()?);
            Ok(MsgValue::Binary(reader.read_binary(n)?))
        }
        0xc6 => {
            let n = usize::try_from(reader.read_u32()?)
                .map_err(|_| legacy_err("MessagePack binary length overflows usize"))?;
            Ok(MsgValue::Binary(reader.read_binary(n)?))
        }
        0xca => {
            let bits = reader.read_u32()?;
            Ok(MsgValue::Double(f64::from(f32::from_bits(bits))))
        }
        0xcb => {
            let bits = reader.read_u64()?;
            Ok(MsgValue::Double(f64::from_bits(bits)))
        }
        0xcc => Ok(MsgValue::UInt(u64::from(reader.read_byte()?))),
        0xcd => Ok(MsgValue::UInt(u64::from(reader.read_u16()?))),
        0xce => Ok(MsgValue::UInt(u64::from(reader.read_u32()?))),
        0xcf => Ok(MsgValue::UInt(reader.read_u64()?)),
        0xd0 => Ok(MsgValue::Int(i64::from(reader.read_byte()? as i8))),
        0xd1 => Ok(MsgValue::Int(i64::from(reader.read_u16()? as i16))),
        0xd2 => Ok(MsgValue::Int(i64::from(reader.read_u32()? as i32))),
        0xd3 => Ok(MsgValue::Int(reader.read_u64()? as i64)),
        0xd9 => {
            let n = usize::from(reader.read_byte()?);
            Ok(MsgValue::String(reader.read_string(n)?))
        }
        0xda => {
            let n = usize::from(reader.read_u16()?);
            Ok(MsgValue::String(reader.read_string(n)?))
        }
        0xdb => {
            let n = usize::try_from(reader.read_u32()?)
                .map_err(|_| legacy_err("MessagePack string length overflows usize"))?;
            Ok(MsgValue::String(reader.read_string(n)?))
        }
        0xdc => {
            let n = usize::from(reader.read_u16()?);
            read_array(reader, n, depth)
        }
        0xdd => {
            let n = usize::try_from(reader.read_u32()?)
                .map_err(|_| legacy_err("MessagePack array length overflows usize"))?;
            read_array(reader, n, depth)
        }
        0xde => {
            let n = usize::from(reader.read_u16()?);
            read_map(reader, n, depth)
        }
        0xdf => {
            let n = usize::try_from(reader.read_u32()?)
                .map_err(|_| legacy_err("MessagePack map length overflows usize"))?;
            read_map(reader, n, depth)
        }
        other => Err(legacy_err(format!("Unsupported MessagePack prefix {other}"))),
    }
}

pub fn encode_msgpack(value: &MsgValue) -> Result<Vec<u8>, ProtoError> {
    let mut out = Vec::new();
    write_value(&mut out, value, 0)?;
    Ok(out)
}

pub fn decode_msgpack(payload: &[u8]) -> Result<MsgValue, ProtoError> {
    if payload.len() > crate::MAX_FRAME_BYTES as usize {
        return Err(ProtoError::FrameTooLarge);
    }
    let mut reader = Reader::new(payload);
    let value = read_value(&mut reader, 0)?;
    if reader.remaining() != 0 {
        return Err(legacy_err("MessagePack has trailing bytes"));
    }
    Ok(value)
}

pub fn msg_unsigned(value: Option<&MsgValue>, field: &str) -> Result<usize, ProtoError> {
    let Some(value) = value else {
        return Err(legacy_err(format!("Missing numeric field {field}")));
    };
    match value {
        MsgValue::UInt(u) => usize::try_from(*u)
            .map_err(|_| legacy_err("MessagePack number exceeds usize")),
        MsgValue::Int(i) if *i >= 0 => usize::try_from(*i as u64)
            .map_err(|_| legacy_err("MessagePack number exceeds usize")),
        MsgValue::Double(d) if d.is_finite() && *d >= 0.0 && d.floor() == *d => {
            // Convert via u128 so 2^64 (rounded up from u64::MAX in f64) is rejected instead of saturating.
            let n = *d as u128;
            usize::try_from(n).map_err(|_| legacy_err("MessagePack number exceeds usize"))
        }
        _ => Err(legacy_err(format!("Invalid unsigned field {field}"))),
    }
}

pub fn msg_string<'a>(value: Option<&'a MsgValue>, field: &str) -> Result<&'a str, ProtoError> {
    match value {
        Some(MsgValue::String(s)) => Ok(s.as_str()),
        _ => Err(legacy_err(format!("Invalid string field {field}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_FRAME_BYTES;

    #[test]
    fn roundtrip_all_value_variants() {
        let value = MsgValue::Map(vec![
            ("nil".into(), MsgValue::Nil),
            ("false".into(), MsgValue::Bool(false)),
            ("true".into(), MsgValue::Bool(true)),
            ("u_fix".into(), MsgValue::UInt(42)),
            ("u8".into(), MsgValue::UInt(200)),
            ("u16".into(), MsgValue::UInt(50000)),
            ("u32".into(), MsgValue::UInt(70000)),
            ("u64".into(), MsgValue::UInt(u64::MAX)),
            ("i_neg_fix".into(), MsgValue::Int(-1)),
            ("i8".into(), MsgValue::Int(-100)),
            ("i16".into(), MsgValue::Int(-1000)),
            ("i32".into(), MsgValue::Int(-100000)),
            ("i64".into(), MsgValue::Int(i64::MIN)),
            ("dbl".into(), MsgValue::Double(3.25)),
            ("str".into(), MsgValue::String("你好世界".into())),
            ("bin".into(), MsgValue::Binary(vec![0, 1, 2, 255])),
            (
                "arr".into(),
                MsgValue::Array(vec![MsgValue::UInt(1), MsgValue::String("a".into())]),
            ),
        ]);
        let bytes = encode_msgpack(&value).unwrap();
        let decoded = decode_msgpack(&bytes).unwrap();
        assert_eq!(decoded, value);
    }

    #[test]
    fn rejects_nesting_depth_over_32() {
        let mut value = MsgValue::Nil;
        for _ in 0..=MAX_NESTING_DEPTH {
            value = MsgValue::Array(vec![value]);
        }
        assert!(encode_msgpack(&value).is_err());

        let deep_bytes = vec![0x91u8; MAX_NESTING_DEPTH + 2];
        assert!(decode_msgpack(&deep_bytes).is_err());
    }

    #[test]
    fn rejects_array_len_over_4096() {
        // array16 with length 4097
        let mut buf = vec![0xdc, 0x10, 0x01];
        buf.extend(std::iter::repeat_n(0x00, 4097));
        assert!(decode_msgpack(&buf).is_err());
    }

    #[test]
    fn rejects_map_len_over_8192() {
        // map16 with length 8193
        let buf = vec![0xde, 0x20, 0x01];
        assert!(decode_msgpack(&buf).is_err());
    }

    #[test]
    fn rejects_non_string_map_key() {
        // fixmap(1) { 1: nil }
        let buf = [0x81, 0x01, 0xc0];
        assert!(decode_msgpack(&buf).is_err());
    }

    #[test]
    fn rejects_trailing_garbage_bytes() {
        let mut buf = encode_msgpack(&MsgValue::UInt(7)).unwrap();
        buf.push(0x00);
        assert!(decode_msgpack(&buf).is_err());
    }

    #[test]
    fn rejects_truncated_large_string_prefixes_without_oom() {
        // str8 claiming 255 bytes with 0 bytes following
        assert!(decode_msgpack(&[0xd9, 0xff]).is_err());
        // str32 claiming u32::MAX bytes with 0 bytes following
        assert!(decode_msgpack(&[0xdb, 0xff, 0xff, 0xff, 0xff]).is_err());
        // bin32 claiming u32::MAX bytes with 0 bytes following
        assert!(decode_msgpack(&[0xc6, 0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn rejects_payload_over_max_frame_bytes() {
        let oversized = vec![0xc0u8; MAX_FRAME_BYTES as usize + 1];
        assert_eq!(decode_msgpack(&oversized), Err(ProtoError::FrameTooLarge));
    }

    #[test]
    fn msg_unsigned_accepts_integral_double_and_rejects_invalid() {
        assert_eq!(msg_unsigned(Some(&MsgValue::UInt(5)), "n"), Ok(5));
        assert_eq!(msg_unsigned(Some(&MsgValue::Int(9)), "n"), Ok(9));
        assert_eq!(msg_unsigned(Some(&MsgValue::Double(12.0)), "n"), Ok(12));

        assert!(msg_unsigned(Some(&MsgValue::Double(12.5)), "n").is_err());
        assert!(msg_unsigned(Some(&MsgValue::Double(-1.0)), "n").is_err());
        assert!(msg_unsigned(Some(&MsgValue::Double(f64::NAN)), "n").is_err());
        assert!(msg_unsigned(Some(&MsgValue::Double(f64::INFINITY)), "n").is_err());
        assert!(msg_unsigned(Some(&MsgValue::Int(-1)), "n").is_err());
        assert!(msg_unsigned(Some(&MsgValue::String("12".into())), "n").is_err());
        assert!(msg_unsigned(None, "n").is_err());
    }
}
