#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_PATH_COUNTER: AtomicU64 = AtomicU64::new(0);
static TEST_ROOT: OnceLock<PathBuf> = OnceLock::new();

pub fn temp_file(content: &str) -> PathBuf {
    let path = temp_path("yt-dlp-test", "tmp");
    fs::write(&path, content).unwrap();
    path
}

pub fn temp_path(prefix: &str, suffix: &str) -> PathBuf {
    let thread = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
    test_root().join(format!(
        "{prefix}-{}-{thread}-{}-{}-{suffix}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn test_root() -> &'static Path {
    TEST_ROOT
        .get_or_init(|| {
            loop {
                let candidate = std::env::temp_dir().join(format!(
                    "yt-dlp-test-root-{}-{}",
                    std::process::id(),
                    TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&candidate) {
                    Ok(()) => return candidate,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create test fixture directory: {error}"),
                }
            }
        })
        .as_path()
}

pub fn companion_path(path: &Path, state: &str) -> PathBuf {
    path.with_file_name(format!(
        "{}.{}.{}",
        path.file_stem().unwrap().to_string_lossy(),
        state,
        path.extension().unwrap().to_string_lossy()
    ))
}

pub fn fake_downloader(output: &str, success: bool) -> PathBuf {
    let path = temp_path("yt-dlp-fake", "sh");
    write_executable(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{}'\nexit {}\n",
            output,
            if success { 0 } else { 1 }
        ),
    );
    path
}

pub fn fake_media_tools(
    probe_output: &str,
    decode_output: &str,
    decode_success: bool,
) -> (PathBuf, PathBuf) {
    let probe = temp_path("ffprobe-fake", "sh");
    let ffmpeg = temp_path("ffmpeg-fake", "sh");
    write_executable(
        &probe,
        format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", probe_output),
    );
    write_executable(
        &ffmpeg,
        format!(
            "#!/bin/sh\nif [ \"$7\" = \"-\" ]; then printf '%s' '{}' >&2; exit {}; fi\nprintf repaired > \"${{11}}\"\n",
            decode_output,
            if decode_success { 0 } else { 1 }
        ),
    );
    (probe, ffmpeg)
}

pub fn write_executable(path: &Path, contents: impl AsRef<[u8]>) {
    let temporary = path.with_file_name(format!(
        ".{}.writing-{}",
        path.file_name().unwrap().to_string_lossy(),
        TEMP_PATH_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temporary, contents).unwrap();
    make_executable(&temporary);
    fs::rename(temporary, path).unwrap();
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }
}
