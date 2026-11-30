//! Media integrity checks, repair attempts, and external-tool integration.
//!
//! This module keeps process execution separate from diagnostic classification:
//! [`check_video_with_tools`] collects `ffprobe`/`ffmpeg` results, while the
//! rule-based classifier turns those results into a [`MediaStatus`]. Repairs
//! are validated before the original file is replaced.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::media_rules::{
    classify_media as classify_media_result, diagnostics_are_valid_after_repair,
};

/// The result of checking a media file with `ffprobe` and `ffmpeg`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaStatus {
    /// The file has a recognized container and decoded without errors.
    Ok,
    /// The file can be repaired using the indicated strategy.
    NeedsRepair(MediaIssue),
    /// The file contains corruption that remuxing cannot repair.
    Unrepairable(MediaIssue),
}

/// The strategy selected for a detected media issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairStrategy {
    /// Remux the existing streams without re-encoding.
    StreamCopy,
    /// Download the source again instead of attempting a media repair.
    Redownload,
}

/// A classified media issue and the strategy selected to handle it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaIssue {
    reason: String,
    strategy: RepairStrategy,
}

impl MediaIssue {
    /// Creates a media issue from a human-readable reason and handling strategy.
    ///
    /// The reason is owned so a status can outlive the diagnostic buffer that
    /// produced it. `strategy` records policy separately from the text shown
    /// to the user.
    pub fn new(reason: impl Into<String>, strategy: RepairStrategy) -> Self {
        Self {
            reason: reason.into(),
            strategy,
        }
    }

    /// Borrows the human-readable explanation for this issue.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Returns the selected handling strategy without consuming the issue.
    pub fn strategy(&self) -> RepairStrategy {
        self.strategy
    }
}

/// The result of attempting to repair a media file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepairStatus {
    /// The temporary repaired file replaced the original.
    Repaired,
    /// The file was not changed because its corruption is not repairable.
    Unrepairable(String),
    /// Repair was attempted but `ffmpeg` did not produce a valid output.
    Failed(String),
}

const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "mkv", "ts", "webm", "mov", "avi"];
static REPAIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Checks one media file using the default `ffprobe` and `ffmpeg` executables.
///
/// This convenience wrapper delegates to [`check_video_with_tools`], making
/// the tool paths explicit in one place for callers that need reproducible
/// or test-specific executables.
pub fn check_video(path: impl AsRef<Path>) -> std::io::Result<MediaStatus> {
    check_video_with_tools(path, Path::new("ffprobe"), Path::new("ffmpeg"))
}

/// Checks one media file using explicitly selected media tools.
///
/// `ffprobe` identifies the container and `ffmpeg` decodes the file to a null
/// output. Their exit statuses and diagnostics are passed to the pure
/// classifier; this function itself does not decide which issue is repairable.
///
/// # Errors
///
/// Returns an error if either executable cannot be started or its output
/// cannot be collected.
pub fn check_video_with_tools(
    path: impl AsRef<Path>,
    ffprobe: &Path,
    ffmpeg: &Path,
) -> std::io::Result<MediaStatus> {
    let path = path.as_ref();
    let probe = command_output_with_retry(
        Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=format_name",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(path),
    )?;
    let format = String::from_utf8_lossy(&probe.stdout);
    let decode = command_output_with_retry(
        Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-f", "null", "-"]),
    )?;
    let diagnostics = String::from_utf8_lossy(&decode.stderr).trim().to_owned();
    Ok(classify_media_result(
        &format,
        probe.status.success(),
        decode.status.success(),
        &diagnostics,
    ))
}

/// Classifies media tool results without running external processes.
///
/// `format` is the container name reported by `ffprobe`; the two booleans are
/// the process success flags, and `diagnostics` is `ffmpeg`'s stderr. This
/// function is useful for deterministic tests because it has no filesystem or
/// subprocess side effects.
pub fn classify_media(
    format: &str,
    probe_succeeded: bool,
    decode_succeeded: bool,
    diagnostics: &str,
) -> MediaStatus {
    classify_media_result(format, probe_succeeded, decode_succeeded, diagnostics)
}

/// Scans direct video files in a directory and checks each one with default tools.
///
/// Subdirectories are not traversed. Results are ordered by path, and files
/// with extensions outside the supported video list are ignored.
pub fn check_videos(directory: impl AsRef<Path>) -> std::io::Result<Vec<(PathBuf, MediaStatus)>> {
    check_videos_with_tools(directory, Path::new("ffprobe"), Path::new("ffmpeg"))
}

/// Scans direct video files using explicitly selected media tools.
///
/// Checks run in scoped worker threads, with at most one worker per file and
/// no threads surviving this call. A worker error aborts the aggregate result.
///
/// # Errors
///
/// Returns directory-read errors or the first tool error encountered by a
/// worker.
pub fn check_videos_with_tools(
    directory: impl AsRef<Path>,
    ffprobe: &Path,
    ffmpeg: &Path,
) -> std::io::Result<Vec<(PathBuf, MediaStatus)>> {
    let mut files = std::fs::read_dir(directory.as_ref())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| {
            path.is_file()
                && path.extension().is_some_and(|extension| {
                    VIDEO_EXTENSIONS
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                })
        })
        .collect::<Vec<_>>();
    files.sort();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(files.len());
    let chunk_size = files.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let jobs = files.chunks(chunk_size).map(|chunk| {
            scope.spawn(|| {
                chunk
                    .iter()
                    .map(|path| {
                        check_video_with_tools(path, ffprobe, ffmpeg)
                            .map(|status| (path.clone(), status))
                    })
                    .collect::<std::io::Result<Vec<_>>>()
            })
        });
        jobs.collect::<Vec<_>>()
            .into_iter()
            .map(|job| {
                job.join()
                    .map_err(|_| std::io::Error::other("media check worker panicked"))?
            })
            .collect::<std::io::Result<Vec<_>>>()
            .map(|chunks| chunks.into_iter().flatten().collect())
    })
}

/// Repairs one stream-copy-repairable media file in place using default tools.
///
/// The original is replaced only after `ffmpeg` creates a non-empty output
/// and a second probe/decode validation succeeds.
pub fn repair_video(path: impl AsRef<Path>) -> std::io::Result<RepairStatus> {
    repair_video_with_tools(path, Path::new("ffprobe"), Path::new("ffmpeg"))
}

/// Repairs one media file using explicitly selected media tools.
///
/// This first checks the file, then delegates to [`repair_video_with_status`].
/// It therefore avoids attempting a stream copy when the classifier says the
/// issue requires a redownload.
pub fn repair_video_with_tools(
    path: impl AsRef<Path>,
    ffprobe: &Path,
    ffmpeg: &Path,
) -> std::io::Result<RepairStatus> {
    let path = path.as_ref();
    let status = check_video_with_tools(path, ffprobe, ffmpeg)?;
    repair_video_with_status(path, status, ffprobe, ffmpeg)
}

/// Repairs a file using a previously collected media check result.
///
/// Only [`MediaStatus::NeedsRepair`] with [`RepairStrategy::StreamCopy`] is
/// eligible. The temporary file is kept beside the source and removed on
/// failed validation, so an unsuccessful repair does not replace the source.
///
/// # Errors
///
/// Returns filesystem or process-output errors that prevent the repair from
/// being attempted or the validated file from being renamed.
pub fn repair_video_with_status(
    path: impl AsRef<Path>,
    status: MediaStatus,
    ffprobe: &Path,
    ffmpeg: &Path,
) -> std::io::Result<RepairStatus> {
    let path = path.as_ref();
    let MediaStatus::NeedsRepair(issue) = status else {
        return Ok(match status {
            MediaStatus::Ok => RepairStatus::Failed("file does not need repair".into()),
            MediaStatus::Unrepairable(issue) => {
                RepairStatus::Unrepairable(issue.reason().to_owned())
            }
            MediaStatus::NeedsRepair(_) => unreachable!(),
        });
    };
    if issue.strategy() != RepairStrategy::StreamCopy {
        return Ok(RepairStatus::Failed(format!(
            "{} requires {:?}",
            issue.reason(),
            issue.strategy()
        )));
    }
    let reason = issue.reason();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("video");
    let temporary = path.with_file_name(format!(
        ".{}.fixed-{}-{}.{}",
        path.file_stem().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        REPAIR_COUNTER.fetch_add(1, Ordering::Relaxed),
        extension,
    ));
    let result = command_output_with_retry(
        Command::new(ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(path)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&temporary),
    )?;
    if !result.status.success() || !temporary.is_file() || std::fs::metadata(&temporary)?.len() == 0
    {
        let _ = std::fs::remove_file(&temporary);
        return Ok(RepairStatus::Failed(format!(
            "{reason}: ffmpeg repair failed"
        )));
    }
    if let Err(validation) = validate_video(&temporary, ffprobe, ffmpeg) {
        let _ = std::fs::remove_file(&temporary);
        return Ok(RepairStatus::Failed(format!(
            "{reason}: repaired output failed validation: {validation}"
        )));
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(RepairStatus::Repaired)
}

/// Validates a repaired file with both container probing and full decoding.
fn validate_video(path: &Path, ffprobe: &Path, ffmpeg: &Path) -> Result<(), String> {
    let probe = command_output_with_retry(
        Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=format_name",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(path),
    )
    .map_err(|error| error.to_string())?;
    let format = String::from_utf8_lossy(&probe.stdout).trim().to_owned();
    if !probe.status.success() || format.is_empty() {
        return Err("ffprobe could not identify a container".into());
    }
    let decode = command_output_with_retry(
        Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-f", "null", "-"]),
    )
    .map_err(|error| error.to_string())?;
    let diagnostics = String::from_utf8_lossy(&decode.stderr).trim().to_owned();
    if !decode.status.success() {
        return Err(if diagnostics.is_empty() {
            "ffmpeg decode failed".into()
        } else {
            diagnostics
        });
    }
    if !diagnostics.is_empty() && !diagnostics_are_valid_after_repair(&diagnostics) {
        return Err(diagnostics);
    }
    Ok(())
}

fn command_output_with_retry(command: &mut Command) -> std::io::Result<Output> {
    for attempt in 0..3 {
        match command.output() {
            Ok(output) => return Ok(output),
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 2 => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}
