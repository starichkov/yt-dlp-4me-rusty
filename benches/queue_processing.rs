use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yt_dlp_4me_rusty::{Mode, process_queue};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_path(prefix: &str, suffix: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before Unix epoch")
        .as_nanos();
    env::temp_dir().join(format!(
        "{prefix}-{}-{timestamp}-{}.{suffix}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn write_queue(path: &Path, links: usize) {
    let mut queue = String::from("# Benchmark queue\n\n## Not downloaded yet\n");
    for index in 0..links {
        queue.push_str(&format!("- https://example.com/video-{index}\n"));
    }
    fs::write(path, queue).expect("write benchmark queue");
}

fn write_fake_downloader(path: &Path) {
    fs::write(path, "#!/bin/sh\nexit 0\n").expect("write fake downloader");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(path)
            .expect("stat fake downloader")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).expect("make fake downloader executable");
    }
}

fn parse_arg(name: &str, default: usize) -> usize {
    let arguments: Vec<String> = env::args().collect();
    arguments
        .windows(2)
        .find(|pair| pair[0] == name)
        .and_then(|pair| pair[1].parse().ok())
        .unwrap_or(default)
}

fn main() {
    let links = parse_arg("--links", 100);
    let iterations = parse_arg("--iterations", 10);
    assert!(links > 0, "--links must be greater than zero");
    assert!(iterations > 0, "--iterations must be greater than zero");

    let root = unique_path("yt-dlp-benchmark", "dir");
    fs::create_dir_all(&root).expect("create benchmark directory");
    let executable = root.join("fake-downloader.sh");
    write_fake_downloader(&executable);

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let queue = root.join("queue.md");
        let output = root.join("downloads");
        write_queue(&queue, links);
        let started = Instant::now();
        let result = process_queue(&queue, &output, Mode::Download, &executable)
            .expect("benchmark queue processing");
        let elapsed = started.elapsed();
        assert_eq!(result.0.len(), links);
        assert!(result.1.is_empty());
        samples.push(elapsed);
    }

    let total: Duration = samples.iter().copied().sum();
    let average = total / iterations as u32;
    let minimum = samples.iter().min().expect("at least one sample");
    let maximum = samples.iter().max().expect("at least one sample");
    println!("benchmark=queue_processing");
    println!("links={links}");
    println!("iterations={iterations}");
    println!("average_ns={}", average.as_nanos());
    println!("min_ns={}", minimum.as_nanos());
    println!("max_ns={}", maximum.as_nanos());

    fs::remove_dir_all(root).expect("remove benchmark directory");
}
