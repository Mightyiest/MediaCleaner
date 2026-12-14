use std::env;
use std::fs;
use std::path::PathBuf;

/// Where cleaned files should be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    ReplaceInPlace,
    Subfolder,
    TargetFolder,
}

impl OutputMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::ReplaceInPlace => "replace",
            Self::Subfolder => "subfolder",
            Self::TargetFolder => "target",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "replace" => Some(Self::ReplaceInPlace),
            "subfolder" => Some(Self::Subfolder),
            "target" => Some(Self::TargetFolder),
            _ => None,
        }
    }
}

/// Which metadata categories to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataScope {
    C2paAndMetadata,
    C2paOnly,
}

impl MetadataScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::C2paAndMetadata => "c2pa_and_metadata",
            Self::C2paOnly => "c2pa_only",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "c2pa_and_metadata" => Some(Self::C2paAndMetadata),
            "c2pa_only" => Some(Self::C2paOnly),
            _ => None,
        }
    }
}

/// Processing backend used for supported files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Native,
    FfmpegRemux,
    FfmpegReencode,
}

impl Engine {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::FfmpegRemux => "ffmpeg_remux",
            Self::FfmpegReencode => "ffmpeg_reencode",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "native" => Some(Self::Native),
            "ffmpeg_remux" => Some(Self::FfmpegRemux),
            "ffmpeg_reencode" => Some(Self::FfmpegReencode),
            _ => None,
        }
    }
}

/// Persistent user preferences stored in `%APPDATA%\MediaCleaner\config.ini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub output_mode: OutputMode,
    pub keep_backup: bool,
    pub subfolder_name: String,
    pub target_folder: Option<PathBuf>,
    pub metadata_scope: MetadataScope,
    pub engine: Engine,
    pub always_on_top: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            output_mode: OutputMode::ReplaceInPlace,
            keep_backup: true,
            subfolder_name: "cleaned".to_string(),
            target_folder: None,
            metadata_scope: MetadataScope::C2paAndMetadata,
            engine: Engine::Native,
            always_on_top: false,
        }
    }
}

impl AppConfig {
    /// Returns the configuration file path under `%APPDATA%\MediaCleaner\config.ini`,
    /// falling back to the executable directory when `APPDATA` is unavailable.
    pub fn config_path() -> PathBuf {
        if let Some(appdata) = env::var_os("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join("MediaCleaner").join("config.ini");
            }
        }
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("MediaCleaner.ini");
            }
        }
        PathBuf::from("MediaCleaner.ini")
    }

    /// Loads config from disk, falling back to defaults if missing or malformed.
    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse_ini(&content)
    }

    /// Parses key=value lines into an `AppConfig`.
    pub fn parse_ini(content: &str) -> Self {
        let mut cfg = Self::default();
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "output_mode" => {
                    if let Some(mode) = OutputMode::from_str(val) {
                        cfg.output_mode = mode;
                    }
                }
                "keep_backup" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.keep_backup = b;
                    }
                }
                "subfolder_name" => {
                    let cleaned = sanitize_folder_name(val);
                    if !cleaned.is_empty() {
                        cfg.subfolder_name = cleaned;
                    }
                }
                "target_folder" => {
                    if val.is_empty() {
                        cfg.target_folder = None;
                    } else {
                        cfg.target_folder = Some(PathBuf::from(val));
                    }
                }
                "metadata_scope" => {
                    if let Some(scope) = MetadataScope::from_str(val) {
                        cfg.metadata_scope = scope;
                    }
                }
                "engine" => {
                    if let Some(engine) = Engine::from_str(val) {
                        cfg.engine = engine;
                    }
                }
                "always_on_top" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.always_on_top = b;
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// Serializes config to `%APPDATA%\MediaCleaner\config.ini`.
    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, self.to_ini());
    }

    /// Formats the config as a simple `key=value` INI string.
    pub fn to_ini(&self) -> String {
        let target = self
            .target_folder
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sub = self.sanitized_subfolder_name();
        format!(
            "output_mode={}\nkeep_backup={}\nsubfolder_name={}\ntarget_folder={}\nmetadata_scope={}\nengine={}\nalways_on_top={}\n",
            self.output_mode.as_str(),
            self.keep_backup,
            sub,
            target.replace(['\r', '\n'], ""),
            self.metadata_scope.as_str(),
            self.engine.as_str(),
            self.always_on_top
        )
    }

    /// Returns a safe non-empty subfolder name for `OutputMode::Subfolder`.
    pub fn sanitized_subfolder_name(&self) -> String {
        let s = sanitize_folder_name(&self.subfolder_name);
        if s.is_empty() {
            "cleaned".to_string()
        } else {
            s
        }
    }

    /// Returns a concise one-line status summary for the bottom bar.
    pub fn status_summary(&self) -> String {
        let mode_part = match self.output_mode {
            OutputMode::ReplaceInPlace => {
                if self.keep_backup {
                    "Replace (+backup)".to_string()
                } else {
                    "Replace (no backup)".to_string()
                }
            }
            OutputMode::Subfolder => format!("Subfolder ({}\\)", self.sanitized_subfolder_name()),
            OutputMode::TargetFolder => match &self.target_folder {
                Some(p) => {
                    let name = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    format!("Target ({name})")
                }
                None => "Target (pick folder)".to_string(),
            },
        };

        let engine_part = match self.engine {
            Engine::Native => "Native Lossless",
            Engine::FfmpegRemux => "FFmpeg Remux",
            Engine::FfmpegReencode => "FFmpeg Re-encode",
        };

        match self.metadata_scope {
            MetadataScope::C2paAndMetadata => format!("{mode_part} · {engine_part}"),
            MetadataScope::C2paOnly => format!("{mode_part} · {engine_part} · C2PA only"),
        }
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn sanitize_folder_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect::<String>()
        .trim_matches('.')
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_ini() {
        let cfg = AppConfig {
            output_mode: OutputMode::Subfolder,
            keep_backup: false,
            subfolder_name: "clean_out".to_string(),
            target_folder: Some(PathBuf::from(r"D:\Exports\Clean")),
            metadata_scope: MetadataScope::C2paOnly,
            engine: Engine::FfmpegRemux,
            always_on_top: true,
        };
        let parsed = AppConfig::parse_ini(&cfg.to_ini());
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn status_summary_matches_expected_formats() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.status_summary(), "Replace (+backup) · Native Lossless");
    }
}
