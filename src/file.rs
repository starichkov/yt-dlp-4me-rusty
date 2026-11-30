use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Section, normalize_path};

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A file-backed queue representation.
///
/// Implement this trait to add support for another queue file format without
/// changing the queue-processing logic.
pub trait QueueFile {
    /// Reads and parses a queue file into logical `(section, line)` pairs.
    ///
    /// Implementations should preserve each line's original text, including
    /// its newline, because the queue is rewritten in place. The associated
    /// `Self: Sized` bound keeps this constructor usable for concrete file
    /// types while the other methods remain object-safe.
    ///
    /// # Errors
    ///
    /// Returns the I/O error produced while opening or reading `path`.
    fn read(path: &Path) -> io::Result<Self>
    where
        Self: Sized;

    /// Writes the queue representation to `path` without changing line order.
    ///
    /// # Errors
    ///
    /// Returns the I/O error produced while creating or writing the file.
    fn write(&self, path: &Path) -> io::Result<()>;

    /// Borrows the parsed lines together with their logical sections.
    ///
    /// The returned slice is ordered exactly as it will be written. Each
    /// tuple contains the section inferred for the line and the original
    /// textual line.
    fn lines(&self) -> &[(Section, String)];

    /// Replaces the text of one queue line, preserving its logical section.
    ///
    /// Returns `true` when `index` identifies an existing line; otherwise the
    /// file is unchanged and the method returns `false`.
    fn set_line(&mut self, index: usize, line: String) -> bool;
}

/// The Markdown implementation of [`QueueFile`].
#[derive(Clone, Debug, Default)]
pub struct MarkdownFile {
    lines: Vec<(Section, String)>,
}

impl MarkdownFile {
    /// Creates a Markdown file representation from already parsed lines.
    ///
    /// This constructor does not validate or reclassify the supplied tuples.
    /// That makes it useful after a queue transformation, where preserving
    /// the caller's section assignments is important.
    pub(crate) fn from_lines(lines: Vec<(Section, String)>) -> Self {
        Self { lines }
    }
}

impl QueueFile for MarkdownFile {
    fn read(path: &Path) -> io::Result<Self> {
        let content = read_content(path)?;
        let mut section = Section::Other;
        let lines = split_lines_with_newline(&content);
        Ok(Self::from_lines(
            lines
                .into_iter()
                .map(|text| {
                    if let Some(kind) = header_kind(&text) {
                        section = kind;
                    }
                    (section, text)
                })
                .collect(),
        ))
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        write_content(path, &self.lines)
    }

    fn lines(&self) -> &[(Section, String)] {
        &self.lines
    }

    fn set_line(&mut self, index: usize, line: String) -> bool {
        set_line(&mut self.lines, index, line)
    }
}

/// The plain-text URL inbox implementation of [`QueueFile`].
#[derive(Clone, Debug, Default)]
pub struct TextFile {
    lines: Vec<(Section, String)>,
}

impl TextFile {
    /// Creates a plain-text inbox representation from already parsed lines.
    ///
    /// Plain-text entries normally use [`Section::Pending`], but the section
    /// is stored in each tuple so the same queue-processing abstractions can
    /// be used for state files as well.
    pub(crate) fn from_lines(lines: Vec<(Section, String)>) -> Self {
        Self { lines }
    }
}

impl QueueFile for TextFile {
    fn read(path: &Path) -> io::Result<Self> {
        let content = read_content(path)?;
        let lines = split_lines_with_newline(&content);
        Ok(Self::from_lines(
            lines
                .into_iter()
                .map(|line| (Section::Pending, line))
                .collect(),
        ))
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        write_content(path, &self.lines)
    }

    fn lines(&self) -> &[(Section, String)] {
        &self.lines
    }

    fn set_line(&mut self, index: usize, line: String) -> bool {
        set_line(&mut self.lines, index, line)
    }
}

fn set_line(lines: &mut [(Section, String)], index: usize, line: String) -> bool {
    let Some((_, current)) = lines.get_mut(index) else {
        return false;
    };
    *current = line;
    true
}

/// Reads a queue file after expanding a leading `~/` path.
fn read_content(path: &Path) -> io::Result<String> {
    fs::read_to_string(normalize_path(path))
}

/// Serializes parsed lines verbatim and atomically replaces the normalized path.
fn write_content(path: &Path, lines: &[(Section, String)]) -> io::Result<()> {
    let content = lines
        .iter()
        .map(|(_, line)| line.as_str())
        .collect::<String>();
    let path = normalize_path(path);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = parent.join(format!(
        ".{file_name}.writing-{}-{}",
        std::process::id(),
        WRITE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        if let Ok(metadata) = fs::metadata(&path) {
            fs::set_permissions(&temporary, metadata.permissions())?;
        }
        fs::rename(&temporary, path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Converts a level-one or level-two Markdown heading into a queue section.
///
/// Recognized names are matched case-insensitively. Any other valid heading
/// becomes [`Section::Other`], while non-headings and deeper headings return
/// `None` so they do not change the current section.
fn header_kind(line: &str) -> Option<Section> {
    let s = line.trim();
    let hashes = s.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 2 || s.chars().nth(hashes) == Some('#') {
        return None;
    }
    let name = s[hashes..].trim().trim_end_matches('#').trim_end();
    if name.eq_ignore_ascii_case(DOWNLOADED_HEADER) {
        Some(Section::Downloaded)
    } else if name.eq_ignore_ascii_case(FAILED_HEADER) {
        Some(Section::Failed)
    } else if name.eq_ignore_ascii_case(PENDING_HEADER) {
        Some(Section::Pending)
    } else if name.eq_ignore_ascii_case(REDOWNLOAD_HEADER) {
        Some(Section::Redownload)
    } else {
        Some(Section::Other)
    }
}

const DOWNLOADED_HEADER: &str = "downloaded";
const FAILED_HEADER: &str = "failed";
const PENDING_HEADER: &str = "not downloaded yet";
const REDOWNLOAD_HEADER: &str = "needs redownload";

/// Splits text while retaining line endings and adds the queue's final newline.
///
/// Retaining terminators lets a rewrite preserve blank lines and ensures a
/// non-empty file has a final newline even when its input omitted one.
fn split_lines_with_newline(content: &str) -> Vec<String> {
    let mut lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    if !content.is_empty()
        && !content.ends_with(['\n', '\r'])
        && let Some(last) = lines.last_mut()
    {
        last.push('\n');
    }
    lines
}

/// Parses a Markdown queue into `(section, line)` pairs, returning read errors.
pub fn try_parse_markdown(path: impl AsRef<Path>) -> io::Result<Vec<(Section, String)>> {
    MarkdownFile::read(path.as_ref()).map(|file| file.lines)
}

/// Parses a Markdown queue into `(section, line)` pairs.
///
/// This compatibility wrapper returns an empty vector when the file cannot be read.
pub fn parse_markdown(path: impl AsRef<Path>) -> Vec<(Section, String)> {
    try_parse_markdown(path).unwrap_or_default()
}

/// Parses a plain-text URL inbox into `(section, line)` pairs, returning read errors.
pub fn try_parse_text(path: impl AsRef<Path>) -> io::Result<Vec<(Section, String)>> {
    TextFile::read(path.as_ref()).map(|file| file.lines)
}

/// Parses a plain-text URL inbox into `(section, line)` pairs.
///
/// This compatibility wrapper returns an empty vector when the file cannot be read.
pub fn parse_text(path: impl AsRef<Path>) -> Vec<(Section, String)> {
    try_parse_text(path).unwrap_or_default()
}

/// Extracts the first HTTP or HTTPS URL from a Markdown line.
pub fn extract_link(line: &str) -> Option<String> {
    const URL_PREFIXES: [&str; 2] = ["http://", "https://"];
    let start = URL_PREFIXES
        .iter()
        .filter_map(|prefix| line.find(prefix))
        .min()?;
    let end = line[start..]
        .char_indices()
        .find(|(_, c)| c.is_whitespace() || ")]>'\",".contains(*c))
        .map(|(i, _)| start + i)
        .unwrap_or(line.len());
    (end != start).then(|| line[start..end].to_string())
}

/// Writes Markdown lines through the same serializer used by [`MarkdownFile`].
pub(crate) fn write_lines(path: &Path, lines: Vec<(Section, String)>) -> io::Result<()> {
    MarkdownFile::from_lines(lines).write(path)
}

/// Reports whether `line` is the heading for `section`.
pub(crate) fn is_header(line: &str, section: Section) -> bool {
    header_kind(line) == Some(section)
}

/// Collects the first URL from every link-bearing line in `section`.
pub(crate) fn links_in_section(
    lines: &[(Section, String)],
    section: Section,
) -> std::collections::HashSet<String> {
    lines
        .iter()
        .filter(|(current, _)| *current == section)
        .filter_map(|(_, line)| extract_link(line))
        .collect()
}
