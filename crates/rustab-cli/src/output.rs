use crate::CliError;
use serde::Serialize;
use std::io::{self, BufWriter, Write};

pub(crate) const OUTPUT_BUF_CAPACITY: usize = 64 * 1024;

const TSV_ROW_STACK_BUF_CAPACITY: usize = 1024;
const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_CTRL_THRESHOLD: u64 = 0x2020_2020_2020_2020;
const SWAR_DEL: u64 = 0x7F7F_7F7F_7F7F_7F7F;

#[inline]
const fn has_zero_byte(word: u64) -> u64 {
    word.wrapping_sub(SWAR_LO) & !word & SWAR_HI
}

#[inline]
fn find_tsv_control_byte(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let lt_space = word.wrapping_sub(SWAR_CTRL_THRESHOLD) & !word & SWAR_HI;
        let is_del = has_zero_byte(word ^ SWAR_DEL);
        let hits = lt_space | is_del;
        if hits != 0 {
            return Some(offset + ((hits.trailing_zeros() as usize) >> 3));
        }
        offset += 8;
    }
    for (idx, &byte) in chunks.remainder().iter().enumerate() {
        if byte <= 0x1F || byte == 0x7F {
            return Some(offset + idx);
        }
    }
    None
}

struct StackBufWriter<'a, W: Write + ?Sized> {
    inner: &'a mut W,
    buf: [u8; TSV_ROW_STACK_BUF_CAPACITY],
    filled: usize,
}

impl<'a, W: Write + ?Sized> StackBufWriter<'a, W> {
    fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            buf: [0u8; TSV_ROW_STACK_BUF_CAPACITY],
            filled: 0,
        }
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        if self.filled > 0 {
            let filled = self.filled;
            self.filled = 0;
            self.inner.write_all(&self.buf[..filled])?;
        }
        Ok(())
    }
}

impl<W: Write + ?Sized> Write for StackBufWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.buf.len() - self.filled {
            self.flush_buf()?;
            if data.len() >= self.buf.len() {
                return self.inner.write(data);
            }
        }
        let end = self.filled + data.len();
        self.buf[self.filled..end].copy_from_slice(data);
        self.filled = end;
        Ok(data.len())
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() > self.buf.len() - self.filled {
            self.flush_buf()?;
            if data.len() >= self.buf.len() {
                return self.inner.write_all(data);
            }
        }
        let end = self.filled + data.len();
        self.buf[self.filled..end].copy_from_slice(data);
        self.filled = end;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()?;
        self.inner.flush()
    }
}

pub fn write_tsv_row<W, I>(writer: &mut W, fields: I) -> io::Result<()>
where
    W: Write + ?Sized,
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let mut buffered = StackBufWriter::new(writer);
    write_tsv_row_unbuffered(&mut buffered, fields)?;
    buffered.flush_buf()
}

pub(crate) fn write_tsv_row_unbuffered<W, I>(writer: &mut W, fields: I) -> io::Result<()>
where
    W: Write + ?Sized,
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let mut first = true;
    for field in fields {
        if first {
            first = false;
        } else {
            writer.write_all(b"\t")?;
        }

        write_tsv_field(writer, field.as_ref())?;
    }

    writer.write_all(b"\n")
}

pub(crate) fn write_tsv_field<W: Write + ?Sized>(writer: &mut W, value: &str) -> io::Result<()> {
    let mut rest = value.as_bytes();

    while let Some(idx) = find_tsv_control_byte(rest) {
        if idx > 0 {
            writer.write_all(&rest[..idx])?;
        }
        if matches!(rest[idx], b'\r' | b'\n' | b'\t') {
            writer.write_all(b" ")?;
        }
        rest = &rest[idx + 1..];
    }

    if !rest.is_empty() {
        writer.write_all(rest)?;
    }

    Ok(())
}

pub fn write_json<W: Write + ?Sized, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), CliError> {
    let mut buffered = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, writer);
    serde_json::to_writer_pretty(&mut buffered, value)
        .map_err(|error| CliError::InvalidInput(format!("failed to render JSON: {error}")))?;
    buffered.write_all(b"\n")?;
    buffered.flush()?;
    Ok(())
}
