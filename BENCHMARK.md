# Benchmarking

This document records queue-processing measurements for the optimization work in
this repository. The benchmark is local and deterministic: it uses a generated
Markdown queue and a shell executable that exits successfully instead of making
network requests or invoking `yt-dlp`.

## How to benchmark a Rust application

For a repeatable Rust application benchmark:

1. Keep the workload deterministic and local. Avoid network services and use a
   fixture or a controlled helper executable for external commands.
2. Put a custom benchmark in `benches/` when the standard library is enough.
   Set `harness = false` in `Cargo.toml` when the benchmark needs its own CLI
   and reporting format.
3. Measure only the operation under test with `Instant`, and repeat it enough
   times to expose variance. Report average, minimum, and maximum values.
4. Run the same command for the baseline and the changed revision. Keep the
   link count, iteration count, toolchain, and machine constant.
5. Capture process-level memory separately. GNU `time` reports peak resident
   set size, but includes the Rust process and its child processes.

The example in this repository is run as follows:

```bash
cargo bench --bench queue_processing -- --links 100 --iterations 10
```

For elapsed time and peak RSS in one record, redirect the benchmark's verbose
download messages and use GNU `time`:

```bash
/usr/bin/time -f 'elapsed=%e maxrss_kb=%M exit=%x' \
  cargo bench --bench queue_processing -- --links 100 --iterations 10 \
  > benchmark-output.txt
```

The benchmark prints `average_ns`, `min_ns`, and `max_ns`. Cargo's benchmark
profile is used by default, so repeat the command with the same profile when
comparing revisions. For less noisy results, close unrelated CPU-heavy work,
run several independent samples, and compare medians or distributions rather
than a single run.

## Workload

`benches/queue_processing.rs` creates a queue with one pending section and a
configurable number of unique URLs. Each iteration starts from the same logical
fixture, runs `process_queue` in normal download mode, and verifies that every
link reaches `Downloaded`. The default is 100 links and 10 iterations; use
`--links N` and `--iterations N` to scale the workload.

## Before optimization

The optimization changes were stashed before this measurement. The benchmark
binary was built once, then executed directly five times to exclude Cargo's
build and process-launch overhead from the comparison:

```text
cargo bench --bench queue_processing --no-run
target/release/deps/queue_processing-<hash> --links 100 --iterations 10
```

Internal benchmark results, in nanoseconds per 10-iteration sample:

| Run | Average | Minimum | Maximum | Wall time | Peak RSS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 64,205,926 | 62,227,746 | 65,908,844 | 0.64 s | 2,400 KiB |
| 2 | 64,164,579 | 62,584,197 | 66,881,419 | 0.64 s | 2,548 KiB |
| 3 | 61,973,447 | 59,626,163 | 64,617,228 | 0.62 s | 2,304 KiB |
| 4 | 61,990,944 | 59,997,535 | 64,571,387 | 0.62 s | 2,336 KiB |
| 5 | 61,247,581 | 58,241,086 | 62,644,168 | 0.61 s | 2,356 KiB |
| **Mean** | **62,716,495** | — | — | **0.63 s** | **2,389 KiB** |

## After optimization

The optimization stash was restored before this measurement. The exact same
command and workload were used.

Internal benchmark results, in nanoseconds per 10-iteration sample:

| Run | Average | Minimum | Maximum | Wall time | Peak RSS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 60,609,411 | 54,603,198 | 64,625,488 | 0.60 s | 2,592 KiB |
| 2 | 58,777,001 | 57,088,031 | 61,427,502 | 0.58 s | 2,984 KiB |
| 3 | 56,765,387 | 49,861,965 | 59,702,194 | 0.56 s | 2,976 KiB |
| 4 | 60,398,070 | 56,125,206 | 65,234,101 | 0.60 s | 2,756 KiB |
| 5 | 57,095,670 | 52,695,519 | 60,386,556 | 0.57 s | 2,780 KiB |
| **Mean** | **58,729,108** | — | — | **0.58 s** | **2,818 KiB** |

## Comparison

- Mean benchmark time changed from `62.72 ms` to `58.73 ms` per sample: a
  `6.4%` improvement.
- Mean wall time changed from `0.626 s` to `0.582 s` per 10-iteration sample:
  approximately `7.0%` faster.
- Mean peak RSS changed from `2,389 KiB` to `2,818 KiB`, approximately `18.0%`
  higher. This is a small absolute difference and includes child-process
  behavior; repeat on an otherwise idle machine before treating it as a stable
  memory regression.
- The workload measures queue processing plus 100 local child-process launches
  per iteration. It does not represent network download throughput, media
  probing, or large real-world files.