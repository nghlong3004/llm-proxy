//! Exercises the real local wrapper with disposable executable fixtures only.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new(script: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("cargo");
        fs::write(&program, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self(directory)
    }

    fn wrapper(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_llm-proxy-wrap"));
        command
            .env("PATH", self.0.path())
            .current_dir(self.0.path());
        command
    }
}

#[test]
fn subprocess_keeps_exit_streams_and_literal_arguments_without_replay() {
    let fixture = Fixture::new(
        "printf 'once\\n' >> runs\nprintf '%s\\n' \"$2\"\nprintf 'compiler diagnostic\\n' >&2\nexit 17\n",
    );
    let output = fixture
        .wrapper()
        .args(["--", "cargo", "test", "a b;not a command"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(17));
    assert_eq!(output.stdout, b"a b;not a command\n");
    assert_eq!(output.stderr, b"compiler diagnostic\n");
    assert_eq!(fs::read(fixture.0.path().join("runs")).unwrap(), b"once\n");
}

#[test]
fn subprocess_compacts_known_stdout_and_raw_mode_preserves_it() {
    let fixture = Fixture::new(concat!(
        "printf 'once\\n' >> runs\nprintf 'running 20 tests\\n'\ni=0\n",
        "while [ \"$i\" -lt 20 ]; do printf 'test suite::case_%s ... ok\\n' \"$i\"; i=$((i+1)); done\n",
        "printf 'test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\\n'\n",
        "printf 'warning: keep stderr\\n' >&2\n",
    ));
    let compact = fixture
        .wrapper()
        .args(["--", "cargo", "test"])
        .output()
        .unwrap();
    let raw = fixture
        .wrapper()
        .args(["--raw", "--", "cargo", "test"])
        .output()
        .unwrap();
    assert!(compact.status.success() && raw.status.success());
    assert_eq!(compact.stderr, raw.stderr);
    assert!(compact.stdout.starts_with(b"[tool output compacted]\n"));
    assert!(compact.stdout.len() < raw.stdout.len());
    assert!(
        !String::from_utf8(compact.stdout)
            .unwrap()
            .contains("case_0")
    );
    assert_eq!(
        fs::read(fixture.0.path().join("runs")).unwrap(),
        b"once\nonce\n"
    );
}

#[test]
fn porcelain_compaction_requires_explicit_mode() {
    let fixture = Fixture::new(concat!(
        "[ \"$1\" = status ] && [ \"$2\" = --porcelain=v1 ] || exit 19\n",
        "i=0\nwhile [ \"$i\" -lt 32 ]; do printf ' M src/fixture_%s.rs\\n' \"$i\"; i=$((i+1)); done\n",
    ));
    fs::rename(fixture.0.path().join("cargo"), fixture.0.path().join("git")).unwrap();
    let args = ["--", "git", "status", "--porcelain=v1"];
    let raw = fixture.wrapper().args(args).output().unwrap();
    let human = fixture
        .wrapper()
        .arg("--human-porcelain")
        .args(args)
        .output()
        .unwrap();
    assert!(raw.status.success() && human.status.success());
    assert!(raw.stdout.starts_with(b" M src/fixture_0.rs\n"));
    assert!(human.stdout.starts_with(b"[tool output compacted]\n[ M]\n"));
    assert!(human.stdout.len() < raw.stdout.len());
}

#[test]
fn excluded_command_fails_before_spawn_and_unix_signal_is_reported() {
    let fixture = Fixture::new("kill -TERM $$\n");
    let output = fixture
        .wrapper()
        .args(["--", "cargo", "test"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(143));
    let output = fixture
        .wrapper()
        .args(["--raw", "--", "git", "push"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}
