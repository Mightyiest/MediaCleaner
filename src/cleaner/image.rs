use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::cleaner::{CleanStats, ScanInfo};
use crate::config::MetadataScope;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const COPY_BUF_SIZE: usize = 256 * 1024;

// ---------------- PNG ----------------

fn is_png_c2pa(chunk_type: &[u8; 4]) -> bool {
    chunk_type == b"caBX"
}

fn is_png_other_meta(chunk_type: &[u8; 4]) -> bool {
    matches!(chunk_type, b"eXIf" | b"tEXt" | b"iTXt" | b"zTXt")
}

pub fn scan_png(path: &Path, scope: MetadataScope) -> Result<ScanInfo, String> {
    let mut file = BufReader::new(File::open(path).map_err(|e| format!("Failed to open PNG: {e}"))?);
    let file_len = file
        .get_ref()
        .metadata()
        .map_err(|e| format!("Failed to stat PNG: {e}"))?
        .len();
    let mut sig = [0u8; 8];
    file.read_exact(&mut sig)
        .map_err(|e| format!("Invalid PNG header: {e}"))?;
    if sig != PNG_SIG {
        return Err("Not a valid PNG file".to_string());
    }

    let mut info = ScanInfo::default();
    let mut pos = 8u64;
    while pos < file_len {
        if file_len - pos < 12 {
            return Err("Truncated PNG chunk".to_string());
        }
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr)
            .map_err(|e| format!("Read PNG chunk header failed: {e}"))?;
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let total = 12 + len;
        if pos + total > file_len {
            return Err("PNG chunk extends past EOF".to_string());
        }
        if is_png_c2pa(&typ) {
            info.has_c2pa = true;
            info.c2pa_bytes += total;
            info.removable_bytes += total;
        } else if is_png_other_meta(&typ) {
            info.has_other_metadata = true;
            if scope == MetadataScope::C2paAndMetadata {
                info.removable_bytes += total;
            }
        }
        file.seek(SeekFrom::Current((len + 4) as i64))
            .map_err(|e| format!("Seek PNG chunk failed: {e}"))?;
        pos += total;
        if typ == *b"IEND" {
            break;
        }
    }

    info.needs_cleaning =
        info.has_c2pa || (scope == MetadataScope::C2paAndMetadata && info.has_other_metadata);
    Ok(info)
}

pub fn clean_png(src: &Path, dst: &Path, scope: MetadataScope) -> Result<CleanStats, String> {
    let mut reader = BufReader::new(File::open(src).map_err(|e| format!("Failed to open PNG: {e}"))?);
    let bytes_before = reader
        .get_ref()
        .metadata()
        .map_err(|e| format!("Failed to stat PNG: {e}"))?
        .len();

    let mut sig = [0u8; 8];
    reader
        .read_exact(&mut sig)
        .map_err(|e| format!("Invalid PNG header: {e}"))?;
    if sig != PNG_SIG {
        return Err("Not a valid PNG file".to_string());
    }

    let mut writer =
        BufWriter::new(File::create(dst).map_err(|e| format!("Failed to create PNG output: {e}"))?);
    writer
        .write_all(&sig)
        .map_err(|e| format!("Write PNG signature failed: {e}"))?;

    let mut pos = 8u64;
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    while pos < bytes_before {
        if bytes_before - pos < 12 {
            return Err("Truncated PNG chunk".to_string());
        }
        let mut hdr = [0u8; 8];
        reader
            .read_exact(&mut hdr)
            .map_err(|e| format!("Read PNG chunk header failed: {e}"))?;
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let total = 12 + len;
        if pos + total > bytes_before {
            return Err("PNG chunk extends past EOF".to_string());
        }

        let strip = is_png_c2pa(&typ)
            || (scope == MetadataScope::C2paAndMetadata && is_png_other_meta(&typ));
        if strip {
            reader
                .seek(SeekFrom::Current((len + 4) as i64))
                .map_err(|e| format!("Skip PNG chunk failed: {e}"))?;
        } else {
            writer
                .write_all(&hdr)
                .map_err(|e| format!("Write PNG chunk header failed: {e}"))?;
            copy_n_bytes(&mut reader, &mut writer, len + 4, &mut copy_buf)?;
        }
        pos += total;
        if typ == *b"IEND" {
            break;
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Flush PNG failed: {e}"))?;
    let out_file = writer
        .into_inner()
        .map_err(|e| format!("Finalize PNG failed: {e}"))?;
    let bytes_after = out_file
        .metadata()
        .map_err(|e| format!("Stat PNG output failed: {e}"))?
        .len();
    Ok(CleanStats {
        bytes_before,
        bytes_after,
    })
}

// ---------------- JPEG ----------------

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_jpeg_c2pa_app11(payload: &[u8]) -> bool {
    payload.starts_with(b"JP")
        || contains_ascii_ci(payload, b"jumb")
        || contains_ascii_ci(payload, b"c2pa")
}

fn is_jpeg_other_meta(marker: u8) -> bool {
    matches!(marker, 0xE1 | 0xEC | 0xED | 0xFE)
}

fn is_jpeg_standalone_marker(marker: u8) -> bool {
    matches!(marker, 0x01 | 0xD0..=0xD9)
}

fn read_jpeg_marker<R: Read>(r: &mut R) -> Result<Option<u8>, String> {
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b) {
            Ok(0) => return Ok(None),
            Ok(_) => {
                if b[0] == 0xFF {
                    break;
                }
            }
            Err(e) => return Err(format!("Read JPEG marker failed: {e}")),
        }
    }
    loop {
        match r.read(&mut b) {
            Ok(0) => return Ok(None),
            Ok(_) => {
                if b[0] != 0xFF {
                    return Ok(Some(b[0]));
                }
            }
            Err(e) => return Err(format!("Read JPEG marker byte failed: {e}")),
        }
    }
}

pub fn scan_jpeg(path: &Path, scope: MetadataScope) -> Result<ScanInfo, String> {
    let mut reader = BufReader::new(File::open(path).map_err(|e| format!("Failed to open JPEG: {e}"))?);
    let mut soi = [0u8; 2];
    reader
        .read_exact(&mut soi)
        .map_err(|e| format!("Invalid JPEG header: {e}"))?;
    if soi != [0xFF, 0xD8] {
        return Err("Not a valid JPEG file".to_string());
    }

    let mut info = ScanInfo::default();
    while let Some(marker) = read_jpeg_marker(&mut reader)? {
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if is_jpeg_standalone_marker(marker) {
            continue;
        }
        let mut len_bytes = [0u8; 2];
        reader
            .read_exact(&mut len_bytes)
            .map_err(|e| format!("Read JPEG segment length failed: {e}"))?;
        let seg_len = u16::from_be_bytes(len_bytes) as usize;
        if seg_len < 2 {
            return Err("Invalid JPEG segment length".to_string());
        }
        let payload_len = seg_len - 2;
        if marker == 0xEB {
            let mut payload = vec![0u8; payload_len];
            reader
                .read_exact(&mut payload)
                .map_err(|e| format!("Read JPEG APP11 failed: {e}"))?;
            if is_jpeg_c2pa_app11(&payload) {
                info.has_c2pa = true;
                let total = (2 + seg_len) as u64;
                info.c2pa_bytes += total;
                info.removable_bytes += total;
            }
        } else {
            if is_jpeg_other_meta(marker) {
                info.has_other_metadata = true;
                if scope == MetadataScope::C2paAndMetadata {
                    info.removable_bytes += (2 + seg_len) as u64;
                }
            }
            reader
                .seek(SeekFrom::Current(payload_len as i64))
                .map_err(|e| format!("Seek JPEG segment failed: {e}"))?;
        }
    }

    info.needs_cleaning =
        info.has_c2pa || (scope == MetadataScope::C2paAndMetadata && info.has_other_metadata);
    Ok(info)
}

pub fn clean_jpeg(src: &Path, dst: &Path, scope: MetadataScope) -> Result<CleanStats, String> {
    let mut reader = BufReader::new(File::open(src).map_err(|e| format!("Failed to open JPEG: {e}"))?);
    let bytes_before = reader
        .get_ref()
        .metadata()
        .map_err(|e| format!("Failed to stat JPEG: {e}"))?
        .len();

    let mut soi = [0u8; 2];
    reader
        .read_exact(&mut soi)
        .map_err(|e| format!("Invalid JPEG header: {e}"))?;
    if soi != [0xFF, 0xD8] {
        return Err("Not a valid JPEG file".to_string());
    }

    let mut writer =
        BufWriter::new(File::create(dst).map_err(|e| format!("Failed to create JPEG output: {e}"))?);
    writer
        .write_all(&soi)
        .map_err(|e| format!("Write JPEG SOI failed: {e}"))?;

    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    while let Some(marker) = read_jpeg_marker(&mut reader)? {
        if is_jpeg_standalone_marker(marker) {
            writer
                .write_all(&[0xFF, marker])
                .map_err(|e| format!("Write JPEG marker failed: {e}"))?;
            if marker == 0xD9 {
                break;
            }
            continue;
        }

        let mut len_bytes = [0u8; 2];
        reader
            .read_exact(&mut len_bytes)
            .map_err(|e| format!("Read JPEG segment length failed: {e}"))?;
        let seg_len = u16::from_be_bytes(len_bytes) as usize;
        if seg_len < 2 {
            return Err("Invalid JPEG segment length".to_string());
        }
        let payload_len = seg_len - 2;

        if marker == 0xDA {
            writer
                .write_all(&[0xFF, marker, len_bytes[0], len_bytes[1]])
                .map_err(|e| format!("Write JPEG SOS header failed: {e}"))?;
            copy_n_bytes(&mut reader, &mut writer, payload_len as u64, &mut copy_buf)?;
            // Copy entropy-coded scan data + EOI verbatim to EOF
            loop {
                let n = reader
                    .read(&mut copy_buf)
                    .map_err(|e| format!("Read JPEG scan data failed: {e}"))?;
                if n == 0 {
                    break;
                }
                writer
                    .write_all(&copy_buf[..n])
                    .map_err(|e| format!("Write JPEG scan data failed: {e}"))?;
            }
            break;
        }

        if marker == 0xEB {
            let mut payload = vec![0u8; payload_len];
            reader
                .read_exact(&mut payload)
                .map_err(|e| format!("Read JPEG APP11 failed: {e}"))?;
            if !is_jpeg_c2pa_app11(&payload) {
                writer
                    .write_all(&[0xFF, marker, len_bytes[0], len_bytes[1]])
                    .map_err(|e| format!("Write JPEG APP11 header failed: {e}"))?;
                writer
                    .write_all(&payload)
                    .map_err(|e| format!("Write JPEG APP11 payload failed: {e}"))?;
            }
        } else if scope == MetadataScope::C2paAndMetadata && is_jpeg_other_meta(marker) {
            reader
                .seek(SeekFrom::Current(payload_len as i64))
                .map_err(|e| format!("Skip JPEG metadata failed: {e}"))?;
        } else {
            writer
                .write_all(&[0xFF, marker, len_bytes[0], len_bytes[1]])
                .map_err(|e| format!("Write JPEG segment header failed: {e}"))?;
            copy_n_bytes(&mut reader, &mut writer, payload_len as u64, &mut copy_buf)?;
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Flush JPEG failed: {e}"))?;
    let out_file = writer
        .into_inner()
        .map_err(|e| format!("Finalize JPEG failed: {e}"))?;
    let bytes_after = out_file
        .metadata()
        .map_err(|e| format!("Stat JPEG output failed: {e}"))?
        .len();
    Ok(CleanStats {
        bytes_before,
        bytes_after,
    })
}

// ---------------- WebP ----------------

fn is_webp_c2pa(fourcc: &[u8; 4]) -> bool {
    fourcc == b"C2PA" || fourcc == b"JUMB"
}

fn is_webp_other_meta(fourcc: &[u8; 4]) -> bool {
    fourcc == b"EXIF" || fourcc == b"XMP "
}

#[derive(Debug)]
struct RiffChunk {
    fourcc: [u8; 4],
    data_offset: u64,
    size: u64,
    padded_size: u64,
}

fn read_webp_chunks(file: &mut File, file_len: u64) -> Result<Vec<RiffChunk>, String> {
    if file_len < 12 {
        return Err("Not a valid WebP file".to_string());
    }
    let mut hdr = [0u8; 12];
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Seek WebP failed: {e}"))?;
    file.read_exact(&mut hdr)
        .map_err(|e| format!("Read WebP header failed: {e}"))?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WEBP" {
        return Err("Not a valid WebP RIFF file".to_string());
    }

    let mut chunks = Vec::new();
    let mut pos = 12u64;
    while pos < file_len {
        if file_len - pos < 8 {
            return Err("Truncated WebP chunk".to_string());
        }
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("Seek WebP chunk failed: {e}"))?;
        let mut ch = [0u8; 8];
        file.read_exact(&mut ch)
            .map_err(|e| format!("Read WebP chunk failed: {e}"))?;
        let fourcc = [ch[0], ch[1], ch[2], ch[3]];
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
        let pad = size % 2;
        let padded_size = size + pad;
        let data_offset = pos + 8;
        if data_offset + size > file_len {
            return Err("WebP chunk extends past EOF".to_string());
        }
        // Tolerate an unpadded final chunk if at exact EOF
        let actual_padded = if data_offset + padded_size > file_len {
            size
        } else {
            padded_size
        };
        chunks.push(RiffChunk {
            fourcc,
            data_offset,
            size,
            padded_size: actual_padded,
        });
        pos = data_offset + actual_padded;
    }
    Ok(chunks)
}

pub fn scan_webp(path: &Path, scope: MetadataScope) -> Result<ScanInfo, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open WebP: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat WebP: {e}"))?
        .len();
    let chunks = read_webp_chunks(&mut file, file_len)?;

    let mut info = ScanInfo::default();
    for ch in &chunks {
        let total = 8 + ch.padded_size;
        if is_webp_c2pa(&ch.fourcc) {
            info.has_c2pa = true;
            info.c2pa_bytes += total;
            info.removable_bytes += total;
        } else if is_webp_other_meta(&ch.fourcc) {
            info.has_other_metadata = true;
            if scope == MetadataScope::C2paAndMetadata {
                info.removable_bytes += total;
            }
        }
    }
    info.needs_cleaning =
        info.has_c2pa || (scope == MetadataScope::C2paAndMetadata && info.has_other_metadata);
    Ok(info)
}

pub fn clean_webp(src: &Path, dst: &Path, scope: MetadataScope) -> Result<CleanStats, String> {
    let mut in_file = File::open(src).map_err(|e| format!("Failed to open WebP: {e}"))?;
    let bytes_before = in_file
        .metadata()
        .map_err(|e| format!("Failed to stat WebP: {e}"))?
        .len();
    let chunks = read_webp_chunks(&mut in_file, bytes_before)?;

    let kept: Vec<&RiffChunk> = chunks
        .iter()
        .filter(|ch| {
            !(is_webp_c2pa(&ch.fourcc)
                || (scope == MetadataScope::C2paAndMetadata && is_webp_other_meta(&ch.fourcc)))
        })
        .collect();

    let has_exif = kept.iter().any(|c| c.fourcc == *b"EXIF");
    let has_xmp = kept.iter().any(|c| c.fourcc == *b"XMP ");

    let payload_bytes: u64 = 4 + kept
        .iter()
        .map(|c| 8 + c.size + (c.size % 2))
        .sum::<u64>();
    if payload_bytes > u32::MAX as u64 {
        return Err("WebP output exceeds 4 GB RIFF limit".to_string());
    }

    let mut writer =
        BufWriter::new(File::create(dst).map_err(|e| format!("Failed to create WebP output: {e}"))?);
    writer
        .write_all(b"RIFF")
        .map_err(|e| format!("Write WebP RIFF failed: {e}"))?;
    writer
        .write_all(&(payload_bytes as u32).to_le_bytes())
        .map_err(|e| format!("Write WebP size failed: {e}"))?;
    writer
        .write_all(b"WEBP")
        .map_err(|e| format!("Write WebP type failed: {e}"))?;

    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    for ch in kept {
        writer
            .write_all(&ch.fourcc)
            .map_err(|e| format!("Write WebP chunk fourcc failed: {e}"))?;
        writer
            .write_all(&(ch.size as u32).to_le_bytes())
            .map_err(|e| format!("Write WebP chunk size failed: {e}"))?;

        if ch.fourcc == *b"VP8X" && ch.size >= 10 {
            let mut vp8x = vec![0u8; ch.size as usize];
            in_file
                .seek(SeekFrom::Start(ch.data_offset))
                .map_err(|e| format!("Seek VP8X failed: {e}"))?;
            in_file
                .read_exact(&mut vp8x)
                .map_err(|e| format!("Read VP8X failed: {e}"))?;
            if !has_exif {
                vp8x[0] &= !0x08;
            }
            if !has_xmp {
                vp8x[0] &= !0x04;
            }
            writer
                .write_all(&vp8x)
                .map_err(|e| format!("Write VP8X failed: {e}"))?;
        } else {
            in_file
                .seek(SeekFrom::Start(ch.data_offset))
                .map_err(|e| format!("Seek WebP chunk data failed: {e}"))?;
            copy_n_bytes(&mut in_file, &mut writer, ch.size, &mut copy_buf)?;
        }

        if ch.size % 2 == 1 {
            writer
                .write_all(&[0u8])
                .map_err(|e| format!("Write WebP pad byte failed: {e}"))?;
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Flush WebP failed: {e}"))?;
    let out_file = writer
        .into_inner()
        .map_err(|e| format!("Finalize WebP failed: {e}"))?;
    let bytes_after = out_file
        .metadata()
        .map_err(|e| format!("Stat WebP output failed: {e}"))?
        .len();
    Ok(CleanStats {
        bytes_before,
        bytes_after,
    })
}

fn copy_n_bytes<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    mut remaining: u64,
    buf: &mut [u8],
) -> Result<(), String> {
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = reader
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Read image bytes failed: {e}"))?;
        if n == 0 {
            return Err("Unexpected EOF while copying image bytes".to_string());
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("Write image bytes failed: {e}"))?;
        remaining -= n as u64;
    }
    Ok(())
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
        let dir = std::env::temp_dir().join(format!("mediacleaner_img_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png_chunk(typ: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0u8; 4]);
        out
    }

    #[test]
    fn cleans_png_preserving_iccp_and_idat() {
        let dir = temp_dir("png");
        let src = dir.join("in.png");
        let dst = dir.join("out.png");

        let mut png = Vec::new();
        png.extend_from_slice(&PNG_SIG);
        png.extend_from_slice(&png_chunk(b"IHDR", &[0u8; 13]));
        png.extend_from_slice(&png_chunk(b"iCCP", b"sRGB_ICC"));
        png.extend_from_slice(&png_chunk(b"caBX", b"c2pa_manifest"));
        png.extend_from_slice(&png_chunk(b"tEXt", b"Software\0AI"));
        png.extend_from_slice(&png_chunk(b"IDAT", b"PIXELS"));
        png.extend_from_slice(&png_chunk(b"IEND", b""));
        fs::write(&src, &png).unwrap();

        let scan = scan_png(&src, MetadataScope::C2paAndMetadata).unwrap();
        assert!(scan.has_c2pa);
        assert!(scan.has_other_metadata);
        assert!(scan.needs_cleaning);

        clean_png(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        assert!(!cleaned.windows(4).any(|w| w == b"caBX"));
        assert!(!cleaned.windows(4).any(|w| w == b"tEXt"));
        assert!(cleaned.windows(4).any(|w| w == b"iCCP"));
        assert!(cleaned.windows(4).any(|w| w == b"IDAT"));
        assert!(!scan_png(&dst, MetadataScope::C2paAndMetadata)
            .unwrap()
            .needs_cleaning);

        let _ = fs::remove_dir_all(dir);
    }

    fn jpeg_seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let len = (2 + payload.len()) as u16;
        let mut out = Vec::with_capacity(4 + payload.len());
        out.extend_from_slice(&[0xFF, marker]);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn cleans_jpeg_preserving_app0_and_app2_icc() {
        let dir = temp_dir("jpeg");
        let src = dir.join("in.jpg");
        let dst = dir.join("out.jpg");

        let mut jpg = Vec::new();
        jpg.extend_from_slice(&[0xFF, 0xD8]);
        jpg.extend_from_slice(&jpeg_seg(0xE0, b"JFIF\0\x01\x01"));
        jpg.extend_from_slice(&jpeg_seg(0xE1, b"Exif\0\0fake"));
        jpg.extend_from_slice(&jpeg_seg(0xE2, b"ICC_PROFILE\0"));
        jpg.extend_from_slice(&jpeg_seg(0xEB, b"JP\x01c2pa_jumbf"));
        jpg.extend_from_slice(&jpeg_seg(0xDA, b"\x01\x01\x00\x00\x3F\x00"));
        jpg.extend_from_slice(b"ENTROPY_SCAN_BYTES");
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        fs::write(&src, &jpg).unwrap();

        let scan = scan_jpeg(&src, MetadataScope::C2paAndMetadata).unwrap();
        assert!(scan.has_c2pa);
        assert!(scan.has_other_metadata);

        clean_jpeg(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        assert!(cleaned.windows(4).any(|w| w == b"JFIF"));
        assert!(cleaned.windows(11).any(|w| w == b"ICC_PROFILE"));
        assert!(!cleaned.windows(4).any(|w| w == b"Exif"));
        assert!(!cleaned.windows(4).any(|w| w == b"c2pa"));
        assert!(cleaned.windows(18).any(|w| w == b"ENTROPY_SCAN_BYTES"));

        let _ = fs::remove_dir_all(dir);
    }

    fn webp_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() % 2));
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    #[test]
    fn cleans_webp_and_updates_vp8x_and_riff_size() {
        let dir = temp_dir("webp");
        let src = dir.join("in.webp");
        let dst = dir.join("out.webp");

        // VP8X flags: ICCP (0x20) | Alpha (0x10) | EXIF (0x08) | XMP (0x04) = 0x3C
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x3C;

        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        body.extend_from_slice(&webp_chunk(b"VP8X", &vp8x));
        body.extend_from_slice(&webp_chunk(b"ICCP", b"ICC"));
        body.extend_from_slice(&webp_chunk(b"VP8 ", b"IMGDATA"));
        body.extend_from_slice(&webp_chunk(b"C2PA", b"MANIFEST"));
        body.extend_from_slice(&webp_chunk(b"EXIF", b"EXIFDATA"));
        body.extend_from_slice(&webp_chunk(b"XMP ", b"XMPDATA"));

        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&(body.len() as u32).to_le_bytes());
        webp.extend_from_slice(&body);
        fs::write(&src, &webp).unwrap();

        clean_webp(&src, &dst, MetadataScope::C2paAndMetadata).unwrap();
        let cleaned = fs::read(&dst).unwrap();
        let riff_size = u32::from_le_bytes([cleaned[4], cleaned[5], cleaned[6], cleaned[7]]) as usize;
        assert_eq!(riff_size + 8, cleaned.len());
        assert!(!cleaned.windows(4).any(|w| w == b"C2PA"));
        assert!(!cleaned.windows(4).any(|w| w == b"EXIF"));
        assert!(!cleaned.windows(4).any(|w| w == b"XMP "));
        assert!(cleaned.windows(4).any(|w| w == b"ICCP"));
        // VP8X flags should now be 0x30 (ICCP + Alpha kept, EXIF + XMP cleared)
        let vp8x_pos = cleaned.windows(4).position(|w| w == b"VP8X").unwrap();
        assert_eq!(cleaned[vp8x_pos + 8], 0x30);

        let _ = fs::remove_dir_all(dir);
    }
}
