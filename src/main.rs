use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use yt_dlp_4me_rusty::{
    DownloadNotifier, MediaStatus, Mode, NativeNotifier, NotificationService, RepairStatus,
    check_videos_with_tools, cleanup_queue, expand_path, process_queue_with_args_and_notifier,
    repair_video_with_status,
};

struct Config {
    input: PathBuf,
    output: PathBuf,
    mode: Mode,
    executable: PathBuf,
    yt_dlp_args: Vec<String>,
    notify: bool,
    check_media: bool,
    repair_media: bool,
    ffprobe: PathBuf,
    ffmpeg: PathBuf,
}

/// Parses the command line, performs the requested queue/media operation, and
/// exits with the CLI contract's status code on user or filesystem errors.
fn main() {
    let args: Vec<String> = env::args().collect();
    let config = match parse_args(&args) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Error: {error}");
            print_usage(
                args.first()
                    .map(String::as_str)
                    .unwrap_or("yt-dlp-4me-rusty"),
            );
            std::process::exit(2);
        }
    };
    let Config {
        input,
        output,
        mode,
        executable,
        yt_dlp_args,
        notify,
        check_media,
        repair_media,
        ffprobe,
        ffmpeg,
    } = config;
    if !input.is_file() {
        eprintln!("Error: Input file '{}' not found.", input.display());
        std::process::exit(1);
    }
    if let Err(e) = fs::create_dir_all(&output) {
        eprintln!("Error creating output directory: {e}");
        std::process::exit(1);
    }
    if check_media || repair_media {
        if let Err(e) = process_media(&output, repair_media, &ffprobe, &ffmpeg) {
            eprintln!("Error checking media in '{}': {e}", output.display());
            std::process::exit(1);
        }
        if mode != Mode::Verify {
            return;
        }
    }
    if let Err(e) = cleanup_queue(&input) {
        eprintln!("Error reading input file '{}': {e}", args[1]);
        std::process::exit(1);
    }
    let notification_service = notify.then(|| NotificationService::new(NativeNotifier));
    let notifier = notification_service
        .as_ref()
        .map(|service| service as &dyn DownloadNotifier);
    let result = process_queue_with_args_and_notifier(
        &input,
        &output,
        mode,
        &executable,
        &yt_dlp_args,
        notifier,
    );
    if let Some(service) = notification_service {
        if service.shutdown().is_err() {
            eprintln!("Warning: notification service stopped unexpectedly");
        }
    }
    let (ok, bad, skipped) = match result {
        Ok(result) => result,
        Err(e) => {
            eprintln!("Error processing input file '{}': {e}", args[1]);
            std::process::exit(1);
        }
    };
    println!(
        "\n========================================\nDOWNLOAD SUMMARY\n========================================\nSuccessfully downloaded: {}\nAlready existed: {}\nFailed: {}\n========================================",
        ok.len(),
        skipped.len(),
        bad.len()
    );
    let _ = std::io::stdout().flush();
}

/// Converts raw process arguments into validated application configuration.
///
/// The first two positional arguments are the queue path and output directory.
/// Optional flags are parsed left-to-right, and exactly one queue mode may be
/// selected. Unrecognized arguments are forwarded to `yt-dlp`, allowing both
/// options and their values to be supplied. Paths beginning with `~/` are
/// expanded before configuration is returned.
fn parse_args(args: &[String]) -> Result<Config, String> {
    if args.len() < 3 {
        return Err("missing required arguments".into());
    }
    let mut mode = None;
    let mut executable = PathBuf::from("yt-dlp");
    let mut yt_dlp_args = Vec::new();
    let mut notify = false;
    let mut check_media = false;
    let mut repair_media = false;
    let mut ffprobe = PathBuf::from("ffprobe");
    let mut ffmpeg = PathBuf::from("ffmpeg");
    let mut index = 3;
    while index < args.len() {
        match args[index].as_str() {
            "--verify" => set_mode(&mut mode, Mode::Verify)?,
            "--retry" => set_mode(&mut mode, Mode::Retry)?,
            "--redownload" => set_mode(&mut mode, Mode::Redownload)?,
            "--notify" => notify = true,
            "--check-media" => check_media = true,
            "--repair-media" => repair_media = true,
            "--yt-dlp-path" => executable = option_path(args, &mut index, "--yt-dlp-path")?,
            "--ffprobe-path" => ffprobe = option_path(args, &mut index, "--ffprobe-path")?,
            "--ffmpeg-path" => ffmpeg = option_path(args, &mut index, "--ffmpeg-path")?,
            option if option.starts_with('-') => yt_dlp_args.push(option.to_owned()),
            value => yt_dlp_args.push(value.to_owned()),
        }
        index += 1;
    }
    Ok(Config {
        input: expand_path(&args[1]),
        output: expand_path(&args[2]),
        mode: mode.unwrap_or(Mode::Download),
        executable,
        yt_dlp_args,
        notify,
        check_media,
        repair_media,
        ffprobe,
        ffmpeg,
    })
}

/// Stores a mode unless another mutually exclusive mode was already selected.
fn set_mode(mode: &mut Option<Mode>, value: Mode) -> Result<(), String> {
    if mode.replace(value).is_some() {
        return Err("download modes cannot be combined".into());
    }
    Ok(())
}

/// Consumes the value following a path-valued option and expands it.
///
/// Incrementing `index` here lets the main parser skip the consumed value on
/// its next iteration. A missing value or a value that looks like another
/// option is rejected rather than silently interpreted as a path.
fn option_path(args: &[String], index: &mut usize, option: &str) -> Result<PathBuf, String> {
    *index += 1;
    let value = args
        .get(*index)
        .ok_or_else(|| format!("option '{option}' requires a value"))?;
    if value.starts_with('-') {
        return Err(format!("option '{option}' requires a value"));
    }
    Ok(expand_path(value))
}

/// Prints the command syntax to standard error after argument validation fails.
fn print_usage(program: &str) {
    eprintln!(
        "Usage: {program} <queue_file.md|queue_file.txt> <output_directory> [wrapper options] [yt-dlp options...]"
    );
}

/// Checks media files and optionally repairs stream-copy-repairable files.
///
/// The counters distinguish healthy, repaired, and unresolved files for the
/// human-readable summary. Tool errors are returned so the caller can report
/// one consistent CLI failure.
fn process_media(
    output: &Path,
    repair: bool,
    ffprobe: &Path,
    ffmpeg: &Path,
) -> std::io::Result<()> {
    let videos = check_videos_with_tools(output, ffprobe, ffmpeg)?;
    let mut ok = 0;
    let mut repaired = 0;
    let mut failed = 0;
    for (path, status) in videos {
        match status {
            MediaStatus::Ok => {
                ok += 1;
                println!("OK: {}", path.display());
            }
            MediaStatus::Unrepairable(issue) => {
                failed += 1;
                println!("UNREPAIRABLE: {} ({})", path.display(), issue.reason());
            }
            MediaStatus::NeedsRepair(issue) if repair => {
                match repair_video_with_status(
                    &path,
                    MediaStatus::NeedsRepair(issue.clone()),
                    ffprobe,
                    ffmpeg,
                )? {
                    RepairStatus::Repaired => {
                        repaired += 1;
                        println!("REPAIRED: {} ({})", path.display(), issue.reason());
                    }
                    RepairStatus::Unrepairable(reason) | RepairStatus::Failed(reason) => {
                        failed += 1;
                        println!("FAILED: {} ({reason})", path.display());
                    }
                }
            }
            MediaStatus::NeedsRepair(issue) => {
                failed += 1;
                println!("NEEDS REPAIR: {} ({})", path.display(), issue.reason());
            }
        }
    }
    println!("Media summary: {ok} OK, {repaired} repaired, {failed} needing attention.");
    Ok(())
}
