#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use std::env;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use clean_me::cleaner::ffmpeg::detect_ffmpeg;
use clean_me::cleaner::{collect_input_files, run_batch};
use clean_me::config::{AppConfig, Engine, MetadataScope, OutputMode};

fn main() -> eframe::Result<()> {
    let raw_args: Vec<String> = env::args().skip(1).collect();

    if raw_args.iter().any(|a| a == "--batch-cli") {
        let code = run_batch_cli(&raw_args);
        std::process::exit(code);
    }

    let start_in_settings = raw_args.iter().any(|a| a == "--settings");

    let config = AppConfig::load();
    let initial_paths: Vec<PathBuf> = env::args_os()
        .skip(1)
        .filter(|a| a != "--settings")
        .map(PathBuf::from)
        .collect();

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("MediaCleaner")
        .with_inner_size([380.0, 280.0])
        .with_min_inner_size([360.0, 264.0]);
    if config.always_on_top {
        viewport = viewport.with_always_on_top();
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "MediaCleaner",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(app::MediaCleanerApp::new(
                cc,
                config,
                initial_paths,
                start_in_settings,
            )))
        }),
    )
}

fn run_batch_cli(args: &[String]) -> i32 {
    let mut cfg = AppConfig::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut i = 0usize;

    while i < args.len() {
        match args[i].as_str() {
            "--batch-cli" => {}
            "--c2pa-only" => cfg.metadata_scope = MetadataScope::C2paOnly,
            "--no-backup" => cfg.keep_backup = false,
            "--mode" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.output_mode = match v.as_str() {
                        "replace" => OutputMode::ReplaceInPlace,
                        "subfolder" => OutputMode::Subfolder,
                        "target" => OutputMode::TargetFolder,
                        other => {
                            eprintln!("Unknown mode: {other}");
                            return 1;
                        }
                    };
                }
            }
            "--out" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.target_folder = Some(PathBuf::from(v));
                }
            }
            "--subfolder" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.subfolder_name = v.clone();
                }
            }
            "--engine" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cfg.engine = match v.as_str() {
                        "native" => Engine::Native,
                        "remux" => Engine::FfmpegRemux,
                        "reencode" => Engine::FfmpegReencode,
                        other => {
                            eprintln!("Unknown engine: {other}");
                            return 1;
                        }
                    };
                }
            }
            other => paths.push(PathBuf::from(other)),
        }
        i += 1;
    }

    let entries = collect_input_files(&paths, &cfg);
    if entries.is_empty() {
        eprintln!("No supported input files found");
        return 1;
    }

    let ff = detect_ffmpeg();
    let cancel = AtomicBool::new(false);
    let summary = run_batch(&entries, &cfg, ff.as_deref(), &cancel, |_| {});

    println!(
        "total={} cleaned={} copied={} skipped={} failed={} bytes_saved={}",
        summary.total_files,
        summary.cleaned_count,
        summary.copied_count,
        summary.skipped_count,
        summary.failed.len(),
        summary.total_bytes_saved
    );
    for (name, err) in &summary.failed {
        eprintln!("FAILED {name}: {err}");
    }

    if summary.failed.is_empty() {
        0
    } else {
        1
    }
}
