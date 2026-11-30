use std::fs;

use yt_dlp_4me_rusty::{
    MarkdownFile, QueueFile, Section, TextFile, cleanup_text, extract_link, parse_text,
};

#[path = "common/mod.rs"]
mod common;

use common::{temp_file, temp_path};

#[test]
fn plain_text_preserves_crlf_and_adds_final_newline() {
    let path = temp_file("note\r\nhttps://example.com/video");
    let lines = parse_text(&path);
    assert_eq!(lines[0].1, "note\r\n");
    assert_eq!(lines[1].1, "https://example.com/video\n");
    let _ = fs::remove_file(path);
}

#[test]
fn queue_file_set_line_can_edit_and_write() {
    let path = temp_file("old\n");
    let mut file = MarkdownFile::read(&path).unwrap();
    assert!(file.set_line(0, "new\n".into()));
    file.write(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    let _ = fs::remove_file(path);
}

#[test]
fn queue_write_failure_does_not_replace_an_existing_directory() {
    let source = temp_file("original\n");
    let target = temp_path("queue-write-failure", "dir");
    fs::create_dir(&target).unwrap();
    let marker = target.join("marker");
    fs::write(&marker, "keep").unwrap();

    let file = MarkdownFile::read(&source).unwrap();
    assert!(file.write(&target).is_err());
    assert_eq!(fs::read_to_string(marker).unwrap(), "keep");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);

    let _ = fs::remove_file(source);
    let _ = fs::remove_dir_all(target);
}

#[test]
fn queue_file_set_line_rejects_out_of_range_indices() {
    let path = temp_file("line\n");
    let mut markdown = MarkdownFile::read(&path).unwrap();
    let mut text = TextFile::read(&path).unwrap();

    assert!(!markdown.set_line(1, "not present\n".into()));
    assert!(!text.set_line(1, "not present\n".into()));

    let _ = fs::remove_file(path);
}

#[test]
fn text_file_set_line_can_edit_and_write() {
    let path = temp_file("old\n");
    let mut file = TextFile::read(&path).unwrap();
    assert!(file.set_line(0, "new\n".into()));
    file.write(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    let _ = fs::remove_file(path);
}

#[test]
fn reads_markdown_through_file_interface() {
    let path = temp_file("## Downloaded\n- https://example.com/video\n");
    let file = MarkdownFile::read(&path).unwrap();
    assert_eq!(file.lines()[1].0, Section::Downloaded);
    assert_eq!(
        extract_link(&file.lines()[1].1),
        Some("https://example.com/video".into())
    );
    let _ = fs::remove_file(path);
}

#[test]
fn reads_plain_text_inbox_through_file_interface() {
    let path = temp_file("https://example.com/one\nnotes\nhttps://example.com/two");
    let file = TextFile::read(&path).unwrap();
    assert_eq!(file.lines().len(), 3);
    assert!(
        file.lines()
            .iter()
            .all(|(section, _)| *section == Section::Pending)
    );
    assert_eq!(parse_text(&path).len(), 3);
    let _ = fs::remove_file(path);
}

#[test]
fn plain_text_cleanup_keeps_first_url_and_non_url_lines() {
    let path = temp_path("yt-dlp-text-queue", ".txt");
    fs::write(
        &path,
        "keep this\nhttps://example.com/one\nhttps://example.com/one\nhttps://example.com/two\n",
    )
    .unwrap();
    cleanup_text(&path).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "keep this\nhttps://example.com/one\nhttps://example.com/two\n"
    );
    let _ = fs::remove_file(path);
}
