#![cfg(unix)]

use std::fs;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

#[path = "common/mod.rs"]
mod common;

use common::{temp_path, write_executable};

#[test]
fn executable_fixture_can_be_replaced_while_running() {
    let executable = temp_path("running-fixture", "sh");
    let ready = temp_path("running-fixture", "ready");
    let script = format!(
        "#!/bin/sh\nprintf ready > '{}'\nsleep 1\nprintf stable\n",
        ready.display()
    );
    write_executable(&executable, script);

    let child = Command::new(&executable)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if ready.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(ready.exists(), "fixture did not start before replacement");

    for _ in 0..20 {
        write_executable(&executable, "#!/bin/sh\nprintf replacement\n");
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"stable");

    for path in [&executable, &ready] {
        let _ = fs::remove_file(path);
    }
}
