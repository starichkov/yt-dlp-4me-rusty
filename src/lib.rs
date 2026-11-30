//! Markdown queue management and media verification for `yt-dlp` workflows.
//!
//! The crate models a queue as ordered lines tagged with [`Section`] values.
//! Queue operations preserve unrelated Markdown text while moving, cleaning,
//! and processing the first HTTP(S) link found on each applicable line. Media
//! helpers separately classify files with `ffprobe`/`ffmpeg` and can validate
//! stream-copy repairs before replacing the original file.
//!
//! Use [`parse_markdown`] or [`parse_text`] for compatibility-oriented parsing,
//! or their `try_` variants when read errors must be handled explicitly. The
//! higher-level [`process_queue`] function delegates downloads to an external
//! `yt-dlp` executable supplied by the caller.

use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

mod file;
mod media;
mod media_rules;
mod notification;

pub use file::{
    MarkdownFile, QueueFile, TextFile, extract_link, parse_markdown, parse_text,
    try_parse_markdown, try_parse_text,
};
use file::{is_header, links_in_section, write_lines};
pub use media::{
    MediaIssue, MediaStatus, RepairStatus, RepairStrategy, check_video, check_video_with_tools,
    check_videos, check_videos_with_tools, classify_media, repair_video, repair_video_with_status,
    repair_video_with_tools,
};
pub use notification::{DownloadNotifier, NativeNotifier, NotificationService};

/// Name of the section containing successfully downloaded links.
pub const DOWNLOADED: &str = "Downloaded";
/// Name of the section containing links whose downloads failed.
pub const FAILED: &str = "Failed";
/// Name of the section containing links waiting to be downloaded.
pub const PENDING: &str = "Not downloaded yet";
/// Name of the section containing links whose media must be downloaded again.
pub const REDOWNLOAD: &str = "Needs redownload";
/// Explicit yt-dlp selector for the best separate video and audio streams.
pub const DEFAULT_FORMAT: &str = "bv+ba/b";

/// A logical section in the Markdown queue.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Section {
    /// Links that have been downloaded successfully.
    Downloaded,
    /// Links whose most recent download attempt failed.
    Failed,
    /// Links waiting for their first download attempt.
    Pending,
    /// Links whose downloaded media should be downloaded again.
    Redownload,
    /// Content outside a recognized queue section.
    Other,
}

impl Section {
    /// Returns the canonical queue heading for a recognized section.
    ///
    /// [`Section::Other`] has no heading because it represents content that
    /// is outside the queue's managed sections.
    fn name(self) -> Option<&'static str> {
        match self {
            Self::Downloaded => Some(DOWNLOADED),
            Self::Failed => Some(FAILED),
            Self::Pending => Some(PENDING),
            Self::Redownload => Some(REDOWNLOAD),
            Self::Other => None,
        }
    }

    /// Returns the Markdown heading used to create this section.
    ///
    /// The generated heading deliberately uses level two, which is the
    /// canonical level used when a missing section must be appended.
    fn header(self) -> Option<String> {
        self.name().map(|name| format!("## {name}"))
    }
}

/// The operation to perform on the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Download links from the pending section.
    Download,
    /// Verify links already marked as downloaded.
    Verify,
    /// Retry links from the failed section.
    Retry,
    /// Re-download links from the needs-redownload section.
    Redownload,
}

/// Expands a leading `~` using the current user's home directory.
pub fn expand_path(value: &str) -> PathBuf {
    if value == "~" {
        return dirs_home();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        let mut home = dirs_home();
        home.push(rest);
        home
    } else {
        PathBuf::from(value)
    }
}

/// Normalizes a borrowed path for filesystem access without changing ordinary paths.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    if path == Path::new("~") || path.starts_with("~/") {
        expand_path(path.to_string_lossy().as_ref())
    } else {
        path.to_path_buf()
    }
}

/// Returns the current user's home directory, or an empty path if `HOME` is unset.
fn dirs_home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// Moves the first matching link from `source` to `target` in a Markdown queue.
///
/// A link is matched by the first HTTP(S) URL on its line. The source line is
/// removed exactly once, and the target heading is created at the end when it
/// does not already exist. Non-link lines and unrelated sections remain in
/// their original order.
///
/// # Errors
///
/// Returns an error when the queue cannot be read or rewritten.
pub fn move_link_to_section(
    path: impl AsRef<Path>,
    link: &str,
    target: Section,
    source: Section,
) -> std::io::Result<()> {
    let path = normalize_path(path.as_ref());
    let mut map = MarkdownFile::read(&path)?.lines().to_vec();
    move_link_in_lines(&mut map, link, target, source);
    write_lines(&path, map)
}

/// Applies the in-memory counterpart of [`move_link_to_section`].
fn move_link_in_lines(
    map: &mut Vec<(Section, String)>,
    link: &str,
    target: Section,
    source: Section,
) {
    let Some(found) = map
        .iter()
        .position(|(s, l)| *s == source && extract_link(l).as_deref() == Some(link))
    else {
        return;
    };
    let moving = map.remove(found);
    let Some(target_header) = target.header() else {
        return;
    };
    if let Some(header) = map
        .iter()
        .position(|(s, l)| *s == target && is_header(l, target))
    {
        let mut insert = header + 1;
        while insert < map.len() && map[insert].0 == target {
            if !map[insert].1.trim().is_empty() {
                insert += 1;
            } else {
                break;
            }
        }
        map.insert(insert, (target, moving.1));
    } else {
        if map.last().is_some_and(|(_, l)| !l.trim().is_empty()) {
            map.push((Section::Other, "\n".into()));
        }
        map.push((target, format!("{target_header}\n")));
        map.push((target, moving.1));
    }
}

/// Removes duplicate links from a Markdown queue.
///
/// Priority is `Redownload`, `Downloaded`, `Failed`, then `Pending`; the first
/// occurrence in that priority order is kept. Lines without a recognized URL
/// are never removed. This is intentionally a two-pass policy: the higher
/// priority sets are collected before the original line order is traversed.
///
/// # Errors
///
/// Returns an error when the queue cannot be read or rewritten.
pub fn cleanup_markdown(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = normalize_path(path.as_ref());
    let map = MarkdownFile::read(&path)?.lines().to_vec();
    if map.is_empty() {
        return Ok(());
    }
    let redownload = links_in_section(&map, Section::Redownload);
    let downloaded = links_in_section(&map, Section::Downloaded);
    let failed = links_in_section(&map, Section::Failed);
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut removed_links = Vec::new();
    for (section, line) in map {
        let Some(link) = extract_link(&line) else {
            result.push((section, line));
            continue;
        };
        let duplicate = match section {
            Section::Redownload => !seen.insert(link.clone()),
            Section::Downloaded => redownload.contains(&link) || !seen.insert(link.clone()),
            Section::Failed => {
                redownload.contains(&link)
                    || downloaded.contains(&link)
                    || !seen.insert(link.clone())
            }
            Section::Pending => {
                redownload.contains(&link)
                    || downloaded.contains(&link)
                    || failed.contains(&link)
                    || !seen.insert(link.clone())
            }
            Section::Other => false,
        };
        if !duplicate {
            result.push((section, line));
        } else {
            removed_links.push(link);
        }
    }
    write_lines(&path, result)?;
    if !removed_links.is_empty() {
        println!(">>> Removed {} duplicated link(s):", removed_links.len());
        for link in &removed_links {
            println!("  [REMOVED] {link}");
        }
    }
    println!(">>> Cleanup complete.");
    Ok(())
}

/// Removes duplicate URLs from a plain-text inbox, preserving the first occurrence.
///
/// Unlike Markdown cleanup, plain-text state files have no section priority;
/// the companion state files are handled together by the queue cleanup path.
pub fn cleanup_text(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = normalize_path(path.as_ref());
    let file = TextFile::read(&path)?;
    let mut seen = HashSet::new();
    let lines = file
        .lines()
        .iter()
        .filter(|(_, line)| extract_link(line).is_none_or(|link| seen.insert(link)))
        .cloned()
        .collect();
    write_text_lines(&path, lines)
}

/// Removes duplicate URLs using the queue format selected by the file extension.
///
/// A `.txt` path uses the companion state files, while every other extension
/// is treated as Markdown. The extension check is case-insensitive.
pub fn cleanup_queue(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = normalize_path(path.as_ref());
    if is_text_path(&path) {
        cleanup_text_states(&path)
    } else {
        cleanup_markdown(&path)
    }
}

/// Runs `yt-dlp` and returns `(success, already_existed, gone_410)`.
///
/// The child process's output is streamed while it runs, allowing download
/// diagnostics to appear promptly. The executable is supplied by the caller
/// so tests and applications can select a particular installation.
pub fn download_video(link: &str, output: &Path, executable: &Path) -> (bool, bool, bool) {
    download_video_with_format_and_args(link, output, executable, None, &[])
}

/// Runs `yt-dlp` with an optional format selector.
///
/// When `format` is `Some`, its value is used as the format unless the
/// additional arguments already contain an explicit `-f` or `--format`
/// option. When it is `None`, [`DEFAULT_FORMAT`] is used unless those
/// arguments contain an explicit selector. Process-start failures and
/// non-zero exits are represented by `success == false` rather than returned
/// as an I/O error.
pub fn download_video_with_format(
    link: &str,
    output: &Path,
    executable: &Path,
    format: Option<&str>,
) -> (bool, bool, bool) {
    download_video_with_format_and_args(link, output, executable, format, &[])
}

/// Runs `yt-dlp` with arbitrary additional arguments.
///
/// The arguments are appended after the wrapper's standard arguments and any
/// optional format selector, and before the URL. Process-start failures and
/// non-zero exits are represented by `success == false` rather than returned
/// as an I/O error.
pub fn download_video_with_args(
    link: &str,
    output: &Path,
    executable: &Path,
    yt_dlp_args: &[String],
) -> (bool, bool, bool) {
    download_video_with_format_and_args(link, output, executable, None, yt_dlp_args)
}

/// Runs `yt-dlp` with an optional format selector and arbitrary extra arguments.
///
/// The extra arguments are passed unchanged after the wrapper's standard
/// arguments and any default format selector, and before the URL. An explicit
/// `-f` or `--format` in `yt_dlp_args` takes precedence over the default.
pub fn download_video_with_format_and_args(
    link: &str,
    output: &Path,
    executable: &Path,
    format: Option<&str>,
    yt_dlp_args: &[String],
) -> (bool, bool, bool) {
    let result = download_video_with_options(link, output, executable, format, yt_dlp_args, false);
    (result.0, result.1, result.2)
}

/// Runs `yt-dlp` and optionally reports the path printed after a download.
fn download_video_with_options(
    link: &str,
    output: &Path,
    executable: &Path,
    format: Option<&str>,
    yt_dlp_args: &[String],
    report_path: bool,
) -> (bool, bool, bool, Option<PathBuf>) {
    println!("\n>>> Starting download: {link}");
    let mut command = Command::new(executable);
    command.args(["--color", "always", "-P"]).arg(output);
    let format = if has_format_selector(yt_dlp_args) {
        None
    } else {
        format.or(Some(DEFAULT_FORMAT))
    };
    if let Some(format) = format {
        command.args(["-f", format]);
    }
    if report_path {
        command.args([
            "--print",
            "after_move:__yt_dlp_4me_filepath__%(filepath)s",
            "--no-quiet",
            "--progress",
        ]);
    }
    command.args(yt_dlp_args);
    command
        .arg(link)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = (0..3)
        .find_map(|attempt| match command.spawn() {
            Ok(child) => Some(Ok(child)),
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 2 => {
                thread::sleep(Duration::from_millis(1));
                None
            }
            Err(error) => Some(Err(error)),
        })
        .expect("spawn attempt sequence is non-empty");
    let child = child;
    let Ok(mut child) = child else {
        return (false, false, false, None);
    };
    let stdout_thread = child
        .stdout
        .take()
        .map(|stdout| thread::spawn(move || stream_output(stdout, false)));
    let stderr_thread = child
        .stderr
        .take()
        .map(|stderr| thread::spawn(move || stream_output(stderr, true)));
    let stdout_result = stdout_thread
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    let stderr_result = stderr_thread
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    (
        child.wait().map(|s| s.success()).unwrap_or(false),
        stdout_result.already || stderr_result.already,
        stdout_result.gone || stderr_result.gone,
        stdout_result.path.or(stderr_result.path),
    )
}

/// Streams one child-process pipe and detects download status phrases.
///
/// Only a short trailing window is retained, so a phrase split across reads
/// can still be recognized without buffering an unbounded process output.
fn stream_output<R: Read>(mut reader: R, is_stderr: bool) -> StreamOutput {
    const PATH_MARKER: &str = "__yt_dlp_4me_filepath__";

    let mut buffer = [0; 4096];
    let mut trailing = String::new();
    let mut line = String::new();
    let mut already = false;
    let mut gone = false;
    let mut path = None;
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let text = String::from_utf8_lossy(&buffer[..count]);
        if is_stderr {
            eprint!("{text}");
            let _ = std::io::stderr().flush();
        } else {
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
        trailing.push_str(&text);
        already |= is_already_downloaded(&trailing);
        gone |= is_gone(&trailing);
        line.push_str(&text);
        while let Some(end) = line.find('\n') {
            let current = line[..end].trim_end_matches('\r');
            if let Some(value) = current.strip_prefix(PATH_MARKER) {
                let value = value.trim();
                if !value.is_empty() {
                    path = Some(PathBuf::from(value));
                }
            }
            line.drain(..=end);
        }
        let keep = 32;
        if trailing.len() > keep {
            let start = trailing.len() - keep;
            trailing.drain(..start);
        }
    }
    if let Some(value) = line.strip_prefix(PATH_MARKER).map(str::trim)
        && !value.is_empty()
    {
        path = Some(PathBuf::from(value));
    }
    StreamOutput {
        already: already || is_already_downloaded(&trailing),
        gone: gone || is_gone(&trailing),
        path,
    }
}

#[derive(Default)]
struct StreamOutput {
    already: bool,
    gone: bool,
    path: Option<PathBuf>,
}

/// Detects the standard `yt-dlp` message for an existing output file.
fn is_already_downloaded(line: &str) -> bool {
    line.contains("has already been downloaded")
}

/// Detects HTTP 410 wording used by downloaders for permanently gone media.
fn is_gone(line: &str) -> bool {
    line.contains("HTTP Error 410") || line.contains("410 Gone")
}

/// Detects the yt-dlp options that select a format explicitly.
fn has_format_selector(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "-f"
            || arg == "--format"
            || arg.starts_with("--format=")
            || (arg.starts_with("-f") && arg.len() > 2)
    })
}

/// Processes links in the section selected by `mode` until no links remain.
///
/// Returns `(downloaded, failed, skipped)`. Successful downloads move to
/// `Downloaded` except in verification mode; failures move to `Failed`.
/// Duplicate links are processed once per invocation.
///
/// # Errors
///
/// Returns an error when queue state cannot be read or updated. Downloader
/// failures are reported in the returned `failed` list instead.
pub fn process_queue(
    file: &Path,
    output: &Path,
    mode: Mode,
    executable: &Path,
) -> std::io::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    process_queue_with_args_and_notifier(file, output, mode, executable, &[], None)
}

/// Processes queue links while passing additional arguments to `yt-dlp`.
///
/// This is equivalent to [`process_queue`] but forwards `yt_dlp_args` to each
/// downloader invocation unchanged.
pub fn process_queue_with_args(
    file: &Path,
    output: &Path,
    mode: Mode,
    executable: &Path,
    yt_dlp_args: &[String],
) -> std::io::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    process_queue_with_args_and_notifier(file, output, mode, executable, yt_dlp_args, None)
}

/// Processes queue links and notifies a caller after each download attempt.
///
/// The notifier is optional so applications can reuse the queue processor
/// without requiring a desktop notification service. Existing files detected
/// by `yt-dlp` do not trigger a notification, while failed attempts notify
/// with the source link. Verification failures use the notifier's
/// verification callback with the downloaded file name.
pub fn process_queue_with_notifier(
    file: &Path,
    output: &Path,
    mode: Mode,
    executable: &Path,
    notifier: Option<&dyn DownloadNotifier>,
) -> std::io::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    process_queue_with_args_and_notifier(file, output, mode, executable, &[], notifier)
}

/// Processes queue links while passing downloader arguments and an optional
/// download notifier.
pub fn process_queue_with_args_and_notifier(
    file: &Path,
    output: &Path,
    mode: Mode,
    executable: &Path,
    yt_dlp_args: &[String],
    notifier: Option<&dyn DownloadNotifier>,
) -> std::io::Result<(Vec<String>, Vec<String>, Vec<String>)> {
    let file = normalize_path(file);
    let source_file = queue_path_for_mode(&file, mode);
    let source = match mode {
        Mode::Download => Section::Pending,
        Mode::Verify => Section::Downloaded,
        Mode::Retry => Section::Failed,
        Mode::Redownload => Section::Redownload,
    };
    if is_text_path(&file) && !source_file.exists() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let map = if is_text_path(&file) {
        read_queue(&source_file)?
            .lines()
            .iter()
            .map(|(_, line)| (source, line.clone()))
            .collect()
    } else {
        read_queue(&source_file)?.lines().to_vec()
    };
    let links = map
        .iter()
        .filter(|(section, _)| *section == source)
        .filter_map(|(_, line)| extract_link(line))
        .collect::<Vec<_>>();
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    let mut skipped = Vec::new();
    let mut processed = HashSet::new();
    for link in links {
        if !processed.insert(link.clone()) {
            continue;
        }
        let (success, existing, _gone, downloaded_path) = download_video_with_options(
            &link,
            output,
            executable,
            None,
            yt_dlp_args,
            notifier.is_some(),
        );
        if success {
            if existing {
                skipped.push(link.clone());
            } else {
                ok.push(link.clone());
            }
            if mode != Mode::Verify {
                apply_queue_moves(&file, source, &[(link.clone(), Section::Downloaded)])?;
            }
            if !existing && let Some(notifier) = notifier {
                let file_name = downloaded_path
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| file_name_from_link(&link));
                notifier.notify_downloaded(&file_name);
            }
        } else {
            bad.push(link.clone());
            apply_queue_moves(&file, source, &[(link.clone(), Section::Failed)])?;
            if let Some(notifier) = notifier {
                if mode == Mode::Verify {
                    let file_name = downloaded_path
                        .as_deref()
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| file_name_from_link(&link));
                    notifier.notify_verification_failed(&file_name);
                } else {
                    notifier.notify_failed(&link);
                }
            }
        }
    }
    Ok((ok, bad, skipped))
}

/// Uses the final URL path segment when yt-dlp did not report an output path.
fn file_name_from_link(link: &str) -> String {
    let path = link.split(['?', '#']).next().unwrap_or(link);
    path.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("download")
        .to_owned()
}

/// Applies queue moves to either Markdown sections or text state files.
///
/// Text queues use sibling files such as `queue.done.txt` and
/// `queue.failed.txt`; Markdown queues keep all states in one file.
fn apply_queue_moves(
    path: &Path,
    source: Section,
    moves: &[(String, Section)],
) -> std::io::Result<()> {
    if moves.is_empty() {
        return Ok(());
    }
    if is_text_path(path) {
        let source_path = queue_path_for_mode(
            path,
            match source {
                Section::Pending => Mode::Download,
                Section::Failed => Mode::Retry,
                Section::Downloaded => Mode::Verify,
                Section::Redownload => Mode::Redownload,
                Section::Other => return Ok(()),
            },
        );
        let source_file = TextFile::read(&source_path)?;
        let mut source_lines = source_file.lines().to_vec();
        let mut target_lines = HashMap::new();
        for (link, target) in moves {
            let Some(index) = source_lines
                .iter()
                .position(|(_, line)| extract_link(line).as_deref() == Some(link))
            else {
                continue;
            };
            let moving = source_lines.remove(index);
            target_lines
                .entry(*target)
                .or_insert_with(Vec::new)
                .push(moving);
        }
        write_text_lines(&source_path, source_lines)?;
        for (target, mut lines) in target_lines {
            let target_path = match target {
                Section::Downloaded => text_state_path(path, "done"),
                Section::Failed => text_state_path(path, "failed"),
                Section::Redownload => text_state_path(path, "redownload"),
                Section::Pending | Section::Other => continue,
            };
            if target_path.exists() {
                lines.splice(0..0, TextFile::read(&target_path)?.lines().iter().cloned());
            }
            write_text_lines(&target_path, lines)?;
        }
        Ok(())
    } else {
        let path = normalize_path(path);
        let mut lines = MarkdownFile::read(&path)?.lines().to_vec();
        for (link, target) in moves {
            move_link_in_lines(&mut lines, link, *target, source);
        }
        write_lines(&path, lines)
    }
}

/// Reports whether a path uses the plain-text queue format.
fn is_text_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
}

/// Derives a sibling text-queue path for a state such as `done` or `failed`.
fn text_state_path(path: &Path, state: &str) -> PathBuf {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("txt");
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("queue");
    path.with_file_name(format!("{stem}.{state}.{extension}"))
}

/// Selects the input file containing the links for a processing mode.
fn queue_path_for_mode(path: &Path, mode: Mode) -> PathBuf {
    if !is_text_path(path) {
        return path.to_path_buf();
    }
    match mode {
        Mode::Download => path.to_path_buf(),
        Mode::Retry => text_state_path(path, "failed"),
        Mode::Verify => text_state_path(path, "done"),
        Mode::Redownload => text_state_path(path, "redownload"),
    }
}

/// Deduplicates text queue state files from highest to lowest priority.
fn cleanup_text_states(path: &Path) -> std::io::Result<()> {
    let paths = [
        text_state_path(path, "redownload"),
        text_state_path(path, "done"),
        text_state_path(path, "failed"),
        path.to_path_buf(),
    ];
    let mut seen = HashSet::new();
    for state_path in paths {
        if !state_path.exists() {
            continue;
        }
        let file = TextFile::read(&state_path)?;
        let lines = file
            .lines()
            .iter()
            .filter(|(_, line)| extract_link(line).is_none_or(|link| seen.insert(link)))
            .cloned()
            .collect();
        write_text_lines(&state_path, lines)?;
    }
    Ok(())
}

/// Reads either Markdown or text input behind the [`QueueFile`] trait object.
fn read_queue(path: &Path) -> std::io::Result<Box<dyn QueueFile>> {
    if is_text_path(path) {
        Ok(Box::new(TextFile::read(path)?))
    } else {
        Ok(Box::new(MarkdownFile::read(path)?))
    }
}

/// Writes parsed lines using the plain-text queue serializer.
fn write_text_lines(path: &Path, lines: Vec<(Section, String)>) -> std::io::Result<()> {
    TextFile::from_lines(lines).write(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(suffix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "yt-dlp-4me-lib-{}-{suffix}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn text_moves_ignore_unrecognized_source_sections() {
        let path = temp_path("other-source.txt");
        let moves = [("https://example.com/video".to_owned(), Section::Downloaded)];

        assert!(apply_queue_moves(&path, Section::Other, &moves).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn empty_queue_moves_are_ignored() {
        let path = temp_path("empty-moves.txt");

        assert!(apply_queue_moves(&path, Section::Pending, &[]).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn text_moves_skip_links_missing_from_the_source() {
        let path = temp_path("missing-link.txt");
        fs::write(&path, "unrelated line\n").unwrap();
        let moves = [(
            "https://example.com/missing".to_owned(),
            Section::Downloaded,
        )];

        apply_queue_moves(&path, Section::Pending, &moves).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "unrelated line\n");
        assert!(!text_state_path(&path, "done").exists());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn text_moves_write_redownload_and_ignore_non_state_targets() {
        for target in [Section::Redownload, Section::Pending, Section::Other] {
            let path = temp_path("target.txt");
            fs::write(&path, "https://example.com/video\n").unwrap();
            let moves = [("https://example.com/video".to_owned(), target)];

            apply_queue_moves(&path, Section::Pending, &moves).unwrap();

            assert!(
                !fs::read_to_string(&path)
                    .unwrap()
                    .contains("https://example.com/video")
            );
            let redownload = text_state_path(&path, "redownload");
            assert_eq!(redownload.exists(), target == Section::Redownload);
            if redownload.exists() {
                let _ = fs::remove_file(redownload);
            }
            let _ = fs::remove_file(path);
        }
    }
}
