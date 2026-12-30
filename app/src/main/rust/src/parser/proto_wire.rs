//! Zero-allocation protobuf wire reader (no prost/codegen bloat, crash-proof bounds checks).

use crate::models::{EngineError, EngineResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireType {
    Varint = 0,
    Fixed64 = 1,
    LengthDelimited = 2,
    StartGroup = 3,
    EndGroup = 4,
    Fixed32 = 5,
}

#[derive(Debug, Clone, Copy)]
pub struct Field<'a> {
    pub number: u32,
    pub wire_type: WireType,
    pub raw_varint: u64,
    pub raw_fixed64: u64,
    pub raw_fixed32: u32,
    pub bytes: &'a [u8],
}

impl<'a> Field<'a> {
    #[inline]
    pub fn as_u64(&self) -> u64 {
        match self.wire_type {
            WireType::Varint => self.raw_varint,
            WireType::Fixed64 => self.raw_fixed64,
            WireType::Fixed32 => self.raw_fixed32 as u64,
            _ => 0,
        }
    }

    #[inline]
    pub fn as_i64(&self) -> i64 {
        self.as_u64() as i64
    }

    #[inline]
    pub fn as_u32(&self) -> u32 {
        self.as_u64() as u32
    }

    #[inline]
    pub fn as_i32(&self) -> i32 {
        self.as_u64() as i32
    }

    #[inline]
    pub fn as_bool(&self) -> bool {
        self.as_u64() != 0
    }

    #[inline]
    pub fn as_f64(&self) -> f64 {
        match self.wire_type {
            WireType::Fixed64 => f64::from_bits(self.raw_fixed64),
            WireType::Fixed32 => f32::from_bits(self.raw_fixed32) as f64,
            WireType::Varint => self.raw_varint as f64,
            _ => 0.0,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &'a str {
        std::str::from_utf8(self.bytes).unwrap_or("")
    }

    #[inline]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    #[inline]
    pub fn reader(&self) -> ProtoReader<'a> {
        ProtoReader::new(self.bytes)
    }
}

/// Bounds-checked streaming protobuf wire reader.
pub struct ProtoReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    #[inline]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }

    #[inline]
    pub fn read_varint(&mut self) -> EngineResult<u64> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if shift < 64 {
                result |= ((b & 0x7F) as u64) << shift;
            }
            if (b & 0x80) == 0 {
                return Ok(result);
            }
            shift = shift.saturating_add(7);
            if shift > 70 {
                return Err(EngineError::CorruptTrace("varint exceeds 10 bytes".into()));
            }
        }
        Err(EngineError::CorruptTrace("truncated varint".into()))
    }

    #[inline]
    pub fn read_fixed32(&mut self) -> EngineResult<u32> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| EngineError::CorruptTrace("fixed32 overflow".into()))?;
        if end > self.data.len() {
            return Err(EngineError::CorruptTrace("truncated fixed32".into()));
        }
        let chunk = &self.data[self.pos..end];
        self.pos = end;
        Ok(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
    }

    #[inline]
    pub fn read_fixed64(&mut self) -> EngineResult<u64> {
        let end = self
            .pos
            .checked_add(8)
            .ok_or_else(|| EngineError::CorruptTrace("fixed64 overflow".into()))?;
        if end > self.data.len() {
            return Err(EngineError::CorruptTrace("truncated fixed64".into()));
        }
        let chunk = &self.data[self.pos..end];
        self.pos = end;
        Ok(u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]))
    }

    #[inline]
    pub fn read_length_delimited(&mut self) -> EngineResult<&'a [u8]> {
        let len = self.read_varint()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| EngineError::CorruptTrace("length-delimited overflow".into()))?;
        if end > self.data.len() {
            return Err(EngineError::CorruptTrace("truncated length-delimited field".into()));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    pub fn next_field(&mut self) -> EngineResult<Option<Field<'a>>> {
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        let tag = self.read_varint()?;
        let number = (tag >> 3) as u32;
        if number == 0 {
            return Err(EngineError::CorruptTrace("invalid protobuf field number 0".into()));
        }
        let wire_type = match tag & 0x07 {
            0 => WireType::Varint,
            1 => WireType::Fixed64,
            2 => WireType::LengthDelimited,
            3 => WireType::StartGroup,
            4 => WireType::EndGroup,
            5 => WireType::Fixed32,
            other => {
                return Err(EngineError::CorruptTrace(format!(
                    "unsupported wire type {other}"
                )))
            }
        };

        let mut field = Field {
            number,
            wire_type,
            raw_varint: 0,
            raw_fixed64: 0,
            raw_fixed32: 0,
            bytes: &[],
        };

        match wire_type {
            WireType::Varint => field.raw_varint = self.read_varint()?,
            WireType::Fixed64 => field.raw_fixed64 = self.read_fixed64()?,
            WireType::Fixed32 => field.raw_fixed32 = self.read_fixed32()?,
            WireType::LengthDelimited => field.bytes = self.read_length_delimited()?,
            WireType::StartGroup => {
                self.skip_group(number)?;
            }
            WireType::EndGroup => {
                return Ok(None);
            }
        }
        Ok(Some(field))
    }

    fn skip_group(&mut self, expected_field: u32) -> EngineResult<()> {
        let mut depth = 1usize;
        while depth > 0 {
            let tag = self.read_varint()?;
            let number = (tag >> 3) as u32;
            match tag & 0x07 {
                0 => {
                    let _ = self.read_varint()?;
                }
                1 => {
                    let _ = self.read_fixed64()?;
                }
                2 => {
                    let _ = self.read_length_delimited()?;
                }
                3 => depth = depth.saturating_add(1),
                4 => {
                    if depth == 1 && number != expected_field {
                        return Err(EngineError::CorruptTrace("mismatched end group tag".into()));
                    }
                    depth -= 1;
                }
                5 => {
                    let _ = self.read_fixed32()?;
                }
                _ => return Err(EngineError::CorruptTrace("invalid wire type in group".into())),
            }
        }
        Ok(())
    }
}

/// Iterator helper over packed repeated varints (e.g. `frame_ids`, `reference_object_id`).
pub fn decode_packed_varints(bytes: &[u8]) -> Vec<u64> {
    let mut r = ProtoReader::new(bytes);
    let mut out = Vec::new();
    while !r.is_eof() {
        match r.read_varint() {
            Ok(v) => out.push(v),
            Err(_) => break,
        }
    }
    out
}

/// ZigZag decode helper for sint32/sint64 fields.
#[inline]
pub fn zigzag_decode_i64(n: u64) -> i64 {
    ((n >> 1) as i64) ^ (-((n & 1) as i64))
}

/// Parse a top-level Perfetto `TracePacket` tag+length framing header from a streaming window.
/// Returns `Ok(Some((payload_start, payload_end)))` if a full packet is present in `buf`,
/// or `Ok(None)` if more bytes are needed from the next mmap window.
pub fn peek_trace_packet_frame(buf: &[u8]) -> EngineResult<Option<(usize, usize)>> {
    if buf.is_empty() {
        return Ok(None);
    }
    let mut r = ProtoReader::new(buf);
    let tag = match r.read_varint() {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let field_num = (tag >> 3) as u32;
    let wire = tag & 0x07;
    if field_num != 1 || wire != 2 {
        return Err(EngineError::CorruptTrace(format!(
            "unexpected top-level Trace field={field_num} wire={wire}"
        )));
    }
    let len = match r.read_varint() {
        Ok(v) => v as usize,
        Err(_) => return Ok(None),
    };
    let header_len = r.position();
    let total = match header_len.checked_add(len) {
        Some(v) => v,
        None => return Err(EngineError::CorruptTrace("packet frame size overflow".into())),
    };
    if total > buf.len() {
        return Ok(None);
    }
    Ok(Some((header_len, total)))
}
