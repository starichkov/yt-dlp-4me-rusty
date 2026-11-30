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

/// Sends notification payloads through an injected operating-system backend.
///
/// This adapter keeps event-to-payload mapping independent from the desktop
/// notification implementation, which makes alternate backends useful for
/// applications and deterministic tests.
pub struct BackendNotifier<B> {
    backend: B,
}

impl<B> BackendNotifier<B> {
    /// Creates a notifier backed by `backend`.
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Borrows the injected backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }
}

impl<B> DownloadNotifier for BackendNotifier<B>
where
    B: NotificationBackend,
{
    fn notify_downloaded(&self, file_name: &str) {
        self.show(
            &format!("File successfully downloaded: {file_name}"),
            SUCCESS_ICON,
        );
    }

    fn notify_failed(&self, link: &str) {
        self.show(&format!("File failed to download: {link}"), FAILURE_ICON);
    }

    fn notify_verification_failed(&self, file_name: &str) {
        self.show(
            &format!("File verification failed: {file_name}"),
            FAILURE_ICON,
        );
    }
}

impl<B> BackendNotifier<B>
where
    B: NotificationBackend,
{
    fn show(&self, body: &str, icon: &str) {
        if let Err(error) = self.backend.show("yt-dlp-4me-rusty", body, icon) {
            eprintln!("Warning: could not send download notification: {error}");
        }
    }
}

/// A backend that displays a notification through the operating system.
pub trait NotificationBackend: Send + Sync + 'static {
    /// Displays one notification using the supplied summary, body, and icon.
    fn show(&self, summary: &str, body: &str, icon: &str) -> Result<(), String>;
}

/// Sends notifications through the current operating system's native desktop
/// notification service.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeNotifier;

impl DownloadNotifier for NativeNotifier {
    fn notify_downloaded(&self, file_name: &str) {
        BackendNotifier::new(NativeBackend).notify_downloaded(file_name);
    }

    fn notify_failed(&self, link: &str) {
        BackendNotifier::new(NativeBackend).notify_failed(link);
    }

    fn notify_verification_failed(&self, file_name: &str) {
        BackendNotifier::new(NativeBackend).notify_verification_failed(file_name);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct NativeBackend;

impl NotificationBackend for NativeBackend {
    fn show(&self, summary: &str, body: &str, icon: &str) -> Result<(), String> {
        map_notification_result(
            Notification::new()
                .summary(summary)
                .body(body)
                .icon(icon)
                .show(),
        )
    }
}

fn map_notification_result<T, E: ToString>(result: Result<T, E>) -> Result<(), String> {
    result.map(|_| ()).map_err(|error| error.to_string())
}

// Keep private native-adapter tests separate while allowing them to exercise this helper.
#[cfg(test)]
#[path = "notification_tests.rs"]
mod tests;
