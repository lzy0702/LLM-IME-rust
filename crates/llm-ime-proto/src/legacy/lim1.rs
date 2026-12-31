use crate::ProtoError;
use crate::legacy::msgpack::MsgValue;

pub const LIM1_MAGIC: [u8; 4] = *b"LIM1";

use crate::MAX_FRAME_BYTES;
use crate::legacy::msgpack::{decode_msgpack, encode_msgpack};

pub fn encode_lim1_frame(value: &MsgValue) -> Result<Vec<u8>, ProtoError> {
    let payload = encode_msgpack(value)?;
    let len = u32::try_from(payload.len()).map_err(|_| ProtoError::FrameTooLarge)?;
    if len > MAX_FRAME_BYTES {
        return Err(ProtoError::FrameTooLarge);
    }
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&LIM1_MAGIC);
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_lim1_header(hdr: [u8; 8]) -> Result<usize, ProtoError> {
    if hdr[..4] != LIM1_MAGIC {
        return Err(ProtoError::BadMagic);
    }
    let len = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if len > MAX_FRAME_BYTES {
        return Err(ProtoError::FrameTooLarge);
    }
    usize::try_from(len).map_err(|_| ProtoError::FrameTooLarge)
}

pub fn decode_lim1_frame(frame: &[u8]) -> Result<MsgValue, ProtoError> {
    if frame.len() < 8 {
        return Err(ProtoError::BadMagic);
    }
    let hdr: [u8; 8] = frame[..8].try_into().expect("exact 8-byte header");
    let expected = decode_lim1_header(hdr)?;
    if expected != frame.len() - 8 {
        return Err(ProtoError::LegacyWire("LIM1 frame length mismatch".into()));
    }
    decode_msgpack(&frame[8..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_FRAME_BYTES;

    #[test]
    fn lim1_roundtrip_big_endian_header() {
        let value = MsgValue::Map(vec![("type".into(), MsgValue::String("ping".into()))]);
        let frame = encode_lim1_frame(&value).unwrap();
        assert_eq!(&frame[..4], b"LIM1");
        let len = decode_lim1_header(frame[..8].try_into().unwrap()).unwrap();
        assert_eq!(len, frame.len() - 8);
        let decoded = decode_lim1_frame(&frame).unwrap();
        assert_eq!(decoded, value);
    }

    #[test]
    fn lim1_4mib_exact_vs_plus_one_boundary() {
        let mut exact = [0u8; 8];
        exact[..4].copy_from_slice(&LIM1_MAGIC);
        exact[4..8].copy_from_slice(&MAX_FRAME_BYTES.to_be_bytes());
        assert_eq!(decode_lim1_header(exact), Ok(MAX_FRAME_BYTES as usize));

        let mut plus_one = [0u8; 8];
        plus_one[..4].copy_from_slice(&LIM1_MAGIC);
        plus_one[4..8].copy_from_slice(&(MAX_FRAME_BYTES + 1).to_be_bytes());
        assert_eq!(decode_lim1_header(plus_one), Err(ProtoError::FrameTooLarge));
    }

    #[test]
    fn lim1_rejects_bad_magic_and_length_mismatch() {
        let mut bad = *b"LIM2\x00\x00\x00\x00";
        assert_eq!(decode_lim1_header(bad), Err(ProtoError::BadMagic));
        bad[..4].copy_from_slice(b"LIM1");
        bad[7] = 2;
        assert!(decode_lim1_frame(&bad).is_err());
    }
}
