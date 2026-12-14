# MediaCleaner

Lightweight, single-file portable Windows desktop app (`~3 MB`, zero external dependencies) that strips **C2PA Content Credentials** and AI/encoder metadata from videos and images—solving the Adobe Premiere Pro / After Effects / Media Encoder **"Validating ingredients"** export hang.

## Features
- **Drag & Drop Batch Cleaning:** Drop multiple files or folders onto the window (or directly onto `MediaCleaner.exe`), or click to browse.
- **Pure-Rust Lossless Engine (Default):**
  - **MP4 / MOV / M4V:** Streaming 1 MB chunk I/O; removes C2PA JUMBF `uuid` boxes, XMP `uuid` boxes, and `udta`/`meta` tags while recomputing `stco`/`co64` offsets (including faststart layouts) and safely neutralizing boxes in fragmented MP4s.
  - **PNG / JPEG / WebP:** Strips C2PA (`caBX`, `APP11` JUMBF, `C2PA`/`JUMB`) and optional EXIF/XMP/text chunks while preserving ICC color profiles.
- **Flexible Output Modes:**
  - **Replace Originals** *(default)* with optional `_backup\` safety folder
  - **Subfolder** (customizable name, default `cleaned\`)
  - **Target Folder** (export to any selected folder)
- **Optional FFmpeg Backend:** Automatically detects `ffmpeg.exe` on `PATH` or next to `MediaCleaner.exe` for FFmpeg Remux (`-c copy`) or Re-encode (`libx264 -crf 16`) and extra formats (`.mkv`, `.webm`, `.avi`, `.mts`, `.m2ts`).
- **Minimalist Floating UI:** Always-on-Top pin toggle, in-place Settings view, and automatic persistence in `%APPDATA%\MediaCleaner\config.ini`.

## Building from Source

```powershell
cargo test
cargo build --release
```

The standalone executable is output to `target\release\MediaCleaner.exe`.
