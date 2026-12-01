use crate::ProtocolError;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::Serialize;
use std::io::{self, BufRead, Read, Write};

pub const FRAME_HEADER_LEN: usize = 4;
pub const MAX_EXTENSION_WRITE_LEN: usize = 1024 * 1024;
pub const MAX_IPC_MESSAGE_LEN: usize = 64 * 1024 * 1024;

const MAX_JSON_DEPTH: usize = 128;
const SYNC_READ_CHUNK_LEN: usize = 8192;
const INITIAL_ENCODE_PAYLOAD_CAPACITY: usize = 256;
const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_QUOTE: u64 = 0x2222_2222_2222_2222;
const SWAR_BACKSLASH: u64 = 0x5C5C_5C5C_5C5C_5C5C;

#[inline]
const fn has_zero_byte(word: u64) -> u64 {
    word.wrapping_sub(SWAR_LO) & !word & SWAR_HI
}

#[inline]
fn find_quote_or_backslash(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let hits = has_zero_byte(word ^ SWAR_QUOTE) | has_zero_byte(word ^ SWAR_BACKSLASH);
        if hits != 0 {
            return Some(offset + ((hits.trailing_zeros() as usize) >> 3));
        }
        offset += 8;
    }
    for (idx, &byte) in chunks.remainder().iter().enumerate() {
        if byte == b'"' || byte == b'\\' {
            return Some(offset + idx);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FramingMode {
    Strict,
    OrionLenient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopLevelKind {
    Pending,
    Container,
    String,
    Primitive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanStatus {
    Incomplete,
    Complete,
    Invalid,
}

#[derive(Debug, Clone)]
struct JsonBoundaryScanner {
    kind: TopLevelKind,
    stack_bits: u128,
    depth: u8,
    in_string: bool,
    escaped: bool,
    status: ScanStatus,
}

impl JsonBoundaryScanner {
    const fn new() -> Self {
        Self {
            kind: TopLevelKind::Pending,
            stack_bits: 0,
            depth: 0,
            in_string: false,
            escaped: false,
            status: ScanStatus::Incomplete,
        }
    }

    fn scan_full(&mut self, bytes: &[u8]) -> ScanStatus {
        let (_, status) = self.scan_slice(bytes, false);
        status
    }

    fn scan_until_complete(&mut self, bytes: &[u8]) -> (usize, ScanStatus) {
        assert!(!bytes.is_empty());
        self.scan_slice(bytes, true)
    }

    fn scan_slice(&mut self, bytes: &[u8], stop_on_complete: bool) -> (usize, ScanStatus) {
        let mut i = 0;

        while i < bytes.len() {
            match self.status {
                ScanStatus::Invalid => return (i, ScanStatus::Invalid),
                ScanStatus::Complete => {
                    if stop_on_complete {
                        return (i, ScanStatus::Complete);
                    }
                    if bytes[i..].iter().all(u8::is_ascii_whitespace) {
                        return (bytes.len(), ScanStatus::Complete);
                    }
                    self.status = ScanStatus::Invalid;
                    return (bytes.len(), ScanStatus::Invalid);
                }
                ScanStatus::Incomplete => {}
            }

            match self.kind {
                TopLevelKind::Pending => {
                    let Some(rel) = bytes[i..].iter().position(|b| !b.is_ascii_whitespace()) else {
                        return (bytes.len(), ScanStatus::Incomplete);
                    };
                    i += rel;
                    let byte = bytes[i];
                    i += 1;
                    match byte {
                        b'{' => {
                            self.kind = TopLevelKind::Container;
                            self.stack_bits = 1u128;
                            self.depth = 1;
                        }
                        b'[' => {
                            self.kind = TopLevelKind::Container;
                            self.stack_bits = 0u128;
                            self.depth = 1;
                        }
                        b'"' => {
                            self.kind = TopLevelKind::String;
                            self.in_string = true;
                        }
                        _ => {
                            self.kind = TopLevelKind::Primitive;
                        }
                    }
                }
                TopLevelKind::Primitive => {
                    return (bytes.len(), ScanStatus::Incomplete);
                }
                TopLevelKind::String => {
                    assert!(self.in_string);
                    let mut escaped = self.escaped;
                    while i < bytes.len() {
                        if escaped {
                            escaped = false;
                            i += 1;
                            continue;
                        }
                        let Some(rel) = find_quote_or_backslash(&bytes[i..]) else {
                            self.escaped = false;
                            return (bytes.len(), ScanStatus::Incomplete);
                        };
                        i += rel;
                        let byte = bytes[i];
                        i += 1;
                        if byte == b'\\' {
                            escaped = true;
                        } else {
                            assert_eq!(byte, b'"');
                            self.escaped = false;
                            self.in_string = false;
                            self.status = ScanStatus::Complete;
                            if stop_on_complete {
                                return (i, ScanStatus::Complete);
                            }
                            break;
                        }
                    }
                    self.escaped = escaped;
                }
                TopLevelKind::Container => {
                    let mut in_string = self.in_string;
                    let mut escaped = self.escaped;
                    let mut stack_bits = self.stack_bits;
                    let mut depth = self.depth;

                    while i < bytes.len() {
                        if in_string {
                            if escaped {
                                escaped = false;
                                i += 1;
                                continue;
                            }
                            let Some(rel) = find_quote_or_backslash(&bytes[i..]) else {
                                i = bytes.len();
                                break;
                            };
                            i += rel;
                            let byte = bytes[i];
                            i += 1;
                            if byte == b'\\' {
                                escaped = true;
                            } else {
                                assert_eq!(byte, b'"');
                                in_string = false;
                            }
                        } else {
                            let byte = bytes[i];
                            i += 1;
                            match byte {
                                b'"' => in_string = true,
                                b'{' => {
                                    if usize::from(depth) >= MAX_JSON_DEPTH {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    stack_bits |= 1u128 << depth;
                                    depth += 1;
                                }
                                b'[' => {
                                    if usize::from(depth) >= MAX_JSON_DEPTH {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    stack_bits &= !(1u128 << depth);
                                    depth += 1;
                                }
                                b'}' => {
                                    if depth == 0 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    depth -= 1;
                                    if ((stack_bits >> depth) & 1) != 1 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    if depth == 0 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Complete;
                                        if stop_on_complete {
                                            return (i, ScanStatus::Complete);
                                        }
                                        break;
                                    }
                                }
                                b']' => {
                                    if depth == 0 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    depth -= 1;
                                    if ((stack_bits >> depth) & 1) != 0 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Invalid;
                                        return (i, ScanStatus::Invalid);
                                    }
                                    if depth == 0 {
                                        self.in_string = in_string;
                                        self.escaped = escaped;
                                        self.stack_bits = stack_bits;
                                        self.depth = depth;
                                        self.status = ScanStatus::Complete;
                                        if stop_on_complete {
                                            return (i, ScanStatus::Complete);
                                        }
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    self.in_string = in_string;
                    self.escaped = escaped;
                    self.stack_bits = stack_bits;
                    self.depth = depth;
                }
            }
        }

        (i, self.status)
    }
}

enum OrionDecision {
    Complete,
    Recover {
        max_recovery_len: usize,
        scanner: JsonBoundaryScanner,
    },
}

fn inspect_orion_payload(
    slice: &[u8],
    declared_len: usize,
    max_len: usize,
) -> Result<OrionDecision, ProtocolError> {
    let mut scanner = JsonBoundaryScanner::new();
    let status = scanner.scan_full(slice);

    match (scanner.kind, status) {
        (_, ScanStatus::Invalid) => Err(ProtocolError::InvalidJson(
            "malformed JSON frame".to_string(),
        )),
        (_, ScanStatus::Complete) | (TopLevelKind::Primitive, _) | (TopLevelKind::Pending, _) => {
            serde_json::from_slice::<IgnoredAny>(slice)
                .map_err(|error| ProtocolError::InvalidJson(error.to_string()))?;
            Ok(OrionDecision::Complete)
        }
        (TopLevelKind::Container | TopLevelKind::String, ScanStatus::Incomplete) => {
            let max_recovery_len = declared_len.saturating_mul(4).min(max_len);
            if slice.len() >= max_recovery_len {
                return Err(ProtocolError::FrameRecoveryLimitExceeded {
                    declared_len,
                    limit: max_recovery_len,
                });
            }
            Ok(OrionDecision::Recover {
                max_recovery_len,
                scanner,
            })
        }
    }
}

#[derive(Debug, Clone)]
enum DecodeState {
    ReadingHeader {
        buf: [u8; FRAME_HEADER_LEN],
        filled: usize,
    },
    ReadingPayload {
        declared_len: usize,
        payload: Vec<u8>,
    },
    RecoveringJson {
        declared_len: usize,
        max_recovery_len: usize,
        payload: Vec<u8>,
        scanner: JsonBoundaryScanner,
    },
    Failed,
}

impl DecodeState {
    const fn reading_header() -> Self {
        Self::ReadingHeader {
            buf: [0u8; FRAME_HEADER_LEN],
            filled: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FrameDecoder {
    mode: FramingMode,
    max_len: usize,
    state: DecodeState,
}

impl FrameDecoder {
    pub fn new(mode: FramingMode, max_len: usize) -> Self {
        assert!(max_len > 0, "frame decoder max_len must be positive");
        assert!(
            max_len <= MAX_IPC_MESSAGE_LEN,
            "frame decoder max_len exceeds protocol ceiling"
        );
        Self {
            mode,
            max_len,
            state: DecodeState::reading_header(),
        }
    }

    pub const fn mode(&self) -> FramingMode {
        self.mode
    }

    pub const fn max_len(&self) -> usize {
        self.max_len
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.state, DecodeState::ReadingHeader { filled: 0, .. })
    }

    pub fn buffered_bytes(&self) -> usize {
        match &self.state {
            DecodeState::ReadingHeader { filled, .. } => *filled,
            DecodeState::ReadingPayload { payload, .. }
            | DecodeState::RecoveringJson { payload, .. } => FRAME_HEADER_LEN + payload.len(),
            DecodeState::Failed => 0,
        }
    }

    pub fn next_read_hint(&self) -> usize {
        match &self.state {
            DecodeState::ReadingHeader { filled, .. } => FRAME_HEADER_LEN - *filled,
            DecodeState::ReadingPayload {
                declared_len,
                payload,
            } => (*declared_len - payload.len()).min(SYNC_READ_CHUNK_LEN),
            DecodeState::RecoveringJson { .. } => 1,
            DecodeState::Failed => 0,
        }
    }

    pub fn push_one(&mut self, input: &[u8]) -> Result<(usize, Option<Vec<u8>>), ProtocolError> {
        if matches!(self.state, DecodeState::Failed) {
            return Err(ProtocolError::StreamCorrupted);
        }

        let mut consumed = 0;

        while consumed < input.len() {
            match &mut self.state {
                DecodeState::Failed => return Err(ProtocolError::StreamCorrupted),
                DecodeState::ReadingHeader { buf, filled } => {
                    let header = if *filled == 0 && input.len() - consumed >= FRAME_HEADER_LEN {
                        let header = [
                            input[consumed],
                            input[consumed + 1],
                            input[consumed + 2],
                            input[consumed + 3],
                        ];
                        consumed += FRAME_HEADER_LEN;
                        header
                    } else {
                        let need = FRAME_HEADER_LEN - *filled;
                        let take = need.min(input.len() - consumed);
                        buf[*filled..*filled + take]
                            .copy_from_slice(&input[consumed..consumed + take]);
                        *filled += take;
                        consumed += take;
                        if *filled < FRAME_HEADER_LEN {
                            break;
                        }
                        *buf
                    };

                    let declared_len = u32::from_le_bytes(header) as usize;
                    if declared_len == 0 {
                        self.state = DecodeState::Failed;
                        return Err(ProtocolError::EmptyMessage);
                    }
                    if declared_len > self.max_len {
                        self.state = DecodeState::Failed;
                        return Err(ProtocolError::MessageTooLarge {
                            len: declared_len,
                            max: self.max_len,
                        });
                    }

                    let available = input.len() - consumed;
                    if available >= declared_len {
                        let slice = &input[consumed..consumed + declared_len];
                        consumed += declared_len;
                        match self.mode {
                            FramingMode::Strict => {
                                *filled = 0;
                                return Ok((consumed, Some(slice.to_vec())));
                            }
                            FramingMode::OrionLenient => {
                                match inspect_orion_payload(slice, declared_len, self.max_len) {
                                    Ok(OrionDecision::Complete) => {
                                        *filled = 0;
                                        return Ok((consumed, Some(slice.to_vec())));
                                    }
                                    Ok(OrionDecision::Recover {
                                        max_recovery_len,
                                        scanner,
                                    }) => {
                                        let extra = (input.len() - consumed)
                                            .min(max_recovery_len - declared_len);
                                        let mut payload = Vec::with_capacity(declared_len + extra);
                                        payload.extend_from_slice(slice);
                                        self.state = DecodeState::RecoveringJson {
                                            declared_len,
                                            max_recovery_len,
                                            payload,
                                            scanner,
                                        };
                                    }
                                    Err(error) => {
                                        self.state = DecodeState::Failed;
                                        return Err(error);
                                    }
                                }
                            }
                        }
                    } else {
                        self.state = DecodeState::ReadingPayload {
                            declared_len,
                            payload: Vec::with_capacity(available),
                        };
                    }
                }
                DecodeState::ReadingPayload {
                    declared_len,
                    payload,
                } => {
                    let declared_len = *declared_len;
                    assert!(payload.len() < declared_len);
                    let need = declared_len - payload.len();
                    let take = need.min(input.len() - consumed);
                    payload.extend_from_slice(&input[consumed..consumed + take]);
                    consumed += take;

                    if payload.len() < declared_len {
                        break;
                    }

                    let payload = std::mem::take(payload);
                    match self.mode {
                        FramingMode::Strict => {
                            self.state = DecodeState::reading_header();
                            return Ok((consumed, Some(payload)));
                        }
                        FramingMode::OrionLenient => {
                            match inspect_orion_payload(&payload, declared_len, self.max_len) {
                                Ok(OrionDecision::Complete) => {
                                    self.state = DecodeState::reading_header();
                                    return Ok((consumed, Some(payload)));
                                }
                                Ok(OrionDecision::Recover {
                                    max_recovery_len,
                                    scanner,
                                }) => {
                                    self.state = DecodeState::RecoveringJson {
                                        declared_len,
                                        max_recovery_len,
                                        payload,
                                        scanner,
                                    };
                                }
                                Err(error) => {
                                    self.state = DecodeState::Failed;
                                    return Err(error);
                                }
                            }
                        }
                    }
                }
                DecodeState::RecoveringJson {
                    declared_len,
                    max_recovery_len,
                    payload,
                    scanner,
                } => {
                    let remaining_budget = *max_recovery_len - payload.len();
                    assert!(remaining_budget > 0);
                    let available = &input[consumed..];
                    let limit = available.len().min(remaining_budget);
                    let slice = &available[..limit];
                    let (scanned, status) = scanner.scan_until_complete(slice);
                    assert!(scanned > 0 && scanned <= slice.len());
                    payload.extend_from_slice(&slice[..scanned]);
                    consumed += scanned;

                    match status {
                        ScanStatus::Invalid => {
                            self.state = DecodeState::Failed;
                            return Err(ProtocolError::InvalidJson(
                                "malformed JSON during recovery".to_string(),
                            ));
                        }
                        ScanStatus::Complete => {
                            let payload = std::mem::take(payload);
                            if let Err(error) = serde_json::from_slice::<IgnoredAny>(&payload) {
                                self.state = DecodeState::Failed;
                                return Err(ProtocolError::InvalidJson(error.to_string()));
                            }
                            self.state = DecodeState::reading_header();
                            return Ok((consumed, Some(payload)));
                        }
                        ScanStatus::Incomplete => {
                            assert_eq!(scanned, slice.len());
                            if payload.len() >= *max_recovery_len {
                                let declared = *declared_len;
                                let limit = *max_recovery_len;
                                self.state = DecodeState::Failed;
                                return Err(ProtocolError::FrameRecoveryLimitExceeded {
                                    declared_len: declared,
                                    limit,
                                });
                            }
                        }
                    }
                }
            }
        }

        Ok((consumed, None))
    }

    pub fn push(&mut self, mut input: &[u8]) -> Result<Vec<Vec<u8>>, ProtocolError> {
        if matches!(self.state, DecodeState::Failed) {
            return Err(ProtocolError::StreamCorrupted);
        }

        let mut frames = Vec::new();
        while !input.is_empty() {
            let (consumed, frame) = self.push_one(input)?;
            assert!(
                consumed > 0,
                "frame decoder must make progress on non-empty input"
            );
            input = &input[consumed..];
            if let Some(frame) = frame {
                frames.push(frame);
            }
        }
        Ok(frames)
    }
}

pub fn encode_frame(payload: &[u8], max_len: usize) -> Result<Vec<u8>, ProtocolError> {
    assert!(max_len > 0, "frame max_len must be positive");
    assert!(
        max_len <= MAX_IPC_MESSAGE_LEN,
        "frame max_len exceeds protocol ceiling"
    );

    if payload.is_empty() {
        return Err(ProtocolError::EmptyMessage);
    }
    if payload.len() > max_len {
        return Err(ProtocolError::MessageTooLarge {
            len: payload.len(),
            max: max_len,
        });
    }

    let len = u32::try_from(payload.len()).expect("payload length is capped below u32::MAX");
    let mut framed = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    framed.extend_from_slice(&len.to_le_bytes());
    framed.extend_from_slice(payload);
    Ok(framed)
}

pub fn encode_json<T: Serialize>(value: &T, max_len: usize) -> Result<Vec<u8>, ProtocolError> {
    assert!(max_len > 0, "frame max_len must be positive");
    assert!(
        max_len <= MAX_IPC_MESSAGE_LEN,
        "frame max_len exceeds protocol ceiling"
    );

    let initial_payload_cap = max_len.min(INITIAL_ENCODE_PAYLOAD_CAPACITY);
    let mut framed = Vec::with_capacity(FRAME_HEADER_LEN + initial_payload_cap);
    framed.extend_from_slice(&[0u8; FRAME_HEADER_LEN]);
    serde_json::to_writer(&mut framed, value)?;
    let payload_len = framed.len() - FRAME_HEADER_LEN;
    if payload_len == 0 {
        return Err(ProtocolError::EmptyMessage);
    }
    if payload_len > max_len {
        return Err(ProtocolError::MessageTooLarge {
            len: payload_len,
            max: max_len,
        });
    }

    let len = u32::try_from(payload_len).expect("payload length is capped below u32::MAX");
    framed[..FRAME_HEADER_LEN].copy_from_slice(&len.to_le_bytes());
    Ok(framed)
}

pub fn decode_json<T: DeserializeOwned>(frame: &[u8]) -> Result<T, ProtocolError> {
    Ok(serde_json::from_slice(frame)?)
}

pub fn read_frame<R: Read>(
    reader: &mut R,
    mode: FramingMode,
    max_len: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let mut decoder = FrameDecoder::new(mode, max_len);
    let mut buf = [0u8; SYNC_READ_CHUNK_LEN];
    loop {
        let hint = decoder.next_read_hint();
        assert!(hint > 0 && hint <= buf.len());
        let read_len = loop {
            match reader.read(&mut buf[..hint]) {
                Ok(n) => break n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(ProtocolError::Io(err)),
            }
        };
        if read_len == 0 {
            return Err(ProtocolError::UnexpectedEof);
        }
        let (consumed, frame) = decoder.push_one(&buf[..read_len])?;
        assert_eq!(consumed, read_len);
        if let Some(frame) = frame {
            return Ok(frame);
        }
    }
}

pub fn read_frame_buffered<R: BufRead>(
    reader: &mut R,
    mode: FramingMode,
    max_len: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let mut decoder = FrameDecoder::new(mode, max_len);
    loop {
        let available = loop {
            match reader.fill_buf() {
                Ok(buf) => break buf,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(ProtocolError::Io(err)),
            }
        };
        if available.is_empty() {
            return Err(ProtocolError::UnexpectedEof);
        }
        let (consumed, frame) = decoder.push_one(available)?;
        assert!(consumed > 0 && consumed <= available.len());
        reader.consume(consumed);
        if let Some(frame) = frame {
            return Ok(frame);
        }
    }
}

pub fn read_json_frame<R: Read, T: DeserializeOwned>(
    reader: &mut R,
    mode: FramingMode,
    max_len: usize,
) -> Result<T, ProtocolError> {
    let frame = read_frame(reader, mode, max_len)?;
    decode_json(&frame)
}

pub fn write_frame<W: Write>(
    writer: &mut W,
    payload: &[u8],
    max_len: usize,
) -> Result<(), ProtocolError> {
    let framed = encode_frame(payload, max_len)?;
    writer.write_all(&framed)?;
    writer.flush()?;
    Ok(())
}

pub fn write_json_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    max_len: usize,
) -> Result<(), ProtocolError> {
    let framed = encode_json(value, max_len)?;
    writer.write_all(&framed)?;
    writer.flush()?;
    Ok(())
}
