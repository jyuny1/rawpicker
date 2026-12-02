use std::env;
use std::path::PathBuf;
use std::process;

use rawpicker::dcp::dcp_library_root;
use rawpicker::dcp_library::import_adobe_profiles;

fn default_adobe_root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\ProgramData\Adobe\CameraRaw\CameraProfiles")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/Adobe/CameraRaw/CameraProfiles")
    } else {
        PathBuf::from("/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles")
    }
}

fn print_usage() {
    eprintln!(
        "Usage: dcp_import [--adobe <dir>] [--out <dir>] [--dry-run]\n\
         \n\
         Options:\n\
         \x20 --adobe <dir>   Adobe CameraProfiles root (default: {})\n\
         \x20 --out <dir>     Output DCP library root (default: {})\n\
         \x20 --dry-run       Inspect and report without writing files\n\
         \x20 -h, --help      Show this help message",
        default_adobe_root().display(),
        dcp_library_root().display()
    );
}

fn main() {
    let mut adobe_root = default_adobe_root();
    let mut out_root = dcp_library_root();
    let mut dry_run = false;

    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "--adobe" => {
                let Some(val) = args.next() else {
                    eprintln!("Error: --adobe requires a directory path");
                    process::exit(2);
                };
                adobe_root = PathBuf::from(val);
            }
            "--out" => {
                let Some(val) = args.next() else {
                    eprintln!("Error: --out requires a directory path");
                    process::exit(2);
                };
                out_root = PathBuf::from(val);
            }
            "--dry-run" => {
                dry_run = true;
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other => {
                eprintln!("Error: unknown argument '{other}'");
                print_usage();
                process::exit(2);
            }
        }
    }

    match import_adobe_profiles(&adobe_root, &out_root, dry_run) {
        Ok(summary) => {
            for msg in &summary.skipped_messages {
                eprintln!("{msg}");
            }
            for msg in &summary.conflict_messages {
                eprintln!("{msg}");
            }
            let mode = if dry_run { " (dry-run)" } else { "" };
            println!(
                "dcp_import{mode}: adobe='{}' -> out='{}'\n\
                 vendors: {}, models: {}, copied: {}, unchanged: {}, conflicts: {}, skipped: {}",
                adobe_root.display(),
                out_root.display(),
                summary.vendors,
                summary.models,
                summary.copied,
                summary.unchanged,
                summary.conflicts,
                summary.skipped
            );
        }
        Err(err) => {
            eprintln!("dcp_import failed: {err}");
            process::exit(1);
        }
    }
}
