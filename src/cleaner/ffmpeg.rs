use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::cleaner::CleanStats;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Detects `ffmpeg.exe` (or `ffmpeg`) next to the executable first, then on `PATH`.
pub fn detect_ffmpeg() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

    if let Ok(current) = env::current_exe() {
        if let Some(dir) = current.parent() {
            let local = dir.join(exe_name);
            if local.is_file() {
                return Some(local);
            }
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Cleans a video file using FFmpeg (`-c copy` remux or `libx264` re-encode).
///
/// The destination path must preserve the target media extension so FFmpeg selects
/// the right container muxer.
pub fn clean_with_ffmpeg(
    ffmpeg_path: &Path,
    src: &Path,
    dst: &Path,
    reencode: bool,
) -> Result<CleanStats, String> {
    let bytes_before = std::fs::metadata(src)
        .map_err(|e| format!("Failed to stat source file: {e}"))?
        .len();

    let mut cmd = Command::new(ffmpeg_path);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(src)
        .arg("-map")
        .arg("0:v")
        .arg("-map")
        .arg("0:a?")
        .arg("-map_metadata")
        .arg("-1")
        .arg("-map_metadata:s")
        .arg("-1")
        .arg("-map_chapters")
        .arg("-1");

    if reencode {
        cmd.arg("-c:v")
            .arg("libx264")
            .arg("-crf")
            .arg("16")
            .arg("-pix_fmt")
            .arg("yuv420p")
            .arg("-c:a")
            .arg("aac")
            .arg("-b:a")
            .arg("192k");
    } else {
        cmd.arg("-c").arg("copy");
    }

    cmd.arg(dst);

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to run FFmpeg: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("FFmpeg exited with status {}", output.status)
        } else {
            format!("FFmpeg error: {stderr}")
        };
        return Err(msg);
    }

    let bytes_after = std::fs::metadata(dst)
        .map_err(|e| format!("Failed to stat FFmpeg output: {e}"))?
        .len();

    Ok(CleanStats {
        bytes_before,
        bytes_after,
    })
}
