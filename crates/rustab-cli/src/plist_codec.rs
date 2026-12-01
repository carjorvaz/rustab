use std::collections::BTreeMap;
use std::fmt;

pub const MAX_PLIST_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_NESTING_DEPTH: usize = 64;
pub const MAX_OBJECT_COUNT: usize = 1_000_000;
pub const APPLE_EPOCH_UNIX_SECS: i64 = 978_307_200;

const BPLIST_HEADER: &[u8; 8] = b"bplist00";
const BPLIST_TRAILER_LEN: usize = 32;
const BPLIST_MIN_LEN: usize = BPLIST_HEADER.len() + BPLIST_TRAILER_LEN;
const MAX_PREALLOC_CAPACITY: usize = 4096;
const MIN_XML_UNIX_SECS: i64 = -62_135_596_800;
const MAX_XML_UNIX_SECS: i64 = 253_402_300_799;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistError {
    InputTooLarge { len: usize, max: usize },
    UnexpectedEof,
    InvalidHeader,
    InvalidTrailer(&'static str),
    InvalidOffset { index: u64, offset: u64 },
    InvalidObjectRef { index: u64, num_objects: u64 },
    CyclicReference { index: u64 },
    NestingDepthExceeded { max: usize },
    ObjectCountExceeded { max: usize },
    InvalidMarker(u8),
    InvalidLength,
    InvalidDictionaryKey,
    InvalidUtf8,
    InvalidUtf16,
    InvalidDate(String),
    InvalidNumber(String),
    InvalidBase64,
    InvalidXml(String),
    InvalidXmlEntity(String),
}

impl fmt::Display for PlistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { len, max } => {
                write!(f, "plist size {len} exceeds maximum {max} bytes")
            }
            Self::UnexpectedEof => f.write_str("unexpected end of plist input"),
            Self::InvalidHeader => f.write_str("invalid plist header"),
            Self::InvalidTrailer(reason) => write!(f, "invalid binary plist trailer: {reason}"),
            Self::InvalidOffset { index, offset } => {
                write!(
                    f,
                    "binary plist object {index} has out-of-bounds offset {offset}"
                )
            }
            Self::InvalidObjectRef { index, num_objects } => {
                write!(
                    f,
                    "binary plist object reference {index} out of range (num_objects={num_objects})"
                )
            }
            Self::CyclicReference { index } => {
                write!(
                    f,
                    "binary plist contains cyclic reference to object {index}"
                )
            }
            Self::NestingDepthExceeded { max } => {
                write!(f, "plist nesting depth exceeds maximum {max}")
            }
            Self::ObjectCountExceeded { max } => {
                write!(f, "plist object count exceeds maximum {max}")
            }
            Self::InvalidMarker(marker) => {
                write!(f, "invalid binary plist marker 0x{marker:02x}")
            }
            Self::InvalidLength => f.write_str("invalid binary plist object length"),
            Self::InvalidDictionaryKey => f.write_str("plist dictionary key must be a string"),
            Self::InvalidUtf8 => f.write_str("plist string is not valid UTF-8"),
            Self::InvalidUtf16 => f.write_str("plist UTF-16BE string contains invalid surrogates"),
            Self::InvalidDate(value) => write!(f, "invalid plist date: {value}"),
            Self::InvalidNumber(value) => write!(f, "invalid plist number: {value}"),
            Self::InvalidBase64 => f.write_str("invalid base64 in plist <data>"),
            Self::InvalidXml(reason) => write!(f, "invalid XML plist: {reason}"),
            Self::InvalidXmlEntity(entity) => write!(f, "invalid XML entity: &{entity};"),
        }
    }
}

impl std::error::Error for PlistError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlistDate {
    apple_epoch_secs: f64,
}

impl PlistDate {
    pub fn from_apple_epoch_secs(secs: f64) -> Result<Self, PlistError> {
        if !secs.is_finite() {
            return Err(PlistError::InvalidDate("non-finite date value".to_string()));
        }
        Ok(Self {
            apple_epoch_secs: secs,
        })
    }

    pub const fn apple_epoch_secs(self) -> f64 {
        self.apple_epoch_secs
    }

    pub fn to_xml_format(self) -> String {
        let rounded = self.apple_epoch_secs.round();
        let min_apple = (MIN_XML_UNIX_SECS - APPLE_EPOCH_UNIX_SECS) as f64;
        let max_apple = (MAX_XML_UNIX_SECS - APPLE_EPOCH_UNIX_SECS) as f64;
        let clamped = rounded.clamp(min_apple, max_apple) as i64;
        let unix_secs = clamped.saturating_add(APPLE_EPOCH_UNIX_SECS);
        let days = unix_secs.div_euclid(86_400);
        let secs_of_day = unix_secs.rem_euclid(86_400) as u32;
        let hour = secs_of_day / 3_600;
        let minute = (secs_of_day % 3_600) / 60;
        let second = secs_of_day % 60;
        let (year, month, day) = civil_from_days(days);
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    }

    pub fn parse_xml_format(raw: &str) -> Result<Self, PlistError> {
        let bytes = raw.as_bytes();
        if bytes.len() < 20 || !bytes.ends_with(b"Z") {
            return Err(PlistError::InvalidDate(raw.to_string()));
        }
        let body = &raw[..raw.len() - 1];
        let (main, frac_secs) = match body.split_once('.') {
            Some((prefix, frac)) => {
                if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(PlistError::InvalidDate(raw.to_string()));
                }
                let parsed_frac = format!("0.{frac}")
                    .parse::<f64>()
                    .map_err(|_| PlistError::InvalidDate(raw.to_string()))?;
                (prefix, parsed_frac)
            }
            None => (body, 0.0),
        };

        let main_bytes = main.as_bytes();
        if main_bytes.len() != 19
            || main_bytes[4] != b'-'
            || main_bytes[7] != b'-'
            || main_bytes[10] != b'T'
            || main_bytes[13] != b':'
            || main_bytes[16] != b':'
        {
            return Err(PlistError::InvalidDate(raw.to_string()));
        }

        let year = parse_fixed_u32(&main[0..4], raw)? as i64;
        let month = parse_fixed_u32(&main[5..7], raw)?;
        let day = parse_fixed_u32(&main[8..10], raw)?;
        let hour = parse_fixed_u32(&main[11..13], raw)?;
        let minute = parse_fixed_u32(&main[14..16], raw)?;
        let second = parse_fixed_u32(&main[17..19], raw)?;

        if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
            return Err(PlistError::InvalidDate(raw.to_string()));
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return Err(PlistError::InvalidDate(raw.to_string()));
        }

        let days = days_from_civil(year, month, day);
        let unix_secs = days
            .checked_mul(86_400)
            .and_then(|d| d.checked_add((hour * 3_600 + minute * 60 + second) as i64))
            .ok_or_else(|| PlistError::InvalidDate(raw.to_string()))?;
        let apple_secs = (unix_secs - APPLE_EPOCH_UNIX_SECS) as f64 + frac_secs;
        Self::from_apple_epoch_secs(apple_secs)
    }
}

fn parse_fixed_u32(slice: &str, full: &str) -> Result<u32, PlistError> {
    if !slice.bytes().all(|b| b.is_ascii_digit()) {
        return Err(PlistError::InvalidDate(full.to_string()));
    }
    slice
        .parse::<u32>()
        .map_err(|_| PlistError::InvalidDate(full.to_string()))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn civil_from_days(days_since_unix: i64) -> (i64, u32, u32) {
    let z = days_since_unix + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlistValue {
    Null,
    Boolean(bool),
    Integer(i128),
    Real(f64),
    Date(PlistDate),
    Data(Vec<u8>),
    String(String),
    Uid(u64),
    Array(Vec<PlistValue>),
    Dictionary(BTreeMap<String, PlistValue>),
}

impl PlistValue {
    pub fn as_dictionary(&self) -> Option<&BTreeMap<String, PlistValue>> {
        match self {
            Self::Dictionary(dict) => Some(dict),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PlistValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_string(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    pub fn as_boolean(&self) -> Option<bool> {
        match self {
            Self::Boolean(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_integer(&self) -> Option<i128> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_real(&self) -> Option<f64> {
        match self {
            Self::Real(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_date(&self) -> Option<PlistDate> {
        match self {
            Self::Date(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_data(&self) -> Option<&[u8]> {
        match self {
            Self::Data(value) => Some(value.as_slice()),
            _ => None,
        }
    }

    pub fn as_uid(&self) -> Option<u64> {
        match self {
            Self::Uid(value) => Some(*value),
            _ => None,
        }
    }

    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

pub fn parse_plist(bytes: &[u8]) -> Result<PlistValue, PlistError> {
    if bytes.len() > MAX_PLIST_BYTES {
        return Err(PlistError::InputTooLarge {
            len: bytes.len(),
            max: MAX_PLIST_BYTES,
        });
    }
    if bytes.is_empty() {
        return Err(PlistError::UnexpectedEof);
    }
    if bytes.starts_with(BPLIST_HEADER) {
        decode_bplist(bytes)
    } else {
        decode_xml_plist(bytes)
    }
}

struct BplistDecoder<'a> {
    bytes: &'a [u8],
    data_region: &'a [u8],
    offset_int_size: usize,
    object_ref_size: usize,
    num_objects: u64,
    offset_table_offset: usize,
    active_stack: Vec<u64>,
    decoded_nodes: usize,
}

fn decode_bplist(bytes: &[u8]) -> Result<PlistValue, PlistError> {
    if bytes.len() < BPLIST_MIN_LEN {
        return Err(PlistError::UnexpectedEof);
    }
    if &bytes[..BPLIST_HEADER.len()] != BPLIST_HEADER {
        return Err(PlistError::InvalidHeader);
    }

    let trailer_start = bytes.len() - BPLIST_TRAILER_LEN;
    let trailer = &bytes[trailer_start..];
    let offset_int_size = trailer[6];
    let object_ref_size = trailer[7];
    if !matches!(offset_int_size, 1 | 2 | 4 | 8) {
        return Err(PlistError::InvalidTrailer("unsupported offset_int_size"));
    }
    if !matches!(object_ref_size, 1 | 2 | 4 | 8) {
        return Err(PlistError::InvalidTrailer("unsupported object_ref_size"));
    }

    let num_objects = u64::from_be_bytes([
        trailer[8],
        trailer[9],
        trailer[10],
        trailer[11],
        trailer[12],
        trailer[13],
        trailer[14],
        trailer[15],
    ]);
    let top_object = u64::from_be_bytes([
        trailer[16],
        trailer[17],
        trailer[18],
        trailer[19],
        trailer[20],
        trailer[21],
        trailer[22],
        trailer[23],
    ]);
    let offset_table_offset_u64 = u64::from_be_bytes([
        trailer[24],
        trailer[25],
        trailer[26],
        trailer[27],
        trailer[28],
        trailer[29],
        trailer[30],
        trailer[31],
    ]);

    if num_objects == 0 {
        return Err(PlistError::InvalidTrailer("num_objects must be non-zero"));
    }
    if num_objects > MAX_OBJECT_COUNT as u64 {
        return Err(PlistError::ObjectCountExceeded {
            max: MAX_OBJECT_COUNT,
        });
    }
    if top_object >= num_objects {
        return Err(PlistError::InvalidObjectRef {
            index: top_object,
            num_objects,
        });
    }

    let trailer_start_u64 = trailer_start as u64;
    if offset_table_offset_u64 < BPLIST_HEADER.len() as u64
        || offset_table_offset_u64 > trailer_start_u64
    {
        return Err(PlistError::InvalidTrailer(
            "offset_table_offset out of bounds",
        ));
    }
    let offset_table_bytes = num_objects
        .checked_mul(offset_int_size as u64)
        .ok_or(PlistError::InvalidTrailer("offset table size overflow"))?;
    let offset_table_end = offset_table_offset_u64
        .checked_add(offset_table_bytes)
        .ok_or(PlistError::InvalidTrailer("offset table end overflow"))?;
    if offset_table_end > trailer_start_u64 {
        return Err(PlistError::InvalidTrailer(
            "offset table overlaps trailer or exceeds input",
        ));
    }

    let offset_table_offset = usize::try_from(offset_table_offset_u64)
        .map_err(|_| PlistError::InvalidTrailer("offset_table_offset overflows usize"))?;

    let mut decoder = BplistDecoder {
        bytes,
        data_region: &bytes[..offset_table_offset],
        offset_int_size: offset_int_size as usize,
        object_ref_size: object_ref_size as usize,
        num_objects,
        offset_table_offset,
        active_stack: Vec::with_capacity(16),
        decoded_nodes: 0,
    };

    decoder.decode_object(top_object, 0)
}

impl<'a> BplistDecoder<'a> {
    fn object_offset(&self, index: u64) -> Result<usize, PlistError> {
        if index >= self.num_objects {
            return Err(PlistError::InvalidObjectRef {
                index,
                num_objects: self.num_objects,
            });
        }
        let idx_usize = usize::try_from(index).map_err(|_| PlistError::InvalidObjectRef {
            index,
            num_objects: self.num_objects,
        })?;
        let rel = idx_usize
            .checked_mul(self.offset_int_size)
            .ok_or(PlistError::InvalidTrailer("offset index overflow"))?;
        let pos = self
            .offset_table_offset
            .checked_add(rel)
            .ok_or(PlistError::InvalidTrailer("offset position overflow"))?;
        let raw_offset = read_be_u64(self.bytes, pos, self.offset_int_size)?;
        if raw_offset < BPLIST_HEADER.len() as u64 || raw_offset >= self.data_region.len() as u64 {
            return Err(PlistError::InvalidOffset {
                index,
                offset: raw_offset,
            });
        }
        usize::try_from(raw_offset).map_err(|_| PlistError::InvalidOffset {
            index,
            offset: raw_offset,
        })
    }

    fn decode_object(&mut self, index: u64, depth: usize) -> Result<PlistValue, PlistError> {
        self.decoded_nodes =
            self.decoded_nodes
                .checked_add(1)
                .ok_or(PlistError::ObjectCountExceeded {
                    max: MAX_OBJECT_COUNT,
                })?;
        if self.decoded_nodes > MAX_OBJECT_COUNT {
            return Err(PlistError::ObjectCountExceeded {
                max: MAX_OBJECT_COUNT,
            });
        }
        if self.active_stack.contains(&index) {
            return Err(PlistError::CyclicReference { index });
        }

        let offset = self.object_offset(index)?;
        let marker = *self
            .data_region
            .get(offset)
            .ok_or(PlistError::UnexpectedEof)?;
        let tag = marker >> 4;
        let info = marker & 0x0F;

        self.active_stack.push(index);
        let result = self.decode_at_offset(offset, tag, info, depth);
        let popped = self.active_stack.pop();
        assert_eq!(popped, Some(index));
        result
    }

    fn decode_at_offset(
        &mut self,
        offset: usize,
        tag: u8,
        info: u8,
        depth: usize,
    ) -> Result<PlistValue, PlistError> {
        match tag {
            0x0 => match info {
                0x0 => Ok(PlistValue::Null),
                0x8 => Ok(PlistValue::Boolean(false)),
                0x9 => Ok(PlistValue::Boolean(true)),
                _ => Err(PlistError::InvalidMarker((tag << 4) | info)),
            },
            0x1 => {
                let (value, _) = self.read_bplist_int(offset)?;
                Ok(PlistValue::Integer(value))
            }
            0x2 => match info {
                0x2 => {
                    let slice = self.data_slice(offset + 1, 4)?;
                    let val = f32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]);
                    Ok(PlistValue::Real(f64::from(val)))
                }
                0x3 => {
                    let slice = self.data_slice(offset + 1, 8)?;
                    let val = f64::from_be_bytes([
                        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6],
                        slice[7],
                    ]);
                    Ok(PlistValue::Real(val))
                }
                _ => Err(PlistError::InvalidMarker((tag << 4) | info)),
            },
            0x3 => {
                if info != 0x3 {
                    return Err(PlistError::InvalidMarker((tag << 4) | info));
                }
                let slice = self.data_slice(offset + 1, 8)?;
                let secs = f64::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                ]);
                Ok(PlistValue::Date(PlistDate::from_apple_epoch_secs(secs)?))
            }
            0x4 => {
                let (len, start) = self.read_count(offset, info)?;
                let slice = self.data_slice(start, len)?;
                Ok(PlistValue::Data(slice.to_vec()))
            }
            0x5 => {
                let (len, start) = self.read_count(offset, info)?;
                let slice = self.data_slice(start, len)?;
                if !slice.is_ascii() {
                    return Err(PlistError::InvalidUtf8);
                }
                let text = std::str::from_utf8(slice).map_err(|_| PlistError::InvalidUtf8)?;
                Ok(PlistValue::String(text.to_string()))
            }
            0x6 => {
                let (units, start) = self.read_count(offset, info)?;
                let byte_len = units.checked_mul(2).ok_or(PlistError::InvalidLength)?;
                let slice = self.data_slice(start, byte_len)?;
                let mut out = String::with_capacity(units.min(MAX_PREALLOC_CAPACITY));
                let iter = slice
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
                for decoded in char::decode_utf16(iter) {
                    let ch = decoded.map_err(|_| PlistError::InvalidUtf16)?;
                    out.push(ch);
                }
                Ok(PlistValue::String(out))
            }
            0x7 => {
                let (len, start) = self.read_count(offset, info)?;
                let slice = self.data_slice(start, len)?;
                let text = std::str::from_utf8(slice).map_err(|_| PlistError::InvalidUtf8)?;
                Ok(PlistValue::String(text.to_string()))
            }
            0x8 => {
                let byte_len = (info as usize) + 1;
                let slice = self.data_slice(offset + 1, byte_len)?;
                let uid = read_be_u64_from_slice(slice)?;
                Ok(PlistValue::Uid(uid))
            }
            0xA => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(PlistError::NestingDepthExceeded {
                        max: MAX_NESTING_DEPTH,
                    });
                }
                let (count, start) = self.read_count(offset, info)?;
                let byte_len = count
                    .checked_mul(self.object_ref_size)
                    .ok_or(PlistError::InvalidLength)?;
                let _ = self.data_slice(start, byte_len)?;

                let mut items = Vec::with_capacity(count.min(MAX_PREALLOC_CAPACITY));
                for idx in 0..count {
                    let ref_pos = start + idx * self.object_ref_size;
                    let child_ref = read_be_u64(self.data_region, ref_pos, self.object_ref_size)?;
                    let child = self.decode_object(child_ref, depth + 1)?;
                    items.push(child);
                }
                Ok(PlistValue::Array(items))
            }
            0xD => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(PlistError::NestingDepthExceeded {
                        max: MAX_NESTING_DEPTH,
                    });
                }
                let (count, start) = self.read_count(offset, info)?;
                let total_refs = count.checked_mul(2).ok_or(PlistError::InvalidLength)?;
                let byte_len = total_refs
                    .checked_mul(self.object_ref_size)
                    .ok_or(PlistError::InvalidLength)?;
                let _ = self.data_slice(start, byte_len)?;
                let values_start = start + count * self.object_ref_size;

                let mut map = BTreeMap::new();
                for idx in 0..count {
                    let key_pos = start + idx * self.object_ref_size;
                    let val_pos = values_start + idx * self.object_ref_size;
                    let key_ref = read_be_u64(self.data_region, key_pos, self.object_ref_size)?;
                    let val_ref = read_be_u64(self.data_region, val_pos, self.object_ref_size)?;
                    let key = match self.decode_object(key_ref, depth + 1)? {
                        PlistValue::String(text) => text,
                        _ => return Err(PlistError::InvalidDictionaryKey),
                    };
                    let val = self.decode_object(val_ref, depth + 1)?;
                    map.insert(key, val);
                }
                Ok(PlistValue::Dictionary(map))
            }
            _ => Err(PlistError::InvalidMarker((tag << 4) | info)),
        }
    }

    fn data_slice(&self, start: usize, len: usize) -> Result<&'a [u8], PlistError> {
        let end = start.checked_add(len).ok_or(PlistError::InvalidLength)?;
        self.data_region
            .get(start..end)
            .ok_or(PlistError::UnexpectedEof)
    }

    fn read_bplist_int(&self, offset: usize) -> Result<(i128, usize), PlistError> {
        let marker = *self
            .data_region
            .get(offset)
            .ok_or(PlistError::UnexpectedEof)?;
        if (marker >> 4) != 0x1 {
            return Err(PlistError::InvalidMarker(marker));
        }
        let info = marker & 0x0F;
        if info > 4 {
            return Err(PlistError::InvalidMarker(marker));
        }
        let len = 1usize << info;
        let slice = self.data_slice(offset + 1, len)?;
        let value = match len {
            1 => i128::from(slice[0]),
            2 => i128::from(u16::from_be_bytes([slice[0], slice[1]])),
            4 => i128::from(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])),
            8 => i128::from(i64::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ])),
            16 => i128::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                slice[8], slice[9], slice[10], slice[11], slice[12], slice[13], slice[14],
                slice[15],
            ]),
            _ => unreachable!("info <= 4 guarantees 1, 2, 4, 8, or 16"),
        };
        Ok((value, offset + 1 + len))
    }

    fn read_count(&self, offset: usize, info: u8) -> Result<(usize, usize), PlistError> {
        if info < 0x0F {
            return Ok((info as usize, offset + 1));
        }
        let (raw, next_offset) = self.read_bplist_int(offset + 1)?;
        if raw < 0 {
            return Err(PlistError::InvalidLength);
        }
        let count = usize::try_from(raw).map_err(|_| PlistError::InvalidLength)?;
        Ok((count, next_offset))
    }
}

fn read_be_u64(bytes: &[u8], start: usize, width: usize) -> Result<u64, PlistError> {
    let end = start.checked_add(width).ok_or(PlistError::InvalidLength)?;
    let slice = bytes.get(start..end).ok_or(PlistError::UnexpectedEof)?;
    read_be_u64_from_slice(slice)
}

fn read_be_u64_from_slice(slice: &[u8]) -> Result<u64, PlistError> {
    if slice.is_empty() {
        return Err(PlistError::InvalidLength);
    }
    if slice.len() > 8 {
        if slice[..slice.len() - 8].iter().any(|&b| b != 0) {
            return Err(PlistError::InvalidLength);
        }
        return read_be_u64_from_slice(&slice[slice.len() - 8..]);
    }
    let mut acc: u64 = 0;
    for &byte in slice {
        acc = (acc << 8) | u64::from(byte);
    }
    Ok(acc)
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

fn decode_xml_plist(bytes: &[u8]) -> Result<PlistValue, PlistError> {
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let src = std::str::from_utf8(trimmed).map_err(|_| PlistError::InvalidUtf8)?;
    let mut parser = XmlParser {
        src,
        pos: 0,
        nodes: 0,
    };
    parser.parse_document()
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn parse_document(&mut self) -> Result<PlistValue, PlistError> {
        self.skip_prolog()?;
        let self_closing = self.expect_open_plist()?;
        if self_closing {
            return Err(PlistError::InvalidXml(
                "empty <plist/> has no root value".to_string(),
            ));
        }
        self.skip_ws_and_comments()?;
        if self.rest().starts_with("</") {
            return Err(PlistError::InvalidXml(
                "empty <plist> has no root value".to_string(),
            ));
        }
        let root = self.parse_value(0)?;
        self.skip_ws_and_comments()?;
        self.expect_close_tag("plist")?;
        self.skip_ws_and_comments()?;
        if self.pos != self.src.len() {
            return Err(PlistError::InvalidXml(
                "unexpected trailing content after </plist>".to_string(),
            ));
        }
        Ok(root)
    }

    fn skip_ascii_ws(&mut self) {
        let rest = self.rest().as_bytes();
        let mut idx = 0;
        while idx < rest.len() && rest[idx].is_ascii_whitespace() {
            idx += 1;
        }
        self.pos += idx;
    }

    fn skip_prolog(&mut self) -> Result<(), PlistError> {
        loop {
            self.skip_ascii_ws();
            let rest = self.rest();
            if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| PlistError::InvalidXml("unterminated XML PI".to_string()))?;
                self.pos += end + 2;
            } else if rest.starts_with("<!--") {
                self.skip_comment()?;
            } else if rest.starts_with("<!DOCTYPE") {
                self.skip_doctype()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), PlistError> {
        loop {
            self.skip_ascii_ws();
            if self.rest().starts_with("<!--") {
                self.skip_comment()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn skip_comment(&mut self) -> Result<(), PlistError> {
        assert!(self.rest().starts_with("<!--"));
        let after = &self.rest()[4..];
        let end = after
            .find("-->")
            .ok_or_else(|| PlistError::InvalidXml("unterminated XML comment".to_string()))?;
        self.pos += 4 + end + 3;
        Ok(())
    }

    fn skip_doctype(&mut self) -> Result<(), PlistError> {
        assert!(self.rest().starts_with("<!DOCTYPE"));
        let bytes = self.src.as_bytes();
        let mut i = self.pos + 9;
        let mut bracket_depth: usize = 0;
        let mut quote: Option<u8> = None;

        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'[' => {
                    bracket_depth = bracket_depth.saturating_add(1);
                }
                b']' => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                }
                b'>' if bracket_depth == 0 => {
                    self.pos = i + 1;
                    return Ok(());
                }
                _ => {}
            }
            i += 1;
        }
        Err(PlistError::InvalidXml(
            "unterminated DOCTYPE declaration".to_string(),
        ))
    }

    fn expect_open_plist(&mut self) -> Result<bool, PlistError> {
        if !self.rest().starts_with("<plist") {
            return Err(PlistError::InvalidHeader);
        }
        self.pos += 6;
        let bytes = self.src.as_bytes();
        if let Some(&next) = bytes.get(self.pos) {
            if !next.is_ascii_whitespace() && next != b'>' && next != b'/' {
                return Err(PlistError::InvalidHeader);
            }
        } else {
            return Err(PlistError::UnexpectedEof);
        }

        let mut quote: Option<u8> = None;
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    quote = Some(b);
                    self.pos += 1;
                }
                b'<' => {
                    return Err(PlistError::InvalidXml(
                        "unexpected '<' inside <plist> start tag".to_string(),
                    ));
                }
                b'/' => {
                    if bytes.get(self.pos + 1) == Some(&b'>') {
                        self.pos += 2;
                        return Ok(true);
                    }
                    return Err(PlistError::InvalidXml(
                        "unexpected '/' inside <plist> start tag".to_string(),
                    ));
                }
                b'>' => {
                    self.pos += 1;
                    return Ok(false);
                }
                _ => self.pos += 1,
            }
        }
        Err(PlistError::UnexpectedEof)
    }

    fn read_start_tag(&mut self) -> Result<(&'a str, bool), PlistError> {
        let bytes = self.src.as_bytes();
        if bytes.get(self.pos) != Some(&b'<') {
            return Err(PlistError::InvalidXml(
                "expected opening XML tag".to_string(),
            ));
        }
        self.pos += 1;
        let name_start = self.pos;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_alphabetic() {
            self.pos += 1;
        }
        if self.pos == name_start {
            return Err(PlistError::InvalidXml(
                "empty or invalid tag name".to_string(),
            ));
        }
        let name = &self.src[name_start..self.pos];
        self.skip_ascii_ws();
        match bytes.get(self.pos) {
            Some(&b'>') => {
                self.pos += 1;
                Ok((name, false))
            }
            Some(&b'/') if bytes.get(self.pos + 1) == Some(&b'>') => {
                self.pos += 2;
                Ok((name, true))
            }
            None => Err(PlistError::UnexpectedEof),
            _ => Err(PlistError::InvalidXml(format!(
                "malformed start tag <{name}>"
            ))),
        }
    }

    fn expect_close_tag(&mut self, expected: &str) -> Result<(), PlistError> {
        if !self.rest().starts_with("</") {
            return Err(PlistError::InvalidXml(format!(
                "expected closing tag </{expected}>"
            )));
        }
        self.pos += 2;
        if !self.rest().starts_with(expected) {
            return Err(PlistError::InvalidXml(format!(
                "mismatched closing tag, expected </{expected}>"
            )));
        }
        self.pos += expected.len();
        self.skip_ascii_ws();
        if self.src.as_bytes().get(self.pos) != Some(&b'>') {
            return Err(PlistError::InvalidXml(format!(
                "malformed closing tag </{expected}>"
            )));
        }
        self.pos += 1;
        Ok(())
    }

    fn parse_value(&mut self, depth: usize) -> Result<PlistValue, PlistError> {
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or(PlistError::ObjectCountExceeded {
                max: MAX_OBJECT_COUNT,
            })?;
        if self.nodes > MAX_OBJECT_COUNT {
            return Err(PlistError::ObjectCountExceeded {
                max: MAX_OBJECT_COUNT,
            });
        }

        let (tag, self_closing) = self.read_start_tag()?;
        match tag {
            "true" => {
                if !self_closing {
                    self.skip_ws_and_comments()?;
                    self.expect_close_tag("true")?;
                }
                Ok(PlistValue::Boolean(true))
            }
            "false" => {
                if !self_closing {
                    self.skip_ws_and_comments()?;
                    self.expect_close_tag("false")?;
                }
                Ok(PlistValue::Boolean(false))
            }
            "string" => {
                if self_closing {
                    Ok(PlistValue::String(String::new()))
                } else {
                    let text = self.parse_text_until("string")?;
                    Ok(PlistValue::String(text))
                }
            }
            "integer" => {
                if self_closing {
                    return Err(PlistError::InvalidNumber("empty <integer/>".to_string()));
                }
                let text = self.parse_text_until("integer")?;
                let value = parse_xml_integer(text.trim())?;
                Ok(PlistValue::Integer(value))
            }
            "real" => {
                if self_closing {
                    return Err(PlistError::InvalidNumber("empty <real/>".to_string()));
                }
                let text = self.parse_text_until("real")?;
                let value = parse_xml_real(text.trim())?;
                Ok(PlistValue::Real(value))
            }
            "date" => {
                if self_closing {
                    return Err(PlistError::InvalidDate("empty <date/>".to_string()));
                }
                let text = self.parse_text_until("date")?;
                let date = PlistDate::parse_xml_format(text.trim())?;
                Ok(PlistValue::Date(date))
            }
            "data" => {
                if self_closing {
                    Ok(PlistValue::Data(Vec::new()))
                } else {
                    let text = self.parse_text_until("data")?;
                    let decoded = decode_base64(&text)?;
                    Ok(PlistValue::Data(decoded))
                }
            }
            "array" => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(PlistError::NestingDepthExceeded {
                        max: MAX_NESTING_DEPTH,
                    });
                }
                if self_closing {
                    return Ok(PlistValue::Array(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    self.skip_ws_and_comments()?;
                    if self.rest().starts_with("</") {
                        self.expect_close_tag("array")?;
                        break;
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
                Ok(PlistValue::Array(items))
            }
            "dict" => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(PlistError::NestingDepthExceeded {
                        max: MAX_NESTING_DEPTH,
                    });
                }
                if self_closing {
                    return Ok(PlistValue::Dictionary(BTreeMap::new()));
                }
                let mut map = BTreeMap::new();
                loop {
                    self.skip_ws_and_comments()?;
                    if self.rest().starts_with("</") {
                        self.expect_close_tag("dict")?;
                        break;
                    }
                    let (key_tag, key_self_closing) = self.read_start_tag()?;
                    if key_tag != "key" {
                        return Err(PlistError::InvalidXml(format!(
                            "expected <key> inside <dict>, found <{key_tag}>"
                        )));
                    }
                    let key = if key_self_closing {
                        String::new()
                    } else {
                        self.parse_text_until("key")?
                    };
                    self.skip_ws_and_comments()?;
                    if self.rest().starts_with("</") {
                        return Err(PlistError::InvalidXml(
                            "missing value after <key> in <dict>".to_string(),
                        ));
                    }
                    let value = self.parse_value(depth + 1)?;
                    map.insert(key, value);
                }
                if map.len() == 1 {
                    if let Some(PlistValue::Integer(raw_uid)) = map.get("CF$UID") {
                        if let Ok(uid) = u64::try_from(*raw_uid) {
                            return Ok(PlistValue::Uid(uid));
                        }
                    }
                }
                Ok(PlistValue::Dictionary(map))
            }
            other => Err(PlistError::InvalidXml(format!(
                "unsupported plist element <{other}>"
            ))),
        }
    }

    fn parse_text_until(&mut self, close_tag: &str) -> Result<String, PlistError> {
        let mut out = String::new();
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return Err(PlistError::UnexpectedEof);
            }
            let next_special = rest.as_bytes().iter().position(|&b| b == b'<' || b == b'&');
            let Some(offset) = next_special else {
                return Err(PlistError::UnexpectedEof);
            };
            if offset > 0 {
                out.push_str(&rest[..offset]);
                self.pos += offset;
            }

            let cur = self.rest();
            if cur.starts_with('&') {
                let entity = self.parse_entity()?;
                out.push(entity);
            } else if let Some(after) = cur.strip_prefix("<![CDATA[") {
                let end = after.find("]]>").ok_or_else(|| {
                    PlistError::InvalidXml("unterminated CDATA section".to_string())
                })?;
                out.push_str(&after[..end]);
                self.pos += 9 + end + 3;
            } else if cur.starts_with("<!--") {
                self.skip_comment()?;
            } else if cur.starts_with("</") {
                self.expect_close_tag(close_tag)?;
                return Ok(out);
            } else {
                return Err(PlistError::InvalidXml(format!(
                    "unexpected '<' inside <{close_tag}>"
                )));
            }
        }
    }

    fn parse_entity(&mut self) -> Result<char, PlistError> {
        assert!(self.rest().starts_with('&'));
        let after = &self.rest()[1..];
        let search_len = after.len().min(16);
        let Some(semi) = after.as_bytes()[..search_len]
            .iter()
            .position(|&b| b == b';')
        else {
            return Err(PlistError::InvalidXmlEntity("unterminated".to_string()));
        };
        let name = &after[..semi];
        self.pos += 1 + semi + 1;

        match name {
            "lt" => Ok('<'),
            "gt" => Ok('>'),
            "amp" => Ok('&'),
            "quot" => Ok('"'),
            "apos" => Ok('\''),
            _ if name.starts_with("#x") => {
                let hex = &name[2..];
                if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(PlistError::InvalidXmlEntity(name.to_string()));
                }
                let code = u32::from_str_radix(hex, 16)
                    .map_err(|_| PlistError::InvalidXmlEntity(name.to_string()))?;
                if code == 0 {
                    return Err(PlistError::InvalidXmlEntity(name.to_string()));
                }
                char::from_u32(code).ok_or_else(|| PlistError::InvalidXmlEntity(name.to_string()))
            }
            _ if name.starts_with('#') => {
                let dec = &name[1..];
                if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(PlistError::InvalidXmlEntity(name.to_string()));
                }
                let code = dec
                    .parse::<u32>()
                    .map_err(|_| PlistError::InvalidXmlEntity(name.to_string()))?;
                if code == 0 {
                    return Err(PlistError::InvalidXmlEntity(name.to_string()));
                }
                char::from_u32(code).ok_or_else(|| PlistError::InvalidXmlEntity(name.to_string()))
            }
            _ => Err(PlistError::InvalidXmlEntity(name.to_string())),
        }
    }
}

fn parse_xml_integer(raw: &str) -> Result<i128, PlistError> {
    if raw.is_empty() {
        return Err(PlistError::InvalidNumber("empty integer".to_string()));
    }
    let (neg, digits) = if let Some(rest) = raw.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix('+') {
        (false, rest)
    } else {
        (false, raw)
    };
    let parsed = if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PlistError::InvalidNumber(raw.to_string()));
        }
        let mag = u128::from_str_radix(hex, 16)
            .map_err(|_| PlistError::InvalidNumber(raw.to_string()))?;
        signed_from_u128(neg, mag, raw)?
    } else {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PlistError::InvalidNumber(raw.to_string()));
        }
        let mag = digits
            .parse::<u128>()
            .map_err(|_| PlistError::InvalidNumber(raw.to_string()))?;
        signed_from_u128(neg, mag, raw)?
    };
    if parsed < i128::from(i64::MIN) || parsed > i128::from(u64::MAX) {
        return Err(PlistError::InvalidNumber(raw.to_string()));
    }
    Ok(parsed)
}

fn signed_from_u128(neg: bool, mag: u128, raw: &str) -> Result<i128, PlistError> {
    if neg {
        let max_neg = (i64::MIN as i128).unsigned_abs();
        if mag > max_neg {
            return Err(PlistError::InvalidNumber(raw.to_string()));
        }
        if mag == max_neg {
            Ok(i128::from(i64::MIN))
        } else {
            Ok(-(mag as i128))
        }
    } else {
        i128::try_from(mag).map_err(|_| PlistError::InvalidNumber(raw.to_string()))
    }
}

fn parse_xml_real(raw: &str) -> Result<f64, PlistError> {
    if raw.is_empty() {
        return Err(PlistError::InvalidNumber("empty real".to_string()));
    }
    if raw.eq_ignore_ascii_case("nan")
        || raw.eq_ignore_ascii_case("+nan")
        || raw.eq_ignore_ascii_case("-nan")
    {
        return Ok(f64::NAN);
    }
    if raw.eq_ignore_ascii_case("inf")
        || raw.eq_ignore_ascii_case("+inf")
        || raw.eq_ignore_ascii_case("infinity")
        || raw.eq_ignore_ascii_case("+infinity")
    {
        return Ok(f64::INFINITY);
    }
    if raw.eq_ignore_ascii_case("-inf") || raw.eq_ignore_ascii_case("-infinity") {
        return Ok(f64::NEG_INFINITY);
    }
    raw.parse::<f64>()
        .map_err(|_| PlistError::InvalidNumber(raw.to_string()))
}

fn decode_base64_char(byte: u8) -> Result<u8, PlistError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(PlistError::InvalidBase64),
    }
}

fn decode_base64(raw: &str) -> Result<Vec<u8>, PlistError> {
    let mut out = Vec::with_capacity(((raw.len() / 4) * 3).min(MAX_PREALLOC_CAPACITY));
    let mut group = [0u8; 4];
    let mut group_len = 0usize;
    let mut finished = false;

    for &byte in raw.as_bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if finished {
            return Err(PlistError::InvalidBase64);
        }
        group[group_len] = byte;
        group_len += 1;
        if group_len < 4 {
            continue;
        }
        group_len = 0;

        if group[0] == b'=' || group[1] == b'=' {
            return Err(PlistError::InvalidBase64);
        }
        let a = decode_base64_char(group[0])?;
        let b = decode_base64_char(group[1])?;

        if group[2] == b'=' {
            if group[3] != b'=' || (b & 0x0F) != 0 {
                return Err(PlistError::InvalidBase64);
            }
            out.push((a << 2) | (b >> 4));
            finished = true;
        } else if group[3] == b'=' {
            let c = decode_base64_char(group[2])?;
            if (c & 0x03) != 0 {
                return Err(PlistError::InvalidBase64);
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            finished = true;
        } else {
            let c = decode_base64_char(group[2])?;
            let d = decode_base64_char(group[3])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }

    if group_len != 0 {
        return Err(PlistError::InvalidBase64);
    }

    Ok(out)
}
