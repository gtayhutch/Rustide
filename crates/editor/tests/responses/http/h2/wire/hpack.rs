//! Response-only HPACK after acknowledgment of a zero-sized table.
use super::{
    Failure, H2Headers, H2Part, INVALID, MAX_FIELD_BYTES, MAX_HEADER_BYTES, huffman, tables::STATIC,
};

fn take(input: &mut &[u8]) -> Result<u8, Failure> {
    let (&first, rest) = input.split_first().ok_or(INVALID)?;
    *input = rest;
    Ok(first)
}

// Every admissible operand fits in 15 bits. Refuse redundant long forms.
pub(super) fn integer(input: &mut &[u8], prefix: u8) -> Result<usize, Failure> {
    let mask = (1usize << prefix) - 1;
    let mut value = usize::from(take(input)?) & mask;
    if value < mask {
        return Ok(value);
    }
    for shift in [0, 7, 14] {
        let byte = take(input)?;
        value += usize::from(byte & 127) << shift;
        if value > MAX_HEADER_BYTES || (shift != 0 && byte == 0) {
            return Err(INVALID);
        }
        if byte < 128 {
            return Ok(value);
        }
    }
    Err(INVALID)
}

fn literal<'a>(
    input: &mut &[u8],
    out: &'a mut [u8],
    sink: &H2Headers,
) -> Result<&'a [u8], Failure> {
    let compressed = input.first().ok_or(INVALID)? & 128 != 0;
    let length = integer(input, 7)?;
    let (bytes, rest) = input.split_at_checked(length).ok_or(INVALID)?;
    *input = rest;
    let used = if compressed {
        huffman::decode(bytes, out, || sink.remaining_field_bytes().map(drop))?
    } else {
        out.get_mut(..length).ok_or(INVALID)?.copy_from_slice(bytes);
        length
    };
    Ok(&out[..used])
}

fn status(value: &[u8]) -> Result<u16, Failure> {
    if value.len() != 3 || !value.iter().all(u8::is_ascii_digit) {
        return Err(INVALID);
    }
    Ok(value.iter().fold(0, |n, b| n * 10 + u16::from(b - b'0')))
}

pub(super) fn decode(input: &[u8], sink: &mut H2Headers) -> Result<(), Failure> {
    // This fresh connection has exactly one reduction, from 4096 to zero.
    // Insertions evict themselves immediately. Only static references exist.
    let mut input = input.strip_prefix(&[0x20]).ok_or(INVALID)?;
    let mut scratch = [0; MAX_FIELD_BYTES];
    let mut first = true;
    while let Some(&tag) = input.first() {
        let available = sink.remaining_field_bytes()?;
        let prefix = match tag {
            0x80.. => 7,                   // indexed
            0x40.. => 6,                   // literal with incremental indexing
            0x20.. => return Err(INVALID), // another table update
            _ => 4,                        // never indexed or without indexing
        };
        let index = integer(&mut input, prefix)?;
        let name_limit = if first { b":status".len() } else { available };
        let (name, indexed_value) = if index == 0 {
            if prefix == 7 {
                return Err(INVALID);
            }
            (literal(&mut input, &mut scratch[..name_limit], sink)?, None)
        } else {
            let &(name, value) = STATIC.get(index - 1).ok_or(INVALID)?;
            (name, (prefix == 7).then_some(value))
        };
        let limit = if first {
            if name != b":status" {
                return Err(INVALID);
            }
            3
        } else {
            if name.starts_with(b":") || name.iter().any(u8::is_ascii_uppercase) {
                return Err(INVALID);
            }
            sink.push(H2Part::Name(name))?;
            sink.remaining_field_bytes()?
        };
        let value = match indexed_value {
            Some(bytes) => bytes,
            None => literal(&mut input, &mut scratch[..limit], sink)?,
        };
        if first {
            sink.push(H2Part::Status(status(value)?))?;
            first = false;
        } else {
            if matches!(value.first(), Some(b' ' | b'\t'))
                || matches!(value.last(), Some(b' ' | b'\t'))
            {
                return Err(INVALID);
            }
            if !value.is_empty() {
                sink.push(H2Part::Value(value))?;
            }
            sink.push(H2Part::EndField)?;
        }
    }
    if first { Err(INVALID) } else { Ok(()) }
}
