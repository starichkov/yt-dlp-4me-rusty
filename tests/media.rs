use std::fs;

use yt_dlp_4me_rusty::{
    MediaIssue, MediaStatus, RepairStatus, RepairStrategy, check_video, check_video_with_tools,
    check_videos, check_videos_with_tools, classify_media, repair_video, repair_video_with_status,
    repair_video_with_tools,
};

#[path = "common/mod.rs"]
mod common;

use common::{fake_media_tools, temp_path, write_executable};

#[test]
fn media_check_distinguishes_repairable_and_unrepairable_corruption() {
    let video = temp_path("video", "mp4");
    fs::write(&video, "input").unwrap();
    let (probe, ffmpeg) =
        fake_media_tools("mov,mp4", "[h264] Invalid NAL unit size (-1 > 2).", false);
    assert!(matches!(
        check_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        MediaStatus::Unrepairable(_)
    ));
    let (probe_ok, ffmpeg_ok) = fake_media_tools("mpegts", "", true);
    assert!(matches!(
        check_video_with_tools(&video, &probe_ok, &ffmpeg_ok).unwrap(),
        MediaStatus::NeedsRepair(_)
    ));
    for path in [video, probe, ffmpeg, probe_ok, ffmpeg_ok] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn media_classifier_selects_explicit_strategies() {
    assert!(matches!(
        classify_media("mpegts", true, true, ""),
        MediaStatus::NeedsRepair(issue)
            if issue.reason() == "MPEG-TS container"
                && issue.strategy() == RepairStrategy::StreamCopy
    ));
    assert!(matches!(
        classify_media(
            "mov,mp4",
            true,
            true,
            "Application provided invalid, non monotonically increasing dts"
        ),
        MediaStatus::NeedsRepair(issue) if issue.strategy() == RepairStrategy::StreamCopy
    ));
    assert!(matches!(
        classify_media("mov,mp4", true, false, "missing picture in access unit"),
        MediaStatus::Unrepairable(issue)
            if issue.strategy() == RepairStrategy::Redownload
    ));
    assert!(matches!(
        classify_media("mov,mp4", false, false, ""),
        MediaStatus::NeedsRepair(issue) if issue.reason() == "media decode failed"
    ));
}

#[test]
fn h264_bitstream_diagnostics_require_redownload() {
    let diagnostics = [
        "non-existing PPS 6 referenced",
        "non-existing SPS 32 referenced in buffering period",
        "sps_id 32 out of range",
        "pps_id 1388 out of range",
        "SEI type 47 size 215 truncated at 155",
        "Picture timing SEI payload too large",
        "illegal POC type 27",
        "illegal reordering_of_pic_nums_idc 27",
        "reference count 1 overflow",
        "reference overflow (pps)",
        "too many reference frames 32",
        "log2_max_frame_num_minus4 out of range (0-12): 32",
        "log2_max_poc_lsb (32) is out of range",
        "crop values invalid 902 0 2 0 / 16 16",
        "chroma_log2_weight_denom 8 is out of range",
        "luma_log2_weight_denom 8 is out of range",
        "cpb_count 32 invalid",
        "Clipping illegal num_reorder_frames 32",
        "delta scale 12 is invalid",
    ];

    for diagnostic in diagnostics {
        assert!(
            matches!(
                classify_media("mov,mp4", true, false, diagnostic),
                MediaStatus::Unrepairable(issue)
                    if issue.strategy() == RepairStrategy::Redownload
            ),
            "diagnostic should require redownload: {diagnostic}"
        );
    }

    assert!(matches!(
        classify_media("mov,mp4", true, false, "SEI type 5 is present"),
        MediaStatus::NeedsRepair(issue) if issue.strategy() == RepairStrategy::StreamCopy
    ));
}

#[test]
fn timestamp_warnings_are_repairable_and_validated_after_remux() {
    let video = temp_path("timestamp-video", "mp4");
    fs::write(&video, "input").unwrap();
    let warning = "[null] Application provided invalid, non monotonically increasing dts";
    let (probe, ffmpeg) = fake_media_tools("mov,mp4", warning, true);

    assert!(matches!(
        check_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        MediaStatus::NeedsRepair(issue)
            if issue.reason().contains("non monotonically increasing dts")
    ));
    assert_eq!(
        repair_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        RepairStatus::Repaired
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "repaired");

    for path in [video, probe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn failed_validation_keeps_the_original_media_file() {
    let video = temp_path("invalid-repair-video", "mp4");
    fs::write(&video, "original").unwrap();
    let (probe, ffmpeg) = fake_media_tools("mpegts", "decode failed", false);

    assert!(matches!(
        repair_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        RepairStatus::Failed(reason) if reason.contains("failed validation")
    ));
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");

    for path in [video, probe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn media_scan_repairs_video_and_keeps_unrepairable_file_unchanged() {
    let directory = temp_path("media-dir", "dir");
    fs::create_dir(&directory).unwrap();
    let video = directory.join("clip.MP4");
    fs::write(&video, "input").unwrap();
    let (probe, ffmpeg) = fake_media_tools("mpegts", "", true);
    let scanned = check_videos_with_tools(&directory, &probe, &ffmpeg).unwrap();
    assert_eq!(scanned.len(), 1);
    assert!(matches!(scanned[0].1, MediaStatus::NeedsRepair(_)));
    assert_eq!(
        repair_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        RepairStatus::Repaired
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "repaired");
    for path in [directory, probe, ffmpeg] {
        if path.is_dir() {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

#[test]
fn repair_status_handles_files_that_do_not_need_repair() {
    let video = temp_path("status-video", "mp4");
    fs::write(&video, "original").unwrap();
    let (probe, ffmpeg) = fake_media_tools("mp4", "", true);

    assert_eq!(
        repair_video_with_status(&video, MediaStatus::Ok, &probe, &ffmpeg).unwrap(),
        RepairStatus::Failed("file does not need repair".into())
    );
    assert_eq!(
        repair_video_with_status(
            &video,
            MediaStatus::Unrepairable(yt_dlp_4me_rusty::MediaIssue::new(
                "bad bitstream",
                RepairStrategy::Redownload,
            )),
            &probe,
            &ffmpeg,
        )
        .unwrap(),
        RepairStatus::Unrepairable("bad bitstream".into())
    );
    assert_eq!(
        repair_video_with_status(
            &video,
            MediaStatus::NeedsRepair(yt_dlp_4me_rusty::MediaIssue::new(
                "bad bitstream",
                RepairStrategy::Redownload,
            )),
            &probe,
            &ffmpeg,
        )
        .unwrap(),
        RepairStatus::Failed("bad bitstream requires Redownload".into())
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");

    for path in [video, probe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn media_tools_and_scan_report_io_errors() {
    let video = temp_path("missing-tool-video", "mp4");
    fs::write(&video, "input").unwrap();
    let missing = temp_path("missing-tool", "sh");

    assert!(check_video_with_tools(&video, &missing, &missing).is_err());
    assert!(
        check_videos_with_tools(temp_path("missing-directory", "dir"), &missing, &missing).is_err()
    );
    let directory = temp_path("scan-extensions", "dir");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("ignored.txt"), "not video").unwrap();
    fs::write(directory.join("extensionless"), "not video").unwrap();
    fs::create_dir(directory.join("nested")).unwrap();
    fs::write(directory.join("nested/clip.mp4"), "nested").unwrap();
    assert!(
        check_videos_with_tools(&directory, &missing, &missing)
            .unwrap()
            .is_empty()
    );

    let _ = fs::remove_file(video);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn default_media_wrappers_use_the_default_tool_names() {
    let directory = temp_path("default-media-tools", "dir");
    fs::create_dir(&directory).unwrap();
    assert!(check_videos(&directory).unwrap().is_empty());

    let video = directory.join("video.mp4");
    fs::write(&video, "input").unwrap();
    let _ = check_video(&video);
    let _ = repair_video(&video);

    let _ = fs::remove_dir_all(directory);
}

#[test]
fn empty_repair_output_is_rejected_and_original_is_preserved() {
    let video = temp_path("empty-repair-video", "mp4");
    fs::write(&video, "original").unwrap();
    let probe = temp_path("empty-repair-probe", "sh");
    let ffmpeg = temp_path("empty-repair-ffmpeg", "sh");
    write_executable(&probe, "#!/bin/sh\nprintf 'mpegts\\n'\n");
    write_executable(&ffmpeg, "#!/bin/sh\nexit 0\n");

    assert!(matches!(
        repair_video_with_tools(&video, &probe, &ffmpeg).unwrap(),
        RepairStatus::Failed(reason) if reason.contains("ffmpeg repair failed")
    ));
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");

    for path in [video, probe, ffmpeg] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn repair_process_start_failure_preserves_the_original_file() {
    let video = temp_path("repair-start-failure-video", "mp4");
    fs::write(&video, "original").unwrap();
    let missing = temp_path("repair-start-failure-tool", "sh");
    let status =
        MediaStatus::NeedsRepair(MediaIssue::new("bad container", RepairStrategy::StreamCopy));

    assert!(repair_video_with_status(&video, status, &missing, &missing).is_err());
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");
    let _ = fs::remove_file(video);
}

#[test]
fn repair_validation_tool_start_failures_preserve_the_original_file() {
    let video = temp_path("repair-validation-start-video", "mp4");
    fs::write(&video, "original").unwrap();
    let probe = temp_path("repair-validation-start-probe", "sh");
    let ffmpeg = temp_path("repair-validation-start-ffmpeg", "sh");
    let missing_probe = temp_path("repair-validation-missing-probe", "sh");
    write_executable(&probe, "#!/bin/sh\nprintf 'mp4\\n'\n");
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then exit 0; fi\nprintf repaired > \"${11}\"\n",
    );

    let status =
        MediaStatus::NeedsRepair(MediaIssue::new("bad container", RepairStrategy::StreamCopy));
    assert!(matches!(
        repair_video_with_status(&video, status.clone(), &missing_probe, &ffmpeg).unwrap(),
        RepairStatus::Failed(reason) if reason.contains("No such file")
    ));
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");

    write_executable(
        &ffmpeg,
        format!(
            "#!/bin/sh\nprintf repaired > \"${{11}}\"\nrm '{}'\n",
            ffmpeg.display()
        ),
    );
    assert!(matches!(
        repair_video_with_status(&video, status, &probe, &ffmpeg).unwrap(),
        RepairStatus::Failed(reason) if reason.contains("No such file")
    ));
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");

    remove_files([video, probe, ffmpeg]);
}

#[test]
fn repair_rename_failure_preserves_the_original_directory() {
    let video = temp_path("repair-rename-failure-video", "mp4");
    fs::create_dir(&video).unwrap();
    let probe = temp_path("repair-rename-failure-probe", "sh");
    let ffmpeg = temp_path("repair-rename-failure-ffmpeg", "sh");
    write_executable(&probe, "#!/bin/sh\nprintf 'mp4\\n'\n");
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then exit 0; fi\nprintf repaired > \"${11}\"\n",
    );
    let status =
        MediaStatus::NeedsRepair(MediaIssue::new("bad container", RepairStrategy::StreamCopy));

    assert!(repair_video_with_status(&video, status, &probe, &ffmpeg).is_err());
    assert!(video.is_dir());

    remove_files([probe, ffmpeg]);
    let _ = fs::remove_dir_all(video);
}

#[test]
fn repair_validation_rejects_empty_probe_output() {
    let video = temp_path("empty-probe-video", "mp4");
    fs::write(&video, "original").unwrap();
    let probe = temp_path("empty-probe", "sh");
    let ffmpeg = temp_path("empty-probe-ffmpeg", "sh");
    write_executable(
        &probe,
        "#!/bin/sh\ncase \"$7\" in *fixed*) exit 0 ;; *) printf 'mpegts\\n' ;; esac\n",
    );
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then exit 0; fi\nprintf repaired > \"${11}\"\n",
    );

    let status = repair_video_with_tools(&video, &probe, &ffmpeg).unwrap();
    assert!(
        matches!(status, RepairStatus::Failed(reason) if reason.contains("ffprobe could not identify a container"))
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");
    remove_files([video, probe, ffmpeg]);
}

#[test]
fn repair_validation_rejects_decode_failure_without_diagnostics() {
    let video = temp_path("decode-failure-video", "mp4");
    fs::write(&video, "original").unwrap();
    let probe = temp_path("decode-failure-probe", "sh");
    let ffmpeg = temp_path("decode-failure-ffmpeg", "sh");
    write_executable(
        &probe,
        "#!/bin/sh\ncase \"$7\" in *fixed*) printf 'mp4\\n' ;; *) printf 'mpegts\\n' ;; esac\n",
    );
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then case \"$4\" in *fixed*) exit 1 ;; esac; fi\nprintf repaired > \"${11}\"\n",
    );

    let status = repair_video_with_tools(&video, &probe, &ffmpeg).unwrap();
    assert!(
        matches!(status, RepairStatus::Failed(reason) if reason.contains("ffmpeg decode failed"))
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");
    remove_files([video, probe, ffmpeg]);
}

#[test]
fn repair_validation_rejects_unknown_diagnostics() {
    let video = temp_path("diagnostic-video", "mp4");
    fs::write(&video, "original").unwrap();
    let probe = temp_path("diagnostic-probe", "sh");
    let ffmpeg = temp_path("diagnostic-ffmpeg", "sh");
    write_executable(
        &probe,
        "#!/bin/sh\ncase \"$7\" in *fixed*) printf 'mp4\\n' ;; *) printf 'mpegts\\n' ;; esac\n",
    );
    write_executable(
        &ffmpeg,
        "#!/bin/sh\nif [ \"$1\" = \"-v\" ]; then case \"$4\" in *fixed*) printf 'unknown corruption\\n' >&2 ;; esac; exit 0; fi\nprintf repaired > \"${11}\"\n",
    );

    let status = repair_video_with_tools(&video, &probe, &ffmpeg).unwrap();
    assert!(
        matches!(status, RepairStatus::Failed(reason) if reason.contains("unknown corruption"))
    );
    assert_eq!(fs::read_to_string(&video).unwrap(), "original");
    remove_files([video, probe, ffmpeg]);
}

fn remove_files<const N: usize>(paths: [std::path::PathBuf; N]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}
