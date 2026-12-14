use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::cleaner::{CleanStats, ScanInfo};
use crate::config::MetadataScope;

/// C2PA JUMBF UUID box identifier (`d8fec3d6-1b0e-483c-9297-5828877ec481`).
pub const C2PA_UUID: [u8; 16] = [
    0xd8, 0xfe, 0xc3, 0xd6, 0x1b, 0x0e, 0x48, 0x3c, 0x92, 0x97, 0x58, 0x28, 0x87, 0x7e, 0xc4, 0x81,
];

/// Adobe XMP UUID box identifier (`be7acfcb-97a9-42e8-9c71-999491e3afac`).
pub const XMP_UUID: [u8; 16] = [
    0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
];

const COPY_BUF_SIZE: usize = 1024 * 1024;
const MAX_MOOV_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
struct BoxHeader {
    offset: u64,
    box_size: u64,
    header_size: u64,
    box_type: [u8; 4],
    uuid: Option<[u8; 16]>,
}

impl BoxHeader {
    fn is_c2pa(&self) -> bool {
        self.box_type == *b"uuid" && self.uuid == Some(C2PA_UUID)
    }

    fn is_xmp_uuid(&self) -> bool {
        self.box_type == *b"uuid" && self.uuid == Some(XMP_UUID)
    }

    fn is_other_metadata(&self) -> bool {
        self.is_xmp_uuid() || self.box_type == *b"udta" || self.box_type == *b"meta"
    }

    fn should_strip(&self, scope: MetadataScope) -> bool {
        self.is_c2pa() || (scope == MetadataScope::C2paAndMetadata && self.is_other_metadata())
    }
}

fn read_top_boxes(file: &mut File, file_len: u64) -> Result<Vec<BoxHeader>, String> {
    let mut boxes = Vec::new();
    let mut pos = 0u64;
    while pos < file_len {
        if file_len - pos < 8 {
            return Err(format!(
                "Truncated MP4 box header at offset {pos} (remaining {} bytes)",
                file_len - pos
            ));
        }
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("Seek failed: {e}"))?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr)
            .map_err(|e| format!("Read box header failed: {e}"))?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let (box_size, header_size) = if size32 == 1 {
            if file_len - pos < 16 {
                return Err(format!("Truncated 64-bit box header at offset {pos}"));
            }
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext)
                .map_err(|e| format!("Read 64-bit size failed: {e}"))?;
            (u64::from_be_bytes(ext), 16u64)
        } else if size32 == 0 {
            (file_len - pos, 8u64)
        } else {
            (size32 as u64, 8u64)
        };

        if box_size < header_size {
            return Err(format!(
                "Invalid MP4 box size {box_size} at offset {pos} (smaller than header {header_size})"
            ));
        }
        let end = pos
            .checked_add(box_size)
            .ok_or_else(|| format!("MP4 box size overflow at offset {pos}"))?;
        if end > file_len {
            return Err(format!(
                "MP4 box extends past EOF at offset {pos} (end {end} > {file_len})"
            ));
        }

        let uuid = if box_type == *b"uuid" && box_size >= header_size + 16 {
            let mut u = [0u8; 16];
            file.read_exact(&mut u)
                .map_err(|e| format!("Read UUID failed: {e}"))?;
            Some(u)
        } else {
            None
        };

        boxes.push(BoxHeader {
            offset: pos,
            box_size,
            header_size,
            box_type,
            uuid,
        });
        pos = end;
    }

    if boxes.is_empty() {
        return Err("Empty or invalid MP4/MOV file".to_string());
    }
    Ok(boxes)
}

fn parse_buf_box(buf: &[u8], offset: usize, end: usize) -> Result<BoxHeader, String> {
    if end - offset < 8 {
        return Err(format!("Truncated nested box header at {offset}"));
    }
    let size32 = u32::from_be_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]]);
    let box_type = [buf[offset + 4], buf[offset + 5], buf[offset + 6], buf[offset + 7]];

    let (box_size, header_size) = if size32 == 1 {
        if end - offset < 16 {
            return Err(format!("Truncated nested 64-bit box header at {offset}"));
        }
        let sz = u64::from_be_bytes([
            buf[offset + 8],
            buf[offset + 9],
            buf[offset + 10],
            buf[offset + 11],
            buf[offset + 12],
            buf[offset + 13],
            buf[offset + 14],
            buf[offset + 15],
        ]);
        (sz, 16u64)
    } else if size32 == 0 {
        ((end - offset) as u64, 8u64)
    } else {
        (size32 as u64, 8u64)
    };

    if box_size < header_size {
        return Err(format!("Invalid nested box size {box_size} at {offset}"));
    }
    let box_end = offset
        .checked_add(box_size as usize)
        .ok_or_else(|| "Nested box size overflow".to_string())?;
    if box_end > end {
        return Err(format!("Nested box extends past parent at {offset}"));
    }

    let uuid = if box_type == *b"uuid" && box_size >= header_size + 16 {
        let mut u = [0u8; 16];
        let u_start = offset + header_size as usize;
        u.copy_from_slice(&buf[u_start..u_start + 16]);
        Some(u)
    } else {
        None
    };

    Ok(BoxHeader {
        offset: offset as u64,
        box_size,
        header_size,
        box_type,
        uuid,
    })
}

fn is_container_box(box_type: &[u8; 4]) -> bool {
    matches!(
        box_type,
        b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"dinf"
    )
}

fn scan_container_buf(
    buf: &[u8],
    start: usize,
    end: usize,
    scope: MetadataScope,
    info: &mut ScanInfo,
    has_mvex: &mut bool,
) -> Result<(), String> {
    let mut pos = start;
    while pos < end {
        let b = parse_buf_box(buf, pos, end)?;
        let box_end = pos + b.box_size as usize;
        if b.box_type == *b"mvex" {
            *has_mvex = true;
        }
        if b.is_c2pa() {
            info.has_c2pa = true;
            info.c2pa_bytes += b.box_size;
            info.removable_bytes += b.box_size;
        } else if b.is_other_metadata() {
            info.has_other_metadata = true;
            if scope == MetadataScope::C2paAndMetadata {
                info.removable_bytes += b.box_size;
            }
        } else if is_container_box(&b.box_type) {
            scan_container_buf(buf, pos + b.header_size as usize, box_end, scope, info, has_mvex)?;
        }
        pos = box_end;
    }
    Ok(())
}

/// Scans an MP4/MOV/M4V file for C2PA and container metadata without reading `mdat`.
pub fn scan_mp4(path: &Path, scope: MetadataScope) -> Result<ScanInfo, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat file: {e}"))?
        .len();
    let boxes = read_top_boxes(&mut file, file_len)?;

    let mut info = ScanInfo::default();
    let mut _has_mvex = false;

    for b in &boxes {
        if b.is_c2pa() {
            info.has_c2pa = true;
            info.c2pa_bytes += b.box_size;
            info.removable_bytes += b.box_size;
        } else if b.is_other_metadata() {
            info.has_other_metadata = true;
            if scope == MetadataScope::C2paAndMetadata {
                info.removable_bytes += b.box_size;
            }
        } else if b.box_type == *b"moov" {
            if b.box_size > MAX_MOOV_BYTES {
                return Err("moov box exceeds 256 MB safety limit".to_string());
            }
            let mut moov_buf = vec![0u8; b.box_size as usize];
            file.seek(SeekFrom::Start(b.offset))
                .map_err(|e| format!("Seek moov failed: {e}"))?;
            file.read_exact(&mut moov_buf)
                .map_err(|e| format!("Read moov failed: {e}"))?;
            scan_container_buf(
                &moov_buf,
                b.header_size as usize,
                moov_buf.len(),
                scope,
                &mut info,
                &mut _has_mvex,
            )?;
        }
    }

    info.needs_cleaning =
        info.has_c2pa || (scope == MetadataScope::C2paAndMetadata && info.has_other_metadata);
    Ok(info)
}

fn build_box(box_type: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total64 = 8u64 + payload.len() as u64;
    if total64 <= u32::MAX as u64 {
        let mut out = Vec::with_capacity(total64 as usize);
        out.extend_from_slice(&(total64 as u32).to_be_bytes());
        out.extend_from_slice(&box_type);
        out.extend_from_slice(payload);
        out
    } else {
        let total_large = 16u64 + payload.len() as u64;
        let mut out = Vec::with_capacity(total_large as usize);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&box_type);
        out.extend_from_slice(&total_large.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }
}

/// Strips matching child boxes inside a container (`moov`, `trak`, `mdia`, `minf`, `stbl`, `edts`, `dinf`)
/// and rebuilds container headers bottom-up.
fn strip_container_buf(
    buf: &[u8],
    start: usize,
    end: usize,
    box_type: [u8; 4],
    scope: MetadataScope,
) -> Result<Vec<u8>, String> {
    let mut payload = Vec::with_capacity(end - start);
    let mut pos = start;
    while pos < end {
        let b = parse_buf_box(buf, pos, end)?;
        let box_end = pos + b.box_size as usize;
        if b.should_strip(scope) {
            pos = box_end;
            continue;
        }
        if is_container_box(&b.box_type) {
            let rebuilt = strip_container_buf(
                buf,
                pos + b.header_size as usize,
                box_end,
                b.box_type,
                scope,
            )?;
            payload.extend_from_slice(&rebuilt);
        } else {
            payload.extend_from_slice(&buf[pos..box_end]);
        }
        pos = box_end;
    }
    Ok(build_box(box_type, &payload))
}

/// Neutralizes removable boxes inside a container in-place by overwriting them with equal-sized
/// zeroed `free` boxes, preserving exact container byte length for fragmented MP4s.
fn neutralize_container_in_place(
    buf: &mut [u8],
    start: usize,
    end: usize,
    scope: MetadataScope,
) -> Result<(), String> {
    let mut pos = start;
    while pos < end {
        let b = parse_buf_box(buf, pos, end)?;
        let box_end = pos + b.box_size as usize;
        if b.should_strip(scope) {
            write_free_box_into(&mut buf[pos..box_end], b.header_size);
        } else if is_container_box(&b.box_type) {
            neutralize_container_in_place(buf, pos + b.header_size as usize, box_end, scope)?;
        }
        pos = box_end;
    }
    Ok(())
}

fn write_free_box_into(slice: &mut [u8], header_size: u64) {
    let total = slice.len() as u64;
    slice.fill(0);
    if header_size == 16 && total >= 16 {
        slice[0..4].copy_from_slice(&1u32.to_be_bytes());
        slice[4..8].copy_from_slice(b"free");
        slice[8..16].copy_from_slice(&total.to_be_bytes());
    } else if total >= 8 {
        slice[0..4].copy_from_slice(&(total as u32).to_be_bytes());
        slice[4..8].copy_from_slice(b"free");
    }
}

fn write_free_box_stream<W: Write>(writer: &mut W, box_size: u64, header_size: u64) -> Result<(), String> {
    if header_size == 16 && box_size >= 16 {
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(&1u32.to_be_bytes());
        hdr[4..8].copy_from_slice(b"free");
        hdr[8..16].copy_from_slice(&box_size.to_be_bytes());
        writer
            .write_all(&hdr)
            .map_err(|e| format!("Write free box header failed: {e}"))?;
        write_zeros(writer, box_size - 16)
    } else {
        let mut hdr = [0u8; 8];
        hdr[0..4].copy_from_slice(&(box_size as u32).to_be_bytes());
        hdr[4..8].copy_from_slice(b"free");
        writer
            .write_all(&hdr)
            .map_err(|e| format!("Write free box header failed: {e}"))?;
        write_zeros(writer, box_size - 8)
    }
}

fn write_zeros<W: Write>(writer: &mut W, mut remaining: u64) -> Result<(), String> {
    let zeros = [0u8; 64 * 1024];
    while remaining > 0 {
        let n = (remaining as usize).min(zeros.len());
        writer
            .write_all(&zeros[..n])
            .map_err(|e| format!("Write zero padding failed: {e}"))?;
        remaining -= n as u64;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct OffsetMapping {
    old_start: u64,
    old_end: u64,
    new_start: u64,
}

fn map_chunk_offset(mappings: &[OffsetMapping], old_off: u64) -> Result<u64, String> {
    for m in mappings {
        if old_off >= m.old_start && old_off < m.old_end {
            return Ok(m.new_start + (old_off - m.old_start));
        }
    }
    Err(format!(
        "Chunk offset {old_off} points outside retained MP4 boxes"
    ))
}

fn patch_chunk_offsets(buf: &mut [u8], start: usize, end: usize, mappings: &[OffsetMapping]) -> Result<(), String> {
    let mut pos = start;
    while pos < end {
        let b = parse_buf_box(buf, pos, end)?;
        let box_end = pos + b.box_size as usize;
        if b.box_type == *b"stco" {
            let body_start = pos + b.header_size as usize;
            if box_end < body_start + 8 {
                return Err("Truncated stco box".to_string());
            }
            let count = u32::from_be_bytes([
                buf[body_start + 4],
                buf[body_start + 5],
                buf[body_start + 6],
                buf[body_start + 7],
            ]) as usize;
            let entries_start = body_start + 8;
            let needed = entries_start
                .checked_add(count * 4)
                .ok_or_else(|| "stco entry count overflow".to_string())?;
            if needed > box_end {
                return Err("stco entries exceed box length".to_string());
            }
            for i in 0..count {
                let off_pos = entries_start + i * 4;
                let old_off = u32::from_be_bytes([
                    buf[off_pos],
                    buf[off_pos + 1],
                    buf[off_pos + 2],
                    buf[off_pos + 3],
                ]) as u64;
                let new_off = map_chunk_offset(mappings, old_off)?;
                if new_off > u32::MAX as u64 {
                    return Err("Recomputed stco offset exceeds 32-bit limit".to_string());
                }
                buf[off_pos..off_pos + 4].copy_from_slice(&(new_off as u32).to_be_bytes());
            }
        } else if b.box_type == *b"co64" {
            let body_start = pos + b.header_size as usize;
            if box_end < body_start + 8 {
                return Err("Truncated co64 box".to_string());
            }
            let count = u32::from_be_bytes([
                buf[body_start + 4],
                buf[body_start + 5],
                buf[body_start + 6],
                buf[body_start + 7],
            ]) as usize;
            let entries_start = body_start + 8;
            let needed = entries_start
                .checked_add(count * 8)
                .ok_or_else(|| "co64 entry count overflow".to_string())?;
            if needed > box_end {
                return Err("co64 entries exceed box length".to_string());
            }
            for i in 0..count {
                let off_pos = entries_start + i * 8;
                let old_off = u64::from_be_bytes([
                    buf[off_pos],
                    buf[off_pos + 1],
                    buf[off_pos + 2],
                    buf[off_pos + 3],
                    buf[off_pos + 4],
                    buf[off_pos + 5],
                    buf[off_pos + 6],
                    buf[off_pos + 7],
                ]);
                let new_off = map_chunk_offset(mappings, old_off)?;
                buf[off_pos..off_pos + 8].copy_from_slice(&new_off.to_be_bytes());
            }
        } else if is_container_box(&b.box_type) {
            patch_chunk_offsets(buf, pos + b.header_size as usize, box_end, mappings)?;
        }
        pos = box_end;
    }
    Ok(())
}

fn copy_exact_range<R: Read + Seek, W: Write>(
    src: &mut R,
    dst: &mut W,
    offset: u64,
    mut remaining: u64,
    buf: &mut [u8],
) -> Result<(), String> {
    src.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek source failed: {e}"))?;
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = src
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Read source failed: {e}"))?;
        if n == 0 {
            return Err("Unexpected EOF while copying MP4 box".to_string());
        }
        dst.write_all(&buf[..n])
            .map_err(|e| format!("Write output failed: {e}"))?;
        remaining -= n as u64;
    }
    Ok(())
}

/// Losslessly strips C2PA and optional container metadata from an MP4/MOV/M4V file.
pub fn clean_mp4(src: &Path, dst: &Path, scope: MetadataScope) -> Result<CleanStats, String> {
    let mut in_file = File::open(src).map_err(|e| format!("Failed to open source: {e}"))?;
    let file_len = in_file
        .metadata()
        .map_err(|e| format!("Failed to stat source: {e}"))?
        .len();
    let boxes = read_top_boxes(&mut in_file, file_len)?;

    let mut is_fragmented = boxes.iter().any(|b| {
        matches!(
            &b.box_type,
            b"moof" | b"sidx" | b"mfra" | b"tfra"
        )
    });

    let mut has_moov = false;
    let mut moov_buffers: Vec<(usize, Vec<u8>)> = Vec::new();
    for (idx, b) in boxes.iter().enumerate() {
        if b.box_type == *b"moov" {
            has_moov = true;
            if b.box_size > MAX_MOOV_BYTES {
                return Err("moov box exceeds 256 MB safety limit".to_string());
            }
            let mut raw = vec![0u8; b.box_size as usize];
            in_file
                .seek(SeekFrom::Start(b.offset))
                .map_err(|e| format!("Seek moov failed: {e}"))?;
            in_file
                .read_exact(&mut raw)
                .map_err(|e| format!("Read moov failed: {e}"))?;

            let mut dummy_info = ScanInfo::default();
            scan_container_buf(
                &raw,
                b.header_size as usize,
                raw.len(),
                scope,
                &mut dummy_info,
                &mut is_fragmented,
            )?;
            moov_buffers.push((idx, raw));
        }
    }

    if !has_moov {
        return Err("Invalid MP4/MOV: missing moov box".to_string());
    }

    let out_file = File::create(dst).map_err(|e| format!("Failed to create output: {e}"))?;
    let mut writer = BufWriter::with_capacity(COPY_BUF_SIZE, out_file);
    let mut reader = BufReader::with_capacity(COPY_BUF_SIZE, in_file);
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];

    if is_fragmented {
        // Fragmented MP4: neutralize stripped boxes as equal-sized `free` boxes so no offsets change.
        for (idx, b) in boxes.iter().enumerate() {
            if b.should_strip(scope) {
                write_free_box_stream(&mut writer, b.box_size, b.header_size)?;
            } else if b.box_type == *b"moov" {
                let (_, raw) = moov_buffers
                    .iter_mut()
                    .find(|(i, _)| *i == idx)
                    .ok_or_else(|| "Missing moov buffer".to_string())?;
                let raw_len = raw.len();
                neutralize_container_in_place(raw, b.header_size as usize, raw_len, scope)?;
                writer
                    .write_all(raw)
                    .map_err(|e| format!("Write fragmented moov failed: {e}"))?;
            } else {
                copy_exact_range(
                    reader.get_mut(),
                    &mut writer,
                    b.offset,
                    b.box_size,
                    &mut copy_buf,
                )?;
            }
        }
    } else {
        enum TopPlan {
            Copy { offset: u64, size: u64 },
            Moov(Vec<u8>),
        }

        let mut plan: Vec<TopPlan> = Vec::with_capacity(boxes.len());
        let mut mappings: Vec<OffsetMapping> = Vec::with_capacity(boxes.len());
        let mut new_cursor = 0u64;

        for (idx, b) in boxes.iter().enumerate() {
            if b.should_strip(scope) {
                continue;
            }
            if b.box_type == *b"moov" {
                let (_, raw) = moov_buffers
                    .iter()
                    .find(|(i, _)| *i == idx)
                    .ok_or_else(|| "Missing moov buffer".to_string())?;
                let stripped = strip_container_buf(
                    raw,
                    b.header_size as usize,
                    raw.len(),
                    *b"moov",
                    scope,
                )?;
                let new_size = stripped.len() as u64;
                mappings.push(OffsetMapping {
                    old_start: b.offset,
                    old_end: b.offset + b.box_size,
                    new_start: new_cursor,
                });
                new_cursor += new_size;
                plan.push(TopPlan::Moov(stripped));
            } else {
                mappings.push(OffsetMapping {
                    old_start: b.offset,
                    old_end: b.offset + b.box_size,
                    new_start: new_cursor,
                });
                new_cursor += b.box_size;
                plan.push(TopPlan::Copy {
                    offset: b.offset,
                    size: b.box_size,
                });
            }
        }

        for item in &mut plan {
            if let TopPlan::Moov(ref mut moov) = item {
                let moov_len = moov.len();
                let top = parse_buf_box(moov, 0, moov_len)?;
                patch_chunk_offsets(moov, top.header_size as usize, moov_len, &mappings)?;
            }
        }

        for item in plan {
            match item {
                TopPlan::Moov(moov) => {
                    writer
                        .write_all(&moov)
                        .map_err(|e| format!("Write moov failed: {e}"))?;
                }
                TopPlan::Copy { offset, size } => {
                    copy_exact_range(reader.get_mut(), &mut writer, offset, size, &mut copy_buf)?;
                }
            }
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Flush output failed: {e}"))?;
    let out_file = writer
        .into_inner()
        .map_err(|e| format!("Finalize output failed: {e}"))?;
    let bytes_after = out_file
        .metadata()
        .map_err(|e| format!("Stat output failed: {e}"))?
        .len();

    Ok(CleanStats {
        bytes_before: file_len,
        bytes_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mediacleaner_mp4_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let sz = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(sz as usize);
        out.extend_from_slice(&sz.to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(payload);
        out
    }

    fn make_uuid_box(uuid: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(16 + body.len());
        payload.extend_from_slice(uuid);
        payload.extend_from_slice(body);
        make_box(b"uuid", &payload)
    }

    fn make_stco(offsets: &[u32]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(8 + offsets.len() * 4);
        payload.extend_from_slice(&[0u8; 4]); // version + flags
        payload.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
        for off in offsets {
            payload.extend_from_slice(&off.to_be_bytes());
        }
        make_box(b"stco", &payload)
    }

    fn make_co64(offsets: &[u64]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(8 + offsets.len() * 8);
        payload.extend_from_slice(&[0u8; 4]);
        payload.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
        for off in offsets {
            payload.extend_from_slice(&off.to_be_bytes());
        }
        make_box(b"co64", &payload)
    }

    fn build_moov_with_offsets(stco_or_co64: Vec<u8>, include_udta: bool) -> Vec<u8> {
        let stbl = make_box(b"stbl", &stco_or_co64);
        let minf = make_box(b"minf", &stbl);
        let mdia = make_box(b"mdia", &minf);
        let trak = make_box(b"trak", &mdia);
        let mvhd = make_box(b"mvhd", &[0u8; 24]);
        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        if include_udta {
            let meta = make_box(b"meta", &[0u8; 16]);
            moov_payload.extend_from_slice(&make_box(b"udta", &meta));
        }
        make_box(b"moov", &moov_payload)
    }

    fn read_stco_from_mp4(bytes: &[u8]) -> Vec<u32> {
        let pos = bytes.windows(4).position(|w| w == b"stco").unwrap() - 4;
        let count = u32::from_be_bytes([
            bytes[pos + 12],
            bytes[pos + 13],
            bytes[pos + 14],
            bytes[pos + 15],
        ]) as usize;
        (0..count)
            .map(|i| {
                let p = pos + 16 + i * 4;
                u32::from_be_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]])
            })
            .collect()
    }

    fn read_co64_from_mp4(bytes: &[u8]) -> Vec<u64> {
        let pos = bytes.windows(4).position(|w| w == b"co64").unwrap() - 4;
        let count = u32::from_be_bytes([
            bytes[pos + 12],
            bytes[pos + 13],
            bytes[pos + 14],
            bytes[pos + 15],
        ]) as usize;
        (0..count)
            .map(|i| {
                let p = pos + 16 + i * 8;
                u64::from_be_bytes([
                    bytes[p],
                    bytes[p + 1],
                    bytes[p + 2],
                    bytes[p + 3],
                    bytes[p + 4],
                    bytes[p + 5],
                    bytes[p + 6],
                    bytes[p + 7],
                ])
            })
            .collect()
    }

    #[test]
    fn cleans_standard_mp4_and_updates_stco() {
        let dir = temp_dir("standard");
        let src = dir.join("in.mp4");
        let dst_all = dir.join("out_all.mp4");
        let dst_c2pa = dir.join("out_c2pa.mp4");

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let c2pa = make_uuid_box(&C2PA_UUID, b"jumb_manifest_payload");
        let mdat_offset = (ftyp.len() + c2pa.len()) as u32;
        let chunk_off = mdat_offset + 8;
        let mdat = make_box(b"mdat", b"VIDEO_FRAME_BYTES");
        let moov = build_moov_with_offsets(make_stco(&[chunk_off]), true);

        let mut data = Vec::new();
        data.extend_from_slice(&ftyp);
        data.extend_from_slice(&c2pa);
        data.extend_from_slice(&mdat);
        data.extend_from_slice(&moov);
        fs::write(&src, &data).unwrap();

        let scan = scan_mp4(&src, MetadataScope::C2paAndMetadata).unwrap();
        assert!(scan.has_c2pa);
        assert!(scan.has_other_metadata);
        assert!(scan.needs_cleaning);

        clean_mp4(&src, &dst_all, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst_all).unwrap();
        assert!(!cleaned.windows(16).any(|w| w == C2PA_UUID));
        assert!(!cleaned.windows(4).any(|w| w == b"udta"));
        let new_offsets = read_stco_from_mp4(&cleaned);
        assert_eq!(new_offsets, vec![(ftyp.len() + 8) as u32]);
        assert_eq!(
            &cleaned[new_offsets[0] as usize..new_offsets[0] as usize + 17],
            b"VIDEO_FRAME_BYTES"
        );

        clean_mp4(&src, &dst_c2pa, MetadataScope::C2paOnly).unwrap();
        let cleaned_c2pa = fs::read(&dst_c2pa).unwrap();
        assert!(!cleaned_c2pa.windows(16).any(|w| w == C2PA_UUID));
        assert!(cleaned_c2pa.windows(4).any(|w| w == b"udta"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cleans_faststart_mp4_moov_before_mdat() {
        let dir = temp_dir("faststart");
        let src = dir.join("faststart.mp4");
        let dst = dir.join("faststart_clean.mp4");

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let c2pa = make_uuid_box(&C2PA_UUID, b"c2pa_data_here");
        let dummy_moov = build_moov_with_offsets(make_stco(&[0]), true);
        let orig_chunk_off = (ftyp.len() + c2pa.len() + dummy_moov.len() + 8) as u32;
        let moov = build_moov_with_offsets(make_stco(&[orig_chunk_off]), true);
        let mdat = make_box(b"mdat", b"FASTSTART_PAYLOAD");

        let mut data = Vec::new();
        data.extend_from_slice(&ftyp);
        data.extend_from_slice(&c2pa);
        data.extend_from_slice(&moov);
        data.extend_from_slice(&mdat);
        fs::write(&src, &data).unwrap();

        clean_mp4(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        let new_offsets = read_stco_from_mp4(&cleaned);
        assert_eq!(
            &cleaned[new_offsets[0] as usize..new_offsets[0] as usize + 17],
            b"FASTSTART_PAYLOAD"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cleans_co64_and_largesize_mp4() {
        let dir = temp_dir("co64");
        let src = dir.join("co64.mp4");
        let dst = dir.join("co64_clean.mp4");

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        // Build a 64-bit largesize C2PA uuid box
        let uuid_body = b"large_c2pa";
        let large_sz = (16 + 16 + uuid_body.len()) as u64;
        let mut c2pa_large = Vec::new();
        c2pa_large.extend_from_slice(&1u32.to_be_bytes());
        c2pa_large.extend_from_slice(b"uuid");
        c2pa_large.extend_from_slice(&large_sz.to_be_bytes());
        c2pa_large.extend_from_slice(&C2PA_UUID);
        c2pa_large.extend_from_slice(uuid_body);

        let chunk_off = (ftyp.len() + c2pa_large.len() + 8) as u64;
        let mdat = make_box(b"mdat", b"CO64_VIDEO");
        let moov = build_moov_with_offsets(make_co64(&[chunk_off]), false);

        let mut data = Vec::new();
        data.extend_from_slice(&ftyp);
        data.extend_from_slice(&c2pa_large);
        data.extend_from_slice(&mdat);
        data.extend_from_slice(&moov);
        fs::write(&src, &data).unwrap();

        clean_mp4(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        let new_offsets = read_co64_from_mp4(&cleaned);
        assert_eq!(new_offsets, vec![(ftyp.len() + 8) as u64]);
        assert_eq!(
            &cleaned[new_offsets[0] as usize..new_offsets[0] as usize + 10],
            b"CO64_VIDEO"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fragmented_mp4_neutralizes_c2pa_without_shifting_offsets() {
        let dir = temp_dir("frag");
        let src = dir.join("frag.mp4");
        let dst = dir.join("frag_clean.mp4");

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let mvex = make_box(b"mvex", &[0u8; 8]);
        let udta = make_box(b"udta", b"encoder_google");
        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvex);
        moov_payload.extend_from_slice(&udta);
        let moov = make_box(b"moov", &moov_payload);
        let c2pa = make_uuid_box(&C2PA_UUID, b"c2pa_frag_payload");
        let moof = make_box(b"moof", &[1, 2, 3, 4]);
        let mdat = make_box(b"mdat", b"FRAG_MEDIA");

        let mut data = Vec::new();
        data.extend_from_slice(&ftyp);
        data.extend_from_slice(&moov);
        data.extend_from_slice(&c2pa);
        data.extend_from_slice(&moof);
        data.extend_from_slice(&mdat);
        fs::write(&src, &data).unwrap();

        let moof_orig_offset = ftyp.len() + moov.len() + c2pa.len();

        clean_mp4(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        assert_eq!(cleaned.len(), data.len());
        assert!(!cleaned.windows(16).any(|w| w == C2PA_UUID));
        assert!(!cleaned.windows(4).any(|w| w == b"udta"));
        assert_eq!(
            &cleaned[moof_orig_offset..moof_orig_offset + moof.len()],
            moof.as_slice()
        );

        // Re-scanning neutralized file must report already clean.
        let rescan = scan_mp4(&dst, MetadataScope::C2paAndMetadata).unwrap();
        assert!(!rescan.needs_cleaning);

        let _ = fs::remove_dir_all(dir);
    }
}
