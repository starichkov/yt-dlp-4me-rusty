use super::*;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn stream_output_keeps_utf8_trailing_window_boundaries() {
    let output = format!("{}a", "é".repeat(16));

    let result = stream_output(std::io::Cursor::new(output), false);

    assert!(!result.already);
    assert!(!result.gone);
    assert!(result.path.is_none());
}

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

#[test]
fn file_name_from_link_handles_query_fragments_and_empty_paths() {
    assert_eq!(
        file_name_from_link("https://example.com/video?download=1"),
        "video"
    );
    assert_eq!(
        file_name_from_link("https://example.com/video#part-2"),
        "video"
    );
    assert_eq!(file_name_from_link(""), "download");
}

#[test]
fn downloaded_file_name_prefers_reported_path_and_falls_back_to_link() {
    let path = PathBuf::from("/output/video.mp4");
    let empty_path = PathBuf::from("/");

    assert_eq!(
        downloaded_file_name(Some(&path), "https://example.com/source"),
        "video.mp4"
    );
    assert_eq!(
        downloaded_file_name(None, "https://example.com/source"),
        "source"
    );
    assert_eq!(downloaded_file_name(Some(&empty_path), ""), "download");
}
