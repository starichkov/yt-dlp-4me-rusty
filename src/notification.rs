//! Download notification backends.

use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use notify_rust::Notification;

const SUCCESS_ICON: &str = "emblem-success";
const FAILURE_ICON: &str = "dialog-warning";

/// Receives the result of each attempted download.
pub trait DownloadNotifier {
    /// Sends a notification for a successfully downloaded file.
    fn notify_downloaded(&self, file_name: &str);

    /// Sends a notification when a download fails.
    ///
    /// The default implementation keeps success-only notifiers compatible
    /// with the failure notification callback.
    fn notify_failed(&self, _link: &str) {}

    /// Sends a notification when verification of a downloaded file fails.
    ///
    /// The default implementation keeps download-only notifiers compatible
    /// with the verification failure callback.
    fn notify_verification_failed(&self, _file_name: &str) {}
}

enum NotificationEvent {
    Downloaded(String),
    Failed(String),
    VerificationFailed(String),
}

/// Delivers download notifications on a dedicated worker thread.
///
/// The service owns the notification backend and receives owned events from
/// the download worker through an in-process channel. Call [`Self::shutdown`]
/// after queue processing to drain pending events before the application exits.
pub struct NotificationService {
    sender: Sender<NotificationEvent>,
    worker: JoinHandle<()>,
}

impl NotificationService {
    /// Starts a notification service for the supplied backend.
    pub fn new<N>(notifier: N) -> Self
    where
        N: DownloadNotifier + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            while let Ok(event) = receiver.recv() {
                match event {
                    NotificationEvent::Downloaded(file_name) => {
                        notifier.notify_downloaded(&file_name);
                    }
                    NotificationEvent::Failed(link) => notifier.notify_failed(&link),
                    NotificationEvent::VerificationFailed(file_name) => {
                        notifier.notify_verification_failed(&file_name);
                    }
                }
            }
        });
        Self { sender, worker }
    }

    /// Stops the service after all queued notifications have been delivered.
    pub fn shutdown(self) -> thread::Result<()> {
        let Self { sender, worker } = self;
        drop(sender);
        worker.join()
    }
}

impl DownloadNotifier for NotificationService {
    fn notify_downloaded(&self, file_name: &str) {
        if let Err(error) = self
            .sender
            .send(NotificationEvent::Downloaded(file_name.to_owned()))
        {
            eprintln!("Warning: could not queue download notification: {error}");
        }
    }

    fn notify_failed(&self, link: &str) {
        if let Err(error) = self.sender.send(NotificationEvent::Failed(link.to_owned())) {
            eprintln!("Warning: could not queue failed download notification: {error}");
        }
    }

    fn notify_verification_failed(&self, file_name: &str) {
        if let Err(error) = self
            .sender
            .send(NotificationEvent::VerificationFailed(file_name.to_owned()))
        {
            eprintln!("Warning: could not queue failed verification notification: {error}");
        }
    }
}

/// Sends notifications through the current operating system's native desktop
/// notification service.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeNotifier;

impl DownloadNotifier for NativeNotifier {
    fn notify_downloaded(&self, file_name: &str) {
        let body = format!("File successfully downloaded: {file_name}");
        show_notification(&body, SUCCESS_ICON);
    }

    fn notify_failed(&self, link: &str) {
        let body = format!("File failed to download: {link}");
        show_notification(&body, FAILURE_ICON);
    }

    fn notify_verification_failed(&self, file_name: &str) {
        let body = format!("File verification failed: {file_name}");
        show_notification(&body, FAILURE_ICON);
    }
}

fn show_notification(body: &str, icon: &str) {
    if let Err(error) = Notification::new()
        .summary("yt-dlp-4me-rusty")
        .body(body)
        .icon(icon)
        .show()
    {
        eprintln!("Warning: could not send download notification: {error}");
    }
}
