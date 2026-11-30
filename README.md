# yt-dlp Rust Wrapper

[![Author](https://img.shields.io/badge/Author-Vadim%20Starichkov-blue?style=for-the-badge)](https://github.com/starichkov)
[![GitHub License](https://img.shields.io/github/license/starichkov/yt-dlp-4me-rusty?style=for-the-badge)](https://github.com/starichkov/yt-dlp-4me-rusty/blob/main/LICENSE.md)
[![GitHub Workflow Status](https://img.shields.io/github/actions/workflow/status/starichkov/yt-dlp-4me-rusty/rust.yml?style=for-the-badge)](https://github.com/starichkov/yt-dlp-4me-rusty/actions/workflows/rust.yml)
[![Codecov](https://img.shields.io/codecov/c/github/starichkov/yt-dlp-4me-rusty?style=for-the-badge)](https://codecov.io/gh/starichkov/yt-dlp-4me-rusty)
![Rust](https://img.shields.io/badge/Rust-2024-orange?style=for-the-badge)

A Rust command-line wrapper for [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) that manages a video download queue in Markdown or plain text. It is the Rust counterpart of the original [Python project](https://github.com/starichkov/yt-dlp-4me).

## Features

- Markdown-based queue with `Downloaded`, `Failed`, `Not downloaded yet`, and `Needs redownload` sections.
- Automatic movement of links after successful or failed downloads.
- Duplicate cleanup with redownload and downloaded links taking priority over failed and pending links.
- Download, verify, retry, and redownload modes.
- Explicit best-quality format selection using separate video and audio streams.
- Plain URLs, Markdown links, and list items are supported.
- Live `yt-dlp` output and a session summary.
- Relative paths and `~/` path expansion.
- Custom `yt-dlp` executable paths.
- Pass-through of arbitrary `yt-dlp` options and their values.
- Optional native desktop notifications after each new download.
- Media integrity checks for MPEG-TS containers and decode errors.
- In-place stream-copy repair for repairable media files.
- Uses the standard library plus the optional native notification backend.

## Requirements

- Rust stable toolchain (for building from source).
- A working `yt-dlp` executable on `PATH`, or a path supplied with `--yt-dlp-path`.
- `ffmpeg` on `PATH` when yt-dlp must merge separate video and audio streams.

Install `yt-dlp` using the [official instructions](https://github.com/yt-dlp/yt-dlp#installation). The wrapper invokes it as an external process and does not provide a downloader itself.

## Installation

```bash
git clone https://github.com/starichkov/yt-dlp-4me-rusty.git
cd yt-dlp-4me-rusty
cargo install --path .
```

Alternatively, build and run locally with `cargo run --`.

For Rust build profiles, release binaries, and development checks, see
[`BUILD.md`](BUILD.md).
For queue-processing benchmark methodology and recorded measurements, see
[`BENCHMARK.md`](BENCHMARK.md).

## Usage

```bash
yt-dlp-4me-rusty <queue_file.md|queue_file.txt> <output_directory>
```

For example:

```bash
yt-dlp-4me-rusty videos.md ./downloads
```

### Verify mode

Process links already in `## Downloaded`. `yt-dlp` decides whether a download is still present and whether it needs to be retrieved again.

```bash
yt-dlp-4me-rusty videos.md ./downloads --verify
```

### Retry mode

Retry links currently in `## Failed`:

```bash
yt-dlp-4me-rusty videos.md ./downloads --retry
```

### Redownload mode

Links for media that cannot be repaired can be placed in `## Needs redownload` and processed with a more reliable yt-dlp format selection:

```bash
yt-dlp-4me-rusty videos.md ./downloads --redownload
```

This invokes yt-dlp with `-f "bv*+ba/b"`. Media checks cannot infer the source URL from a filename, so unrepairable files should have their original queue links moved to `Needs redownload` before running this mode.

### Media checks and repair

Scan video files directly inside the output directory using `ffprobe` and `ffmpeg`:

```bash
yt-dlp-4me-rusty videos.md ./downloads --check-media
yt-dlp-4me-rusty videos.md ./downloads --repair-media
```

The repair operation remuxes repairable files through a temporary file, validates the result with both `ffprobe` and a decoding pass, and replaces the original only after successful, non-empty output. Non-monotonic DTS warnings are considered repairable; H.264 diagnostics containing `missing picture in access unit` or `Invalid NAL unit size` are treated as unrepairable. Failed validation leaves the original unchanged. The tools can be selected with `--ffprobe-path PATH` and `--ffmpeg-path PATH`.

Media checking and repair can be combined with `--verify`; media processing runs first, followed by verification of links in `## Downloaded`:

```bash
yt-dlp-4me-rusty videos.md ./downloads --verify --check-media --repair-media
```

### Custom executable

```bash
yt-dlp-4me-rusty videos.md ~/Videos --yt-dlp-path ~/bin/yt-dlp
```

### Download notifications

Pass `--notify` to send a native operating-system notification after each new
download:

```bash
yt-dlp-4me-rusty videos.md ./downloads --notify
```

Successful downloads use the standard `emblem-success` icon and say
`File successfully downloaded: {FILE_NAME}`. Failed downloads use the standard
`dialog-warning` icon and report the source link. In `--verify` mode, failed
verification uses the same warning icon and says
`File verification failed: {FILE_NAME}`. Files that `yt-dlp` reports as already
present do not trigger a notification. Notifications are queued for a dedicated
in-process service and drained before the command exits.

Use `cargo run --` instead of the installed command when developing:

```bash
cargo run -- videos.md ./downloads
```

### Custom `yt-dlp` options

Arguments that are not wrapper options are passed unchanged to `yt-dlp`. This
allows downloader settings such as throttling detection and HTTP chunking to be
used directly:

```bash
yt-dlp-4me-rusty videos.md ./downloads --throttled-rate 1M --http-chunk-size 10M
```

The wrapper's own options, such as `--verify`, `--retry`, and
`--yt-dlp-path`, continue to be handled by the wrapper and are not forwarded.

### Format selection

Every download uses yt-dlp's `bv+ba/b` selector by default. This chooses the
best available separate video and audio streams and falls back to the best
combined format. `ffmpeg` is required when separate streams need to be merged.
To use a different selector, pass `-f` or `--format`; the explicit option is
forwarded to yt-dlp and takes precedence over the wrapper default:

```bash
yt-dlp-4me-rusty videos.md ./downloads --format "bestvideo[height<=1080]+bestaudio/best"
```

## Queue formats

### Markdown

Files with a `.md` extension use a stateful Markdown queue. The wrapper recognizes these headers case-insensitively at Markdown heading levels one or two:

- `## Not downloaded yet` — links waiting for a normal download run.
- `## Downloaded` — links that succeeded, and links inspected by verify mode.
- `## Failed` — links that failed and are candidates for retry mode.
- `## Needs redownload` — links whose downloaded media was unrepairable and must be fetched again.

Other Markdown content is preserved. Links can be plain URLs or labeled Markdown links:

```markdown
# My Video Queue

## Not downloaded yet
- https://www.youtube.com/watch?v=dQw4w9WgXcQ
- [Big Buck Bunny](https://www.youtube.com/watch?v=aqz-KE-bpKQ)

## Downloaded

## Failed
```

Before processing, duplicate links are removed. A link in `Needs redownload` wins over the same link in `Downloaded`, `Failed`, or pending sections; `Downloaded` then wins over `Failed`, and `Failed` wins over pending.

### Plain text

Files with a `.txt` extension use a simple URL inbox. Put one URL per line; non-URL lines are preserved and the first HTTP or HTTPS URL on each line is processed:

```text
https://www.youtube.com/watch?v=dQw4w9WgXcQ
https://youtu.be/aqz-KE-bpKQ
```

Duplicate URLs are removed before processing. Plain-text queues use companion files beside the inbox: `queue.failed.txt` stores failed URLs and `queue.done.txt` stores successful URLs. Normal mode reads `queue.txt`, `--retry` reads `queue.failed.txt`, and `--verify` reads `queue.done.txt`; successful retries move to the done file, while failed retries remain in the failed file. Non-URL lines remain in their current file.

## Attribution

This project is licensed under the [MIT License](LICENSE.md).

It is based on the behavior of [yt-dlp-4me](https://github.com/starichkov/yt-dlp-4me), the original Python implementation by Vadim Starichkov and TemplateTasks.

If you use this code in your own projects, attribution is required under the MIT License:

```text
Based on yt-dlp-4me by Vadim Starichkov, TemplateTasks

https://github.com/starichkov/yt-dlp-4me-rusty
```

Copyright © 2026 Vadim Starichkov, TemplateTasks.