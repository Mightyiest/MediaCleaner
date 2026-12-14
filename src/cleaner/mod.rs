pub mod ffmpeg;
pub mod image;
pub mod mp4;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::{AppConfig, Engine, MetadataScope, OutputMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Mp4,
    Png,
    Jpeg,
    Webp,
    FfmpegVideo,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanInfo {
    pub has_c2pa: bool,
    pub c2pa_bytes: u64,
    pub has_other_metadata: bool,
    pub removable_bytes: u64,
    pub needs_cleaning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanStats {
    pub bytes_before: u64,
    pub bytes_after: u64,
}

#[derive(Debug, Clone)]
pub struct InputEntry {
    pub source: PathBuf,
    pub rel_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum FileOutcome {
    Cleaned { bytes_saved: i64 },
    SkippedClean,
    CopiedClean,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ProgressUpdate {
    pub current_index: usize,
    pub total: usize,
    pub current_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct BatchSummary {
    pub total_files: usize,
    pub cleaned_count: usize,
    pub skipped_count: usize,
    pub copied_count: usize,
    pub cancelled: bool,
    pub total_bytes_saved: i64,
    pub failed: Vec<(String, String)>,
    pub open_folder_target: Option<PathBuf>,
}

pub fn detect_kind(path: &Path, engine: Engine) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" => Some(MediaKind::Mp4),
        "png" => Some(MediaKind::Png),
        "jpg" | "jpeg" => Some(MediaKind::Jpeg),
        "webp" => Some(MediaKind::Webp),
        "mkv" | "webm" | "avi" | "mts" | "m2ts" if engine != Engine::Native => {
            Some(MediaKind::FfmpegVideo)
        }
        _ => None,
    }
}

fn is_temp_artifact(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.contains(".mediacleaner.tmp.") || name.contains(".mediacleaner.old.")
}

fn should_skip_dir(dir: &Path, config: &AppConfig) -> bool {
    if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if lower == "_backup"
            || lower == "cleaned"
            || lower == config.sanitized_subfolder_name().to_ascii_lowercase()
        {
            return true;
        }
    }
    if let Some(ref target) = config.target_folder {
        if paths_equal(dir, target) {
            return true;
        }
    }
    false
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

/// Recursively collects supported media files from dropped files/folders while skipping
/// `_backup`, `cleaned`, and active output folders.
pub fn collect_input_files(dropped: &[PathBuf], config: &AppConfig) -> Vec<InputEntry> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    for path in dropped {
        if path.is_dir() {
            let root = path;
            walk_dir(root, root, config, &mut entries, &mut seen);
        } else if path.is_file() && !is_temp_artifact(path) {
            if detect_kind(path, config.engine).is_some() {
                let key = normalize_key(path);
                if seen.insert(key) {
                    entries.push(InputEntry {
                        source: path.to_path_buf(),
                        rel_path: None,
                    });
                }
            }
        }
    }

    entries
}

fn walk_dir(
    root: &Path,
    current: &Path,
    config: &AppConfig,
    entries: &mut Vec<InputEntry>,
    seen: &mut HashSet<String>,
) {
    let Ok(read_dir) = fs::read_dir(current) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(|r| r.ok().map(|e| e.path())).collect();
    children.sort();

    for child in children {
        if child.is_dir() {
            if !should_skip_dir(&child, config) {
                walk_dir(root, &child, config, entries, seen);
            }
        } else if child.is_file() && !is_temp_artifact(&child) {
            if detect_kind(&child, config.engine).is_some() {
                let key = normalize_key(&child);
                if seen.insert(key) {
                    let rel = child.strip_prefix(root).ok().map(PathBuf::from);
                    entries.push(InputEntry {
                        source: child,
                        rel_path: rel,
                    });
                }
            }
        }
    }
}

fn normalize_key(p: &Path) -> String {
    let canonical = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows) {
        canonical.to_string_lossy().to_ascii_lowercase()
    } else {
        canonical.to_string_lossy().into_owned()
    }
}

pub fn scan_file(path: &Path, kind: MediaKind, scope: MetadataScope) -> Result<ScanInfo, String> {
    match kind {
        MediaKind::Mp4 => mp4::scan_mp4(path, scope),
        MediaKind::Png => image::scan_png(path, scope),
        MediaKind::Jpeg => image::scan_jpeg(path, scope),
        MediaKind::Webp => image::scan_webp(path, scope),
        MediaKind::FfmpegVideo => Ok(ScanInfo {
            needs_cleaning: true,
            ..Default::default()
        }),
    }
}

fn resolve_dest_path(entry: &InputEntry, config: &AppConfig) -> Result<PathBuf, String> {
    let file_name = entry
        .source
        .file_name()
        .ok_or_else(|| "Invalid source filename".to_string())?;
    match config.output_mode {
        OutputMode::ReplaceInPlace => Ok(entry.source.clone()),
        OutputMode::Subfolder => {
            let parent = entry
                .source
                .parent()
                .ok_or_else(|| "Source file has no parent folder".to_string())?;
            Ok(parent.join(config.sanitized_subfolder_name()).join(file_name))
        }
        OutputMode::TargetFolder => {
            let target = config
                .target_folder
                .as_ref()
                .ok_or_else(|| "No target folder selected".to_string())?;
            if let Some(ref rel) = entry.rel_path {
                Ok(target.join(rel))
            } else {
                Ok(target.join(file_name))
            }
        }
    }
}

fn make_sibling_temp_path(dest: &Path, tag: &str) -> Result<PathBuf, String> {
    let parent = dest
        .parent()
        .ok_or_else(|| "Destination has no parent folder".to_string())?;
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = if ext.is_empty() {
        format!(".{stem}.mediacleaner.{tag}")
    } else {
        format!(".{stem}.mediacleaner.{tag}.{ext}")
    };
    Ok(parent.join(name))
}

fn unique_backup_path(src: &Path) -> Result<PathBuf, String> {
    let parent = src
        .parent()
        .ok_or_else(|| "Source file has no parent folder".to_string())?;
    let backup_dir = parent.join("_backup");
    fs::create_dir_all(&backup_dir)
        .map_err(|e| format!("Failed to create _backup folder: {e}"))?;

    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");

    let first_name = if ext.is_empty() {
        stem.to_string()
    } else {
        format!("{stem}.{ext}")
    };
    let first = backup_dir.join(first_name);
    if !first.exists() {
        return Ok(first);
    }

    for n in 2..=9999u32 {
        let candidate_name = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let candidate = backup_dir.join(candidate_name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }

    Err("Could not allocate a unique backup filename".to_string())
}

fn format_rename_error(err: &io::Error, context: &str) -> String {
    let is_locked = err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(32) | Some(33));
    if is_locked {
        "File is in use (close Premiere Pro / Media Encoder and retry)".to_string()
    } else {
        format!("{context}: {err}")
    }
}

fn run_cleaner_to_temp(
    src: &Path,
    temp: &Path,
    kind: MediaKind,
    config: &AppConfig,
    ffmpeg_path: Option<&Path>,
) -> Result<CleanStats, String> {
    match kind {
        MediaKind::Png => image::clean_png(src, temp, config.metadata_scope),
        MediaKind::Jpeg => image::clean_jpeg(src, temp, config.metadata_scope),
        MediaKind::Webp => image::clean_webp(src, temp, config.metadata_scope),
        MediaKind::Mp4 => match config.engine {
            Engine::Native => mp4::clean_mp4(src, temp, config.metadata_scope),
            Engine::FfmpegRemux => {
                let ff = ffmpeg_path
                    .ok_or_else(|| "FFmpeg executable not found".to_string())?;
                ffmpeg::clean_with_ffmpeg(ff, src, temp, false)
            }
            Engine::FfmpegReencode => {
                let ff = ffmpeg_path
                    .ok_or_else(|| "FFmpeg executable not found".to_string())?;
                ffmpeg::clean_with_ffmpeg(ff, src, temp, true)
            }
        },
        MediaKind::FfmpegVideo => {
            let ff = ffmpeg_path.ok_or_else(|| "FFmpeg executable not found".to_string())?;
            ffmpeg::clean_with_ffmpeg(ff, src, temp, config.engine == Engine::FfmpegReencode)
        }
    }
}

/// Cleans or copies a single file according to `config`.
pub fn process_single_file(
    entry: &InputEntry,
    config: &AppConfig,
    ffmpeg_path: Option<&Path>,
) -> (PathBuf, FileOutcome) {
    let dest = match resolve_dest_path(entry, config) {
        Ok(d) => d,
        Err(e) => return (entry.source.clone(), FileOutcome::Failed(e)),
    };

    let Some(kind) = detect_kind(&entry.source, config.engine) else {
        return (dest, FileOutcome::Failed("Unsupported file type".to_string()));
    };

    // For native formats (and images), scan first to skip/copy already-clean files.
    let should_prescan = kind != MediaKind::FfmpegVideo && config.engine == Engine::Native
        || matches!(kind, MediaKind::Png | MediaKind::Jpeg | MediaKind::Webp);

    if should_prescan {
        match scan_file(&entry.source, kind, config.metadata_scope) {
            Ok(scan) if !scan.needs_cleaning => {
                if config.output_mode == OutputMode::ReplaceInPlace {
                    return (dest, FileOutcome::SkippedClean);
                }
                if let Some(parent) = dest.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        return (
                            dest,
                            FileOutcome::Failed(format!("Failed to create output folder: {e}")),
                        );
                    }
                }
                if !paths_equal(&entry.source, &dest) {
                    if let Err(e) = fs::copy(&entry.source, &dest) {
                        return (
                            dest,
                            FileOutcome::Failed(format!("Failed to copy clean file: {e}")),
                        );
                    }
                }
                return (dest, FileOutcome::CopiedClean);
            }
            Ok(_) => {}
            Err(e) => return (dest, FileOutcome::Failed(e)),
        }
    }

    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return (
                dest,
                FileOutcome::Failed(format!("Failed to create output folder: {e}")),
            );
        }
    }

    let temp = match make_sibling_temp_path(&dest, "tmp") {
        Ok(p) => p,
        Err(e) => return (dest, FileOutcome::Failed(e)),
    };
    let _ = fs::remove_file(&temp);

    let stats = match run_cleaner_to_temp(&entry.source, &temp, kind, config, ffmpeg_path) {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_file(&temp);
            return (dest, FileOutcome::Failed(e));
        }
    };

    if stats.bytes_after == 0 {
        let _ = fs::remove_file(&temp);
        return (
            dest,
            FileOutcome::Failed("Cleaned output was empty (aborted safely)".to_string()),
        );
    }

    if config.output_mode == OutputMode::ReplaceInPlace {
        if config.keep_backup {
            let backup_path = match unique_backup_path(&entry.source) {
                Ok(p) => p,
                Err(e) => {
                    let _ = fs::remove_file(&temp);
                    return (dest, FileOutcome::Failed(e));
                }
            };

            if let Err(e) = fs::rename(&entry.source, &backup_path) {
                let _ = fs::remove_file(&temp);
                return (
                    dest,
                    FileOutcome::Failed(format_rename_error(&e, "Failed to move original to _backup")),
                );
            }

            if let Err(e) = fs::rename(&temp, &entry.source) {
                let _ = fs::rename(&backup_path, &entry.source);
                let _ = fs::remove_file(&temp);
                return (
                    dest,
                    FileOutcome::Failed(format_rename_error(&e, "Failed to place cleaned file")),
                );
            }
        } else {
            let old_path = match make_sibling_temp_path(&entry.source, "old") {
                Ok(p) => p,
                Err(e) => {
                    let _ = fs::remove_file(&temp);
                    return (dest, FileOutcome::Failed(e));
                }
            };
            let _ = fs::remove_file(&old_path);

            if let Err(e) = fs::rename(&entry.source, &old_path) {
                let _ = fs::remove_file(&temp);
                return (
                    dest,
                    FileOutcome::Failed(format_rename_error(&e, "Failed to replace original")),
                );
            }

            if let Err(e) = fs::rename(&temp, &entry.source) {
                let _ = fs::rename(&old_path, &entry.source);
                let _ = fs::remove_file(&temp);
                return (
                    dest,
                    FileOutcome::Failed(format_rename_error(&e, "Failed to place cleaned file")),
                );
            }

            let _ = fs::remove_file(&old_path);
        }
    } else if dest.exists() {
        let old_path = match make_sibling_temp_path(&dest, "old") {
            Ok(p) => p,
            Err(e) => {
                let _ = fs::remove_file(&temp);
                return (dest, FileOutcome::Failed(e));
            }
        };
        let _ = fs::remove_file(&old_path);
        if let Err(e) = fs::rename(&dest, &old_path) {
            let _ = fs::remove_file(&temp);
            return (
                dest,
                FileOutcome::Failed(format_rename_error(&e, "Failed to overwrite destination")),
            );
        }
        if let Err(e) = fs::rename(&temp, &dest) {
            let _ = fs::rename(&old_path, &dest);
            let _ = fs::remove_file(&temp);
            return (
                dest,
                FileOutcome::Failed(format_rename_error(&e, "Failed to write destination")),
            );
        }
        let _ = fs::remove_file(&old_path);
    } else if let Err(e) = fs::rename(&temp, &dest) {
        let _ = fs::remove_file(&temp);
        return (
            dest,
            FileOutcome::Failed(format_rename_error(&e, "Failed to write destination")),
        );
    }

    let bytes_saved = stats.bytes_before as i64 - stats.bytes_after as i64;
    (dest, FileOutcome::Cleaned { bytes_saved })
}

/// Runs a batch cleaning job across `entries` with cancellation & progress reporting.
pub fn run_batch<F>(
    entries: &[InputEntry],
    config: &AppConfig,
    ffmpeg_path: Option<&Path>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> BatchSummary
where
    F: FnMut(ProgressUpdate),
{
    let mut summary = BatchSummary {
        total_files: entries.len(),
        ..Default::default()
    };

    if config.output_mode == OutputMode::TargetFolder {
        summary.open_folder_target = config.target_folder.clone();
    }

    for (idx, entry) in entries.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let name = entry
            .source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();

        on_progress(ProgressUpdate {
            current_index: idx + 1,
            total: entries.len(),
            current_name: name.clone(),
        });

        let (dest, outcome) = process_single_file(entry, config, ffmpeg_path);
        if summary.open_folder_target.is_none() {
            summary.open_folder_target = dest.parent().map(Path::to_path_buf);
        }

        match outcome {
            FileOutcome::Cleaned { bytes_saved } => {
                summary.cleaned_count += 1;
                summary.total_bytes_saved += bytes_saved;
            }
            FileOutcome::SkippedClean => {
                summary.skipped_count += 1;
            }
            FileOutcome::CopiedClean => {
                summary.copied_count += 1;
            }
            FileOutcome::Failed(err) => {
                summary.failed.push((name, err));
            }
        }
    }

    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::mp4::C2PA_UUID;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mediacleaner_batch_{label}_{nanos}"));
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

    fn build_sample_mp4(with_c2pa: bool) -> Vec<u8> {
        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isom");
        let c2pa = if with_c2pa {
            let mut p = Vec::new();
            p.extend_from_slice(&C2PA_UUID);
            p.extend_from_slice(b"c2pa_manifest");
            make_box(b"uuid", &p)
        } else {
            Vec::new()
        };
        let chunk_off = (ftyp.len() + c2pa.len() + 8) as u32;
        let mdat = make_box(b"mdat", b"MEDIA_BYTES");
        let mut stco_payload = vec![0u8; 4];
        stco_payload.extend_from_slice(&1u32.to_be_bytes());
        stco_payload.extend_from_slice(&chunk_off.to_be_bytes());
        let stco = make_box(b"stco", &stco_payload);
        let stbl = make_box(b"stbl", &stco);
        let minf = make_box(b"minf", &stbl);
        let mdia = make_box(b"mdia", &minf);
        let trak = make_box(b"trak", &mdia);
        let moov = make_box(b"moov", &trak);

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&c2pa);
        out.extend_from_slice(&mdat);
        out.extend_from_slice(&moov);
        out
    }

    #[test]
    fn recursive_scan_skips_backup_and_cleaned_and_respects_clean_files() {
        let dir = temp_dir("scan_and_replace");
        let ai_clip = dir.join("ai_clip.mp4");
        let clean_clip = dir.join("clean_clip.mp4");
        let backup_dir = dir.join("_backup");
        let cleaned_dir = dir.join("cleaned");
        fs::create_dir_all(&backup_dir).unwrap();
        fs::create_dir_all(&cleaned_dir).unwrap();

        let dirty_bytes = build_sample_mp4(true);
        let clean_bytes = build_sample_mp4(false);

        fs::write(&ai_clip, &dirty_bytes).unwrap();
        fs::write(&clean_clip, &clean_bytes).unwrap();
        fs::write(backup_dir.join("ignored.mp4"), &dirty_bytes).unwrap();
        fs::write(cleaned_dir.join("ignored2.mp4"), &dirty_bytes).unwrap();

        let cfg = AppConfig::default(); // ReplaceInPlace + keep_backup = true
        let entries = collect_input_files(&[dir.clone()], &cfg);
        assert_eq!(entries.len(), 2);

        let cancel = AtomicBool::new(false);
        let summary = run_batch(&entries, &cfg, None, &cancel, |_| {});
        assert_eq!(summary.cleaned_count, 1);
        assert_eq!(summary.skipped_count, 1);
        assert!(summary.failed.is_empty());

        // Original dirty file backed up untouched in _backup
        assert_eq!(fs::read(backup_dir.join("ai_clip.mp4")).unwrap(), dirty_bytes);
        // Clean file was skipped, so NOT placed in _backup
        assert!(!backup_dir.join("clean_clip.mp4").exists());
        // Replaced ai_clip has no C2PA UUID
        assert!(!fs::read(&ai_clip)
            .unwrap()
            .windows(16)
            .any(|w| w == C2PA_UUID));

        // Running Replace a second time skips both and doesn't overwrite _backup
        let summary2 = run_batch(&entries, &cfg, None, &cancel, |_| {});
        assert_eq!(summary2.cleaned_count, 0);
        assert_eq!(summary2.skipped_count, 2);

        // Subfolder mode copies already-clean files as-is
        let mut sub_cfg = AppConfig::default();
        sub_cfg.output_mode = OutputMode::Subfolder;
        sub_cfg.subfolder_name = "out_sub".to_string();
        let sub_summary = run_batch(&entries, &sub_cfg, None, &cancel, |_| {});
        assert_eq!(sub_summary.copied_count, 2);
        assert!(dir.join("out_sub").join("ai_clip.mp4").is_file());
        assert!(dir.join("out_sub").join("clean_clip.mp4").is_file());

        let _ = fs::remove_dir_all(dir);
    }
}
