#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_PATH_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_path(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn fake_downloader(success: bool) -> PathBuf {
    let path = unique_path("yt-dlp-cli-fake");
    write_executable(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\nexit {}\n",
            if success {
                "download complete"
            } else {
                "download failed"
            },
            if success { 0 } else { 1 }
        ),
    );
    path
}

fn fake_media_tools() -> (PathBuf, PathBuf) {
    let probe = unique_path("yt-dlp-cli-ffprobe");
    let ffmpeg = unique_path("yt-dlp-cli-ffmpeg");
    write_executable(&probe, "#!/bin/sh\nprintf 'mpegts\\n'\n");
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then exit 0; fi\nprintf repaired > \"${11}\"\n",
    );
    (probe, ffmpeg)
}

fn write_executable(path: &Path, contents: impl AsRef<[u8]>) {
    let temporary = path.with_file_name(format!(
        ".{}.writing-{}",
        path.file_name().unwrap().to_string_lossy(),
        TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temporary, contents).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(&temporary).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&temporary, permissions).unwrap();
    fs::rename(temporary, path).unwrap();
}

fn run_cli(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_yt-dlp-4me-rusty"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn rejects_conflicting_modes_and_malformed_wrapper_options() {
    let queue = unique_path("yt-dlp-cli-invalid-queue");
    let output = unique_path("yt-dlp-cli-invalid-output");
    fs::write(&queue, "## Not downloaded yet\n").unwrap();

    for options in [
        vec!["--verify", "--retry"],
        vec!["--yt-dlp-path"],
        vec!["--ffprobe-path"],
        vec!["--ffmpeg-path"],
        vec!["--ffprobe-path", "--bad-value"],
    ] {
        let mut args = vec![queue.as_path(), output.as_path()];
        args.extend(options.iter().map(Path::new));
        let result = run_cli(&args);
        assert_eq!(result.status.code(), Some(2));
    }

    let _ = fs::remove_file(queue);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn forwards_yt_dlp_options_and_values() {
    let queue = unique_path("yt-dlp-cli-forward-queue");
    let output = unique_path("yt-dlp-cli-forward-output");
    let arguments = unique_path("yt-dlp-cli-forward-arguments");
    let executable = unique_path("yt-dlp-cli-forward-downloader");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arguments.display()
        ),
    );
    fs::write(
        &queue,
        "## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--yt-dlp-path"),
        &executable,
        Path::new("--throttled-rate"),
        Path::new("1M"),
        Path::new("--http-chunk-size"),
        Path::new("10M"),
    ]);

    assert!(result.status.success());
    let args = fs::read_to_string(&arguments)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(&args[4..6], ["-f", "bv+ba/b"]);
    assert_eq!(
        &args[6..10],
        ["--throttled-rate", "1M", "--http-chunk-size", "10M"]
    );
    assert_eq!(
        args.last().map(String::as_str),
        Some("https://example.com/video")
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(arguments);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn media_check_can_run_without_processing_the_queue() {
    let queue = unique_path("yt-dlp-cli-media-only-queue");
    let output = unique_path("yt-dlp-cli-media-only-output");
    let video = output.join("video.mp4");
    let (ffprobe, ffmpeg) = fake_media_tools();
    fs::create_dir_all(&output).unwrap();
    fs::write(&video, "input").unwrap();
    fs::write(
        &queue,
        "## Not downloaded yet\n- https://example.com/pending\n",
    )
    .unwrap();

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--check-media"),
        Path::new("--ffprobe-path"),
        &ffprobe,
        Path::new("--ffmpeg-path"),
        &ffmpeg,
    ]);

    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("NEEDS REPAIR:"));
    assert!(
        String::from_utf8_lossy(&result.stdout)
            .contains("Media summary: 0 OK, 0 repaired, 1 needing attention.")
    );
    assert_eq!(
        fs::read_to_string(&queue).unwrap(),
        "## Not downloaded yet\n- https://example.com/pending\n"
    );

    for path in [queue, ffprobe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn repair_media_reports_each_result() {
    let queue = unique_path("yt-dlp-cli-repair-media-queue");
    let output = unique_path("yt-dlp-cli-repair-media-output");
    let ffprobe = unique_path("yt-dlp-cli-repair-media-ffprobe");
    let ffmpeg = unique_path("yt-dlp-cli-repair-media-ffmpeg");
    fs::create_dir_all(&output).unwrap();
    fs::write(&queue, "## Not downloaded yet\n").unwrap();
    for name in ["ok.mp4", "repair.mp4", "unrepairable.mp4", "failed.mp4"] {
        fs::write(output.join(name), format!("original {name}")).unwrap();
    }
    write_executable(
        &ffprobe,
        r#"#!/bin/sh
case "$7" in
  *ok.mp4|*fixed-*.mp4) printf 'mp4\n' ;;
  *) printf 'mpegts\n' ;;
esac
"#,
    );
    write_executable(
        &ffmpeg,
        r#"#!/bin/sh
if [ "$1" = "-v" ]; then
  case "$4" in
    *unrepairable.mp4) printf 'non-existing pps\n' >&2 ;;
  esac
  exit 0
fi
case "$6" in
  *failed.mp4) exit 0 ;;
  *) printf repaired > "${11}" ;;
esac
"#,
    );

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--repair-media"),
        Path::new("--ffprobe-path"),
        &ffprobe,
        Path::new("--ffmpeg-path"),
        &ffmpeg,
    ]);
    let stdout = String::from_utf8_lossy(&result.stdout);

    assert!(result.status.success());
    assert!(stdout.contains("OK: "));
    assert!(stdout.contains("REPAIRED: "));
    assert!(stdout.contains("UNREPAIRABLE: "));
    assert!(stdout.contains("FAILED: "));
    assert!(stdout.contains("Media summary: 1 OK, 1 repaired, 2 needing attention."));
    assert_eq!(
        fs::read_to_string(output.join("repair.mp4")).unwrap(),
        "repaired"
    );
    assert_eq!(
        fs::read_to_string(output.join("unrepairable.mp4")).unwrap(),
        "original unrepairable.mp4"
    );
    assert_eq!(
        fs::read_to_string(output.join("failed.mp4")).unwrap(),
        "original failed.mp4"
    );
    assert_eq!(
        fs::read_to_string(&queue).unwrap(),
        "## Not downloaded yet\n"
    );

    for path in [queue, ffprobe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_media_scan_failure() {
    let queue = unique_path("yt-dlp-cli-media-error-queue");
    let output = unique_path("yt-dlp-cli-media-error-output");
    fs::write(&queue, "## Not downloaded yet\n").unwrap();
    fs::create_dir_all(&output).unwrap();
    fs::write(output.join("video.mp4"), "input").unwrap();
    let missing = unique_path("yt-dlp-cli-missing-media-tool");

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--check-media"),
        Path::new("--ffprobe-path"),
        &missing,
        Path::new("--ffmpeg-path"),
        &missing,
    ]);

    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Error checking media in"));
    for path in [queue, missing] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_media_repair_tool_failure() {
    let queue = unique_path("yt-dlp-cli-media-repair-error-queue");
    let output = unique_path("yt-dlp-cli-media-repair-error-output");
    let probe = unique_path("yt-dlp-cli-media-repair-error-probe");
    let ffmpeg = unique_path("yt-dlp-cli-media-repair-error-ffmpeg");
    fs::write(&queue, "## Not downloaded yet\n").unwrap();
    fs::create_dir_all(&output).unwrap();
    fs::write(output.join("video.mp4"), "input").unwrap();
    write_executable(&probe, "#!/bin/sh\nprintf 'mpegts\\n'\n");
    write_executable(&ffmpeg, "#!/bin/sh\nrm -f \"$0\"\nexit 0\n");

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--repair-media"),
        Path::new("--ffprobe-path"),
        &probe,
        Path::new("--ffmpeg-path"),
        &ffmpeg,
    ]);

    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Error checking media in"));
    for path in [queue, probe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_queue_processing_failure_after_cleanup() {
    let queue = unique_path("yt-dlp-cli-processing-error-queue");
    let output = unique_path("yt-dlp-cli-processing-error-output");
    let executable = unique_path("yt-dlp-cli-processing-error-downloader");
    fs::write(
        &queue,
        "## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();
    write_executable(
        &executable,
        format!("#!/bin/sh\nrm -f '{}'\nexit 0\n", queue.display()),
    );

    let result = run_cli(&[&queue, &output, Path::new("--yt-dlp-path"), &executable]);

    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Error processing input file"));
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn downloads_pending_link_and_creates_output_directory() {
    let queue = unique_path("yt-dlp-cli-queue");
    let output = unique_path("yt-dlp-cli-output");
    let executable = fake_downloader(true);
    fs::write(
        &queue,
        "# Queue\n\n## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();

    let result = run_cli(&[&queue, &output, Path::new("--yt-dlp-path"), &executable]);

    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Successfully downloaded: 1"));
    assert!(output.is_dir());
    let queue_text = fs::read_to_string(&queue).unwrap();
    assert!(queue_text.contains("## Downloaded\n- https://example.com/video"));
    assert!(!queue_text.contains("Not downloaded yet\n- https://example.com/video"));

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_and_removes_duplicates_already_marked_downloaded() {
    let queue = unique_path("yt-dlp-cli-duplicate-queue");
    let output = unique_path("yt-dlp-cli-duplicate-output");
    let executable = fake_downloader(true);
    fs::write(
        &queue,
        "## Downloaded\n- https://example.com/already\n## Not downloaded yet\n- https://example.com/already\n",
    )
    .unwrap();

    let result = run_cli(&[&queue, &output, Path::new("--yt-dlp-path"), &executable]);
    let stdout = String::from_utf8_lossy(&result.stdout);

    assert!(result.status.success());
    assert!(stdout.contains(">>> Removed 1 duplicated link(s):"));
    assert!(stdout.contains("  [REMOVED] https://example.com/already"));
    assert!(stdout.contains(">>> Cleanup complete."));
    assert_eq!(
        fs::read_to_string(&queue)
            .unwrap()
            .matches("https://example.com/already")
            .count(),
        1
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn verify_and_retry_flags_select_the_expected_sections() {
    let verify_queue = unique_path("yt-dlp-cli-verify");
    let retry_queue = unique_path("yt-dlp-cli-retry");
    let verify_output = unique_path("yt-dlp-cli-verify-output");
    let retry_output = unique_path("yt-dlp-cli-retry-output");
    let executable = fake_downloader(true);
    fs::write(
        &verify_queue,
        "## Downloaded\n- https://example.com/verify\n",
    )
    .unwrap();
    fs::write(&retry_queue, "## Failed\n- https://example.com/retry\n").unwrap();

    let verify = run_cli(&[
        &verify_queue,
        &verify_output,
        Path::new("--verify"),
        Path::new("--yt-dlp-path"),
        &executable,
    ]);
    let retry = run_cli(&[
        &retry_queue,
        &retry_output,
        Path::new("--retry"),
        Path::new("--yt-dlp-path"),
        &executable,
    ]);

    assert!(verify.status.success());
    assert!(String::from_utf8_lossy(&verify.stdout).contains("Successfully downloaded: 1"));
    assert!(retry.status.success());
    assert!(String::from_utf8_lossy(&retry.stdout).contains("Successfully downloaded: 1"));
    assert!(
        fs::read_to_string(&retry_queue)
            .unwrap()
            .contains("## Downloaded\n- https://example.com/retry")
    );

    let _ = fs::remove_file(verify_queue);
    let _ = fs::remove_file(retry_queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(verify_output);
    let _ = fs::remove_dir_all(retry_output);
}

#[test]
fn verify_notifications_preserve_yt_dlp_output() {
    let queue = unique_path("yt-dlp-cli-verify-output-queue");
    let output = unique_path("yt-dlp-cli-verify-output-dir");
    let arguments = unique_path("yt-dlp-cli-verify-output-arguments");
    let executable = unique_path("yt-dlp-cli-verify-output-downloader");
    fs::write(&queue, "## Downloaded\n- https://example.com/video\n").unwrap();
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%s\\n' 'yt-dlp stdout'\nprintf '%s\\n' 'yt-dlp stderr' >&2\nexit 1\n",
            arguments.display()
        ),
    );

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--verify"),
        Path::new("--notify"),
        Path::new("--yt-dlp-path"),
        &executable,
    ]);

    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("yt-dlp stdout"));
    assert!(String::from_utf8_lossy(&result.stderr).contains("yt-dlp stderr"));
    let args = fs::read_to_string(&arguments).unwrap();
    assert!(args.lines().any(|line| line == "--print"));
    assert!(args.lines().any(|line| line == "--no-quiet"));
    assert!(args.lines().any(|line| line == "--progress"));

    for path in [queue, arguments, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn notify_flag_covers_successful_and_failed_downloads() {
    for (label, success, summary) in [
        ("success", true, "Successfully downloaded: 1"),
        ("failure", false, "Failed: 1"),
    ] {
        let queue = unique_path(&format!("yt-dlp-cli-notify-{label}-queue"));
        let output = unique_path(&format!("yt-dlp-cli-notify-{label}-output"));
        let executable = fake_downloader(success);
        fs::write(
            &queue,
            "## Not downloaded yet\n- https://example.com/video\n",
        )
        .unwrap();

        let result = run_cli(&[
            &queue,
            &output,
            Path::new("--notify"),
            Path::new("--yt-dlp-path"),
            &executable,
        ]);

        assert!(result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains(summary));

        for path in [queue, executable] {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir_all(output);
    }
}

#[test]
fn verify_can_be_combined_with_media_check_and_repair() {
    let queue = unique_path("yt-dlp-cli-verify-media-queue");
    let output = unique_path("yt-dlp-cli-verify-media-output");
    let video = output.join("video.mp4");
    let downloader = fake_downloader(true);
    let (ffprobe, ffmpeg) = fake_media_tools();
    fs::create_dir_all(&output).unwrap();
    fs::write(&video, "input").unwrap();
    fs::write(&queue, "## Downloaded\n- https://example.com/verify\n").unwrap();

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--verify"),
        Path::new("--check-media"),
        Path::new("--repair-media"),
        Path::new("--yt-dlp-path"),
        &downloader,
        Path::new("--ffprobe-path"),
        &ffprobe,
        Path::new("--ffmpeg-path"),
        &ffmpeg,
    ]);

    assert!(result.status.success());
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("Media summary: 0 OK, 1 repaired, 0 needing attention."));
    assert!(stdout.contains("Successfully downloaded: 1"));
    assert_eq!(fs::read_to_string(&video).unwrap(), "repaired");

    for path in [queue, downloader, ffprobe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_downloader_failure_and_moves_link_to_failed() {
    let queue = unique_path("yt-dlp-cli-failure-queue");
    let output = unique_path("yt-dlp-cli-failure-output");
    let executable = fake_downloader(false);
    fs::write(
        &queue,
        "## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();

    let result = run_cli(&[&queue, &output, Path::new("--yt-dlp-path"), &executable]);

    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Failed: 1"));
    assert!(
        fs::read_to_string(&queue)
            .unwrap()
            .contains("## Failed\n- https://example.com/video")
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn processes_plain_text_queue_and_reports_missing_downloader() {
    let queue = std::env::temp_dir().join(format!(
        "yt-dlp-cli-text-queue-{}.TXT",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let output = unique_path("yt-dlp-cli-text-output");
    fs::write(&queue, "phone note\nhttps://example.com/video\n").unwrap();

    let result = run_cli(&[
        &queue,
        &output,
        Path::new("--yt-dlp-path"),
        Path::new("/tmp/yt-dlp-cli-no-such-executable"),
    ]);

    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Failed: 1"));
    assert_eq!(fs::read_to_string(&queue).unwrap(), "phone note\n");
    let failed = queue.with_file_name(format!(
        "{}.failed.TXT",
        queue.file_stem().unwrap().to_string_lossy()
    ));
    assert!(failed.exists());

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(failed);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_output_directory_creation_failure() {
    let queue = unique_path("yt-dlp-cli-output-error-queue");
    let output_file = unique_path("yt-dlp-cli-output-error-file");
    fs::write(
        &queue,
        "## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();
    fs::write(&output_file, "not a directory").unwrap();

    let result = run_cli(&[&queue, &output_file]);

    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Error creating output directory"));

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(output_file);
}

#[test]
fn reports_queue_cleanup_failure() {
    let queue = unique_path("yt-dlp-cli-cleanup-error-queue").with_extension("txt");
    let done = queue.with_file_name(format!(
        "{}.done.txt",
        queue.file_stem().unwrap().to_string_lossy()
    ));
    let output = unique_path("yt-dlp-cli-cleanup-error-output");
    fs::write(&queue, "https://example.com/video\n").unwrap();
    fs::create_dir(&done).unwrap();

    let result = run_cli(&[&queue, &output]);

    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Error reading input file"));

    let _ = fs::remove_file(queue);
    let _ = fs::remove_dir_all(done);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn reports_missing_arguments_and_input_file() {
    let missing_arguments = Command::new(env!("CARGO_BIN_EXE_yt-dlp-4me-rusty"))
        .arg("only-one-argument")
        .output()
        .unwrap();
    assert_eq!(missing_arguments.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing_arguments.stderr).contains("Usage:"));

    let missing_input = run_cli(&[
        Path::new("/tmp/yt-dlp-cli-does-not-exist.md"),
        Path::new("/tmp/yt-dlp-cli-output"),
    ]);
    assert_eq!(missing_input.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing_input.stderr).contains("not found"));
}
