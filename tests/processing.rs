use std::fs;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use yt_dlp_4me_rusty::{
    BackendNotifier, DEFAULT_FORMAT, DownloadNotifier, Mode, NativeNotifier, NotificationBackend,
    NotificationService, cleanup_queue, download_video, download_video_with_args,
    download_video_with_format, parse_text, process_queue, process_queue_with_args,
    process_queue_with_notifier,
};

#[path = "common/mod.rs"]
mod common;

use common::{companion_path, fake_downloader, temp_file, temp_path, write_executable};

struct RecordingNotifier {
    downloaded: Mutex<Vec<String>>,
    failed: Mutex<Vec<String>>,
    verification_failed: Mutex<Vec<String>>,
}

impl DownloadNotifier for RecordingNotifier {
    fn notify_downloaded(&self, file_name: &str) {
        self.downloaded.lock().unwrap().push(file_name.to_owned());
    }

    fn notify_failed(&self, link: &str) {
        self.failed.lock().unwrap().push(link.to_owned());
    }

    fn notify_verification_failed(&self, file_name: &str) {
        self.verification_failed
            .lock()
            .unwrap()
            .push(file_name.to_owned());
    }
}

struct EventRecordingNotifier(Arc<Mutex<Vec<String>>>);

impl DownloadNotifier for EventRecordingNotifier {
    fn notify_downloaded(&self, file_name: &str) {
        self.0
            .lock()
            .unwrap()
            .push(format!("downloaded:{file_name}"));
    }

    fn notify_failed(&self, link: &str) {
        self.0.lock().unwrap().push(format!("failed:{link}"));
    }

    fn notify_verification_failed(&self, file_name: &str) {
        self.0
            .lock()
            .unwrap()
            .push(format!("verification-failed:{file_name}"));
    }
}

struct SuccessOnlyNotifier(Arc<Mutex<Vec<String>>>);

impl DownloadNotifier for SuccessOnlyNotifier {
    fn notify_downloaded(&self, file_name: &str) {
        self.0.lock().unwrap().push(file_name.to_owned());
    }
}

struct PanicNotifier {
    ready: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    done: mpsc::Sender<()>,
}

#[derive(Default)]
struct RecordingBackend(Mutex<Vec<(String, String, String)>>);

impl NotificationBackend for RecordingBackend {
    fn show(&self, summary: &str, body: &str, icon: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((summary.to_owned(), body.to_owned(), icon.to_owned()));
        Ok(())
    }
}

struct FailingBackend;

impl NotificationBackend for FailingBackend {
    fn show(&self, _summary: &str, _body: &str, _icon: &str) -> Result<(), String> {
        Err("backend unavailable".into())
    }
}

impl DownloadNotifier for PanicNotifier {
    fn notify_downloaded(&self, _file_name: &str) {
        self.ready.send(()).unwrap();
        self.release.recv().unwrap();
        self.done.send(()).unwrap();
        panic!("notification worker failed");
    }
}

#[test]
fn notification_service_delivers_queued_events_before_shutdown() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let service = NotificationService::new(EventRecordingNotifier(Arc::clone(&events)));

    service.notify_downloaded("video.mp4");
    service.notify_failed("https://example.com/video");
    service.notify_verification_failed("video.mp4");
    service.shutdown().unwrap();

    assert_eq!(
        events.lock().unwrap().as_slice(),
        [
            "downloaded:video.mp4",
            "failed:https://example.com/video",
            "verification-failed:video.mp4",
        ]
    );
}

#[test]
fn notification_defaults_ignore_events_without_callbacks() {
    let downloaded = Arc::new(Mutex::new(Vec::new()));
    let service = NotificationService::new(SuccessOnlyNotifier(Arc::clone(&downloaded)));

    service.notify_downloaded("video.mp4");
    service.notify_failed("https://example.com/video");
    service.notify_verification_failed("video.mp4");
    service.shutdown().unwrap();

    assert_eq!(downloaded.lock().unwrap().as_slice(), ["video.mp4"]);
}

#[test]
fn injected_notification_backend_receives_payloads() {
    let backend = RecordingBackend::default();
    let notifier = BackendNotifier::new(backend);

    notifier.notify_downloaded("video.mp4");
    notifier.notify_failed("https://example.com/video");
    notifier.notify_verification_failed("video.mp4");

    let events = notifier.backend().0.lock().unwrap();
    assert_eq!(events[0].0, "yt-dlp-4me-rusty");
    assert_eq!(events[0].1, "File successfully downloaded: video.mp4");
    assert_eq!(events[0].2, "emblem-success");
    assert_eq!(
        events[1].1,
        "File failed to download: https://example.com/video"
    );
    assert_eq!(events[1].2, "dialog-warning");
    assert_eq!(events[2].1, "File verification failed: video.mp4");
}

#[test]
fn injected_notification_backend_failure_is_handled() {
    let notifier = BackendNotifier::new(FailingBackend);
    notifier.notify_downloaded("video.mp4");
    notifier.notify_failed("https://example.com/video");
    notifier.notify_verification_failed("video.mp4");
}

#[test]
fn notification_service_reports_worker_panics_and_disconnected_channels() {
    let (ready_sender, ready_receiver) = mpsc::channel();
    let (release_sender, release_receiver) = mpsc::channel();
    let (done_sender, done_receiver) = mpsc::channel();
    let service = NotificationService::new(PanicNotifier {
        ready: ready_sender,
        release: release_receiver,
        done: done_sender,
    });

    service.notify_downloaded("video.mp4");
    ready_receiver.recv().unwrap();
    release_sender.send(()).unwrap();
    done_receiver.recv().unwrap();

    service.notify_downloaded("after-panic.mp4");
    service.notify_failed("https://example.com/failed");
    service.notify_verification_failed("after-panic.mp4");
    assert!(service.shutdown().is_err());
}

#[test]
fn native_notifier_handles_all_event_types() {
    let notifier = NativeNotifier;
    notifier.notify_downloaded("video.mp4");
    notifier.notify_failed("https://example.com/video");
    notifier.notify_verification_failed("video.mp4");
}

#[test]
fn queue_processing_uses_default_format_and_moves_redownload_link_to_downloaded() {
    let queue = temp_file("## Needs redownload\n- https://example.com/broken\n");
    let output = temp_path("yt-dlp-redownload-output", "dir");
    let arguments = temp_path("yt-dlp-redownload-arguments", "txt");
    let executable = temp_path("yt-dlp-redownload", "sh");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arguments.display()
        ),
    );

    let result = process_queue(&queue, &output, Mode::Redownload, &executable).unwrap();

    assert_eq!(result.0, vec!["https://example.com/broken"]);
    assert!(
        fs::read_to_string(&queue)
            .unwrap()
            .contains("## Downloaded\n- https://example.com/broken")
    );
    let args = fs::read_to_string(&arguments).unwrap();
    assert!(args.lines().any(|line| line == "-f"));
    assert!(args.lines().any(|line| line == DEFAULT_FORMAT));

    for path in [queue, arguments, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn explicit_format_option_overrides_default_format() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-format-override-output", "dir");
    let arguments = temp_path("yt-dlp-format-override-arguments", "txt");
    let executable = temp_path("yt-dlp-format-override", "sh");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arguments.display()
        ),
    );

    let result = process_queue_with_args(
        &queue,
        &output,
        Mode::Download,
        &executable,
        &["--format".to_owned(), "worst".to_owned()],
    )
    .unwrap();

    assert_eq!(result.0, vec!["https://example.com/video"]);
    let args = fs::read_to_string(&arguments)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(args.iter().filter(|arg| arg.as_str() == "-f").count(), 0);
    assert_eq!(
        args.iter().filter(|arg| arg.as_str() == "--format").count(),
        1
    );
    assert!(args.windows(2).any(|pair| pair == ["--format", "worst"]));

    for path in [queue, arguments, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn compact_format_option_overrides_default_format() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-compact-format-output", "dir");
    let arguments = temp_path("yt-dlp-compact-format-arguments", "txt");
    let executable = temp_path("yt-dlp-compact-format", "sh");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arguments.display()
        ),
    );

    process_queue_with_args(
        &queue,
        &output,
        Mode::Download,
        &executable,
        &["-fbest".to_owned()],
    )
    .unwrap();

    let args = fs::read_to_string(&arguments).unwrap();
    assert!(args.lines().any(|line| line == "-fbest"));
    assert!(!args.lines().any(|line| line == DEFAULT_FORMAT));

    for path in [queue, arguments, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn redownload_mode_processes_plain_text_redownload_state() {
    let queue = temp_path("yt-dlp-redownload-text", ".txt");
    let redownload = companion_path(&queue, "redownload");
    let output = temp_path("yt-dlp-redownload-text-output", "dir");
    let executable = fake_downloader("download complete", true);
    fs::write(&queue, "pending note\n").unwrap();
    fs::write(&redownload, "retry note\nhttps://example.com/broken\n").unwrap();

    let result = process_queue(&queue, &output, Mode::Redownload, &executable).unwrap();

    assert_eq!(result.0, vec!["https://example.com/broken"]);
    assert!(
        !fs::read_to_string(&redownload)
            .unwrap()
            .contains("https://example.com/broken")
    );
    assert!(
        fs::read_to_string(companion_path(&queue, "done"))
            .unwrap()
            .contains("https://example.com/broken")
    );

    for path in [
        queue.clone(),
        redownload,
        companion_path(&queue, "done"),
        executable,
    ] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn persists_each_download_before_processing_the_next_link() {
    let queue = temp_file(
        "## Not downloaded yet\n- https://example.com/first\n- https://example.com/second\n",
    );
    let output = temp_path("yt-dlp-incremental-output", "dir");
    let executable = temp_path("yt-dlp-incremental", "sh");
    let second_started = temp_path("yt-dlp-incremental-second", "txt");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\ncase \"$7\" in\n  *first) exit 0 ;;\n  *second) printf started > '{}' ; sleep 2 ;;\nesac\n",
            second_started.display()
        ),
    );

    let queue_for_thread = queue.clone();
    let output_for_thread = output.clone();
    let executable_for_thread = executable.clone();
    let processing = thread::spawn(move || {
        process_queue(
            &queue_for_thread,
            &output_for_thread,
            Mode::Download,
            &executable_for_thread,
        )
    });

    for _ in 0..200 {
        if second_started.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(second_started.exists(), "second download did not start");

    let contents = fs::read_to_string(&queue).unwrap();
    assert!(contents.contains("## Downloaded\n- https://example.com/first"));
    assert!(contents.contains("## Not downloaded yet\n- https://example.com/second"));

    processing.join().unwrap().unwrap();
    for path in [queue, executable, second_started] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn processes_links_from_tilde_path() {
    let name = format!(
        "yt-dlp-tilde-queue-{}.md",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let home = std::env::var_os("HOME").unwrap();
    let path = PathBuf::from(&home).join(&name);
    fs::write(
        &path,
        "## Not downloaded yet\n- https://example.com/video\n",
    )
    .unwrap();
    let tilde_path = format!("~/{name}");
    let output = std::env::temp_dir().join(format!("yt-dlp-output-{}", name));

    let (downloaded, failed, skipped) = process_queue(
        PathBuf::from(&tilde_path).as_path(),
        &output,
        Mode::Download,
        PathBuf::from("/bin/false").as_path(),
    )
    .unwrap();

    assert!(downloaded.is_empty());
    assert_eq!(failed, vec!["https://example.com/video"]);
    assert!(skipped.is_empty());
    let _ = fs::remove_file(path);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_moves_successful_downloads() {
    let queue = temp_file("## Not downloaded yet\n- https://success\n");
    let output = temp_path("yt-dlp-output", "dir");
    let executable = fake_downloader("download complete", true);
    let result = process_queue(&queue, &output, Mode::Download, &executable).unwrap();
    assert_eq!(result.0, vec!["https://success"]);
    assert!(result.1.is_empty());
    assert!(result.2.is_empty());
    assert!(
        fs::read_to_string(&queue)
            .unwrap()
            .contains("## Downloaded\n- https://success")
    );
    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_removes_successful_plain_text_urls_and_keeps_failures() {
    let queue = temp_path("yt-dlp-text-queue", ".txt");
    let failed_queue = companion_path(&queue, "failed");
    let output = temp_path("yt-dlp-text-output", "dir");
    let successful_executable = fake_downloader("download complete", true);
    let failed_executable = fake_downloader("download failed", false);
    fs::write(&queue, "phone note\nhttps://example.com/success\n").unwrap();

    let result = process_queue(&queue, &output, Mode::Download, &successful_executable).unwrap();
    assert_eq!(result.0, vec!["https://example.com/success"]);
    assert!(
        !fs::read_to_string(&queue)
            .unwrap()
            .contains("https://example.com/success")
    );
    assert!(fs::read_to_string(&queue).unwrap().contains("phone note\n"));

    fs::write(&queue, "phone note\nhttps://example.com/failure\n").unwrap();
    let failed = process_queue(&queue, &output, Mode::Download, &failed_executable).unwrap();
    assert!(failed.0.is_empty());
    assert_eq!(failed.1, vec!["https://example.com/failure"]);
    assert!(
        fs::read_to_string(&failed_queue)
            .unwrap()
            .contains("https://example.com/failure")
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(failed_queue);
    let _ = fs::remove_file(successful_executable);
    let _ = fs::remove_file(failed_executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn plain_text_retry_and_verify_use_companion_state_files() {
    let queue = temp_path("yt-dlp-text-state", ".txt");
    let failed = companion_path(&queue, "failed");
    let done = companion_path(&queue, "done");
    let output = temp_path("yt-dlp-text-state-output", "dir");
    let executable = fake_downloader("ok", true);
    fs::write(&queue, "pending note\nhttps://pending\n").unwrap();
    fs::write(&failed, "failed note\nhttps://retry\n").unwrap();
    fs::write(&done, "done note\nhttps://verify\n").unwrap();

    let downloaded = process_queue(&queue, &output, Mode::Download, &executable).unwrap();
    assert_eq!(downloaded.0, vec!["https://pending"]);
    assert!(
        !fs::read_to_string(&queue)
            .unwrap()
            .contains("https://pending")
    );
    assert!(
        fs::read_to_string(&done)
            .unwrap()
            .contains("https://pending")
    );

    let retried = process_queue(&queue, &output, Mode::Retry, &executable).unwrap();
    assert_eq!(retried.0, vec!["https://retry"]);
    assert!(
        !fs::read_to_string(&failed)
            .unwrap()
            .contains("https://retry")
    );
    assert!(fs::read_to_string(&done).unwrap().contains("https://retry"));

    let verified = process_queue(&queue, &output, Mode::Verify, &executable).unwrap();
    assert_eq!(
        verified.0,
        vec!["https://verify", "https://pending", "https://retry"]
    );
    assert!(
        fs::read_to_string(&done)
            .unwrap()
            .contains("https://verify")
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(failed);
    let _ = fs::remove_file(done);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn verify_processes_all_distinct_downloaded_links() {
    let queue =
        temp_file("## Downloaded\n- https://example.com/first\n- https://example.com/second\n");
    let output = temp_path("yt-dlp-verify-multiple-output", "dir");
    let executable = fake_downloader("verified", true);

    let verified = process_queue(&queue, &output, Mode::Verify, &executable).unwrap();

    assert_eq!(
        verified.0,
        vec!["https://example.com/first", "https://example.com/second"]
    );
    assert!(verified.1.is_empty());
    assert!(verified.2.is_empty());
    assert_eq!(
        fs::read_to_string(&queue).unwrap(),
        "## Downloaded\n- https://example.com/first\n- https://example.com/second\n"
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn plain_text_retry_failure_stays_failed_and_verify_failure_moves_to_failed() {
    let queue = temp_path("yt-dlp-text-failure-state", ".txt");
    let failed = companion_path(&queue, "failed");
    let done = companion_path(&queue, "done");
    let output = temp_path("yt-dlp-text-failure-output", "dir");
    let executable = fake_downloader("failed", false);
    fs::write(&failed, "https://retry-failure\n").unwrap();

    let retried = process_queue(&queue, &output, Mode::Retry, &executable).unwrap();
    assert_eq!(retried.1, vec!["https://retry-failure"]);
    assert!(
        fs::read_to_string(&failed)
            .unwrap()
            .contains("https://retry-failure")
    );

    fs::write(&done, "https://verify-failure\n").unwrap();
    let verified = process_queue(&queue, &output, Mode::Verify, &executable).unwrap();
    assert_eq!(verified.1, vec!["https://verify-failure"]);
    assert!(
        !fs::read_to_string(&done)
            .unwrap()
            .contains("https://verify-failure")
    );
    assert!(
        fs::read_to_string(&failed)
            .unwrap()
            .contains("https://verify-failure")
    );

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(failed);
    let _ = fs::remove_file(done);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn plain_text_modes_ignore_missing_state_files() {
    let queue = temp_path("yt-dlp-text-missing-state", ".txt");
    let output = temp_path("yt-dlp-text-missing-state-output", "dir");
    let executable = fake_downloader("unused", true);
    fs::write(&queue, "https://pending\n").unwrap();

    let retried = process_queue(&queue, &output, Mode::Retry, &executable).unwrap();
    let verified = process_queue(&queue, &output, Mode::Verify, &executable).unwrap();
    assert!(retried.0.is_empty());
    assert!(retried.1.is_empty());
    assert!(retried.2.is_empty());
    assert!(verified.0.is_empty());
    assert!(verified.1.is_empty());
    assert!(verified.2.is_empty());

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_reports_text_state_read_errors() {
    let queue = temp_path("yt-dlp-text-state-read-error", ".txt");
    let done = companion_path(&queue, "done");
    let output = temp_path("yt-dlp-text-state-read-error-output", "dir");
    let executable = fake_downloader("ok", true);
    fs::write(&queue, "https://pending\n").unwrap();
    fs::create_dir(&done).unwrap();

    let result = process_queue(&queue, &output, Mode::Download, &executable);
    assert!(result.is_err());

    let _ = fs::remove_file(queue);
    let _ = fs::remove_dir_all(done);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn cleanup_text_queue_is_no_op_when_all_state_files_are_missing() {
    let queue = temp_path("yt-dlp-text-no-state", ".txt");

    cleanup_queue(&queue).unwrap();
    assert!(!queue.exists());

    let _ = fs::remove_file(queue);
}

#[test]
fn process_queue_reports_already_downloaded_links_as_skipped() {
    let queue = temp_file("## Not downloaded yet\n- https://already\n");
    let output = temp_path("yt-dlp-existing-output", "dir");
    let executable = fake_downloader("has already been downloaded", true);

    let result = process_queue(&queue, &output, Mode::Download, &executable).unwrap();
    assert!(result.0.is_empty());
    assert!(result.1.is_empty());
    assert_eq!(result.2, vec!["https://already"]);

    let _ = fs::remove_file(queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_notifies_with_the_downloaded_file_name() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-output", "dir");
    let executable = temp_path("yt-dlp-notification", "sh");
    write_executable(
        &executable,
        "#!/bin/sh\nprintf '%s\\n' '__yt_dlp_4me_filepath__/video.mp4'\n",
    );
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    let result = process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    assert_eq!(result.0, vec!["https://example.com/video"]);
    assert_eq!(
        notifier.downloaded.lock().unwrap().as_slice(),
        ["video.mp4"]
    );
    assert!(notifier.failed.lock().unwrap().is_empty());

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_notifies_with_a_name_derived_from_urls_without_output_paths() {
    let queue = temp_file(
        "## Not downloaded yet\n- https://example.com/path/video.mp4?download=1\n- https://example.com/path/clip#part-2\n",
    );
    let output = temp_path("yt-dlp-notification-fallback-output", "dir");
    let executable = fake_downloader("download complete", true);
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    assert_eq!(
        notifier.downloaded.lock().unwrap().as_slice(),
        ["video.mp4", "clip"]
    );

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_reads_a_filepath_marker_without_a_trailing_newline() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-no-newline-output", "dir");
    let executable = temp_path("yt-dlp-notification-no-newline", "sh");
    write_executable(
        &executable,
        "#!/bin/sh\nprintf '%s' '__yt_dlp_4me_filepath__/video.mp4'\n",
    );
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    assert_eq!(
        notifier.downloaded.lock().unwrap().as_slice(),
        ["video.mp4"]
    );

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_keeps_progress_enabled_for_notifications() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-progress-output", "dir");
    let arguments = temp_path("yt-dlp-notification-progress-arguments", "txt");
    let executable = temp_path("yt-dlp-notification-progress", "sh");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%s\\n' '__yt_dlp_4me_filepath__/video.mp4'\n",
            arguments.display()
        ),
    );
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    let args = fs::read_to_string(&arguments).unwrap();
    assert!(args.lines().any(|line| line == "--progress"));
    assert!(args.lines().any(|line| line == "--no-quiet"));
    assert!(args.lines().any(|line| line == "--print"));

    for path in [queue, arguments, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_does_not_notify_for_existing_downloads() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-existing-output", "dir");
    let executable = fake_downloader("has already been downloaded", true);
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    assert!(notifier.downloaded.lock().unwrap().is_empty());
    assert!(notifier.failed.lock().unwrap().is_empty());

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_notifies_for_failed_downloads() {
    let queue = temp_file("## Not downloaded yet\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-failed-output", "dir");
    let executable = fake_downloader("download failed", false);
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    let result = process_queue_with_notifier(
        &queue,
        &output,
        Mode::Download,
        &executable,
        Some(&notifier),
    )
    .unwrap();

    assert!(result.0.is_empty());
    assert_eq!(result.1, ["https://example.com/video"]);
    assert!(notifier.downloaded.lock().unwrap().is_empty());
    assert_eq!(
        notifier.failed.lock().unwrap().as_slice(),
        ["https://example.com/video"]
    );

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn downloader_convenience_wrappers_report_process_start_failures() {
    let output = temp_path("yt-dlp-wrapper-output", "dir");
    let missing = temp_path("yt-dlp-wrapper-missing", "sh");
    let args = ["--no-warnings".to_owned()];

    assert_eq!(
        download_video_with_format("https://example.com/video", &output, &missing, Some("best")),
        (false, false, false)
    );
    assert_eq!(
        download_video_with_args("https://example.com/video", &output, &missing, &args),
        (false, false, false)
    );
}

#[cfg(unix)]
#[test]
fn downloader_retries_when_the_executable_is_busy() {
    let output = temp_path("yt-dlp-busy-output", "dir");
    let executable = fake_downloader("unreachable", true);
    let busy = OpenOptions::new().write(true).open(&executable).unwrap();

    assert_eq!(
        download_video("https://example.com/video", &output, &executable),
        (false, false, false)
    );

    drop(busy);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_notifies_for_failed_verification() {
    let queue = temp_file("## Downloaded\n- https://example.com/video\n");
    let output = temp_path("yt-dlp-notification-verification-output", "dir");
    let executable = fake_downloader("verification failed", false);
    let notifier = RecordingNotifier {
        downloaded: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        verification_failed: Mutex::new(Vec::new()),
    };

    let result =
        process_queue_with_notifier(&queue, &output, Mode::Verify, &executable, Some(&notifier))
            .unwrap();

    assert!(result.0.is_empty());
    assert_eq!(result.1, ["https://example.com/video"]);
    assert!(notifier.failed.lock().unwrap().is_empty());
    assert_eq!(
        notifier.verification_failed.lock().unwrap().as_slice(),
        ["video"]
    );

    for path in [queue, executable] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_supports_verify_and_retry_modes() {
    let verify_queue = temp_file("## Downloaded\n- https://verify\n");
    let retry_queue = temp_file("## Failed\n- https://retry\n");
    let output = temp_path("yt-dlp-output", "dir");
    let executable = fake_downloader("ok", true);

    let verified = process_queue(&verify_queue, &output, Mode::Verify, &executable).unwrap();
    assert_eq!(verified.0, vec!["https://verify"]);
    assert!(verified.1.is_empty());

    let retried = process_queue(&retry_queue, &output, Mode::Retry, &executable).unwrap();
    assert_eq!(retried.0, vec!["https://retry"]);
    assert!(
        fs::read_to_string(&retry_queue)
            .unwrap()
            .contains("## Downloaded\n- https://retry")
    );

    let _ = fs::remove_file(verify_queue);
    let _ = fs::remove_file(retry_queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn process_queue_handles_duplicate_success_and_failure_links() {
    let success_queue = temp_file("## Not downloaded yet\n- https://same\n- https://same\n");
    let failure_queue = temp_file("## Not downloaded yet\n- https://bad\n- https://bad\n");
    let output = temp_path("yt-dlp-duplicate-output", "dir");
    let success = fake_downloader("ok", true);
    let failure = fake_downloader("bad", false);

    let result = process_queue(&success_queue, &output, Mode::Download, &success).unwrap();
    assert_eq!(result.0, vec!["https://same"]);
    assert!(result.1.is_empty());
    let result = process_queue(&failure_queue, &output, Mode::Download, &failure).unwrap();
    assert_eq!(result.1, vec!["https://bad"]);

    let _ = fs::remove_file(success_queue);
    let _ = fs::remove_file(failure_queue);
    let _ = fs::remove_file(success);
    let _ = fs::remove_file(failure);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn verify_mode_stops_after_duplicate_and_text_modes_are_download_only() {
    let verify_queue = temp_file("## Downloaded\n- https://same\n- https://same\n");
    let text_queue = temp_path("yt-dlp-uppercase", ".TXT");
    let output = temp_path("yt-dlp-mode-output", "dir");
    let executable = fake_downloader("ok", true);
    fs::write(&text_queue, "https://text\n").unwrap();

    let verified = process_queue(&verify_queue, &output, Mode::Verify, &executable).unwrap();
    assert_eq!(verified.0, vec!["https://same"]);
    let retried_text = process_queue(&text_queue, &output, Mode::Retry, &executable).unwrap();
    assert!(retried_text.0.is_empty());
    assert_eq!(parse_text(&text_queue).len(), 1);
    cleanup_queue(&text_queue).unwrap();

    let _ = fs::remove_file(verify_queue);
    let _ = fs::remove_file(text_queue);
    let _ = fs::remove_file(executable);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn download_video_detects_existing_and_gone_results() {
    let output = temp_path("yt-dlp-output", "dir");
    let already = fake_downloader("[download] video has already been downloaded", true);
    let gone = fake_downloader("ERROR: HTTP Error 410: Gone", false);

    assert_eq!(
        download_video("https://already", &output, &already),
        (true, true, false)
    );
    assert_eq!(
        download_video("https://gone", &output, &gone),
        (false, false, true)
    );

    let _ = fs::remove_file(already);
    let _ = fs::remove_file(gone);
    let _ = fs::remove_dir_all(output);
}

#[test]
fn download_video_detects_stderr_and_spawn_failure() {
    let output = temp_path("yt-dlp-output", "dir");
    let stderr = temp_path("yt-dlp-stderr", "sh");
    fs::write(
        &stderr,
        "#!/bin/sh\nprintf '%s\\n' '410 Gone' >&2\nexit 1\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&stderr).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        fs::set_permissions(&stderr, permissions).unwrap();
    }
    assert_eq!(
        download_video("https://stderr", &output, &stderr),
        (false, false, true)
    );
    assert_eq!(
        download_video(
            "https://missing",
            &output,
            Path::new("/tmp/yt-dlp-no-such-executable")
        ),
        (false, false, false)
    );
    let _ = fs::remove_file(stderr);
    let _ = fs::remove_dir_all(output);
}
