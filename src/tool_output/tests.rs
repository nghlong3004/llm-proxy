#[test]
fn manifest_profiles() {
    use super::dispatch;
    let text = "\n> demo@1.0.0 test\n> jest\n\nPASS src/example.test.js\nTest Suites: 1 passed, 1 total\nTests: 1 passed, 1 total\n";
    let out = dispatch("npm", &["test"], text, false, false).unwrap();
    assert!(!out.contains("PASS src/example"));
    assert!(
        dispatch(
            "pnpm",
            &["test"],
            &text.replace("> jest", "> custom"),
            false,
            false
        )
        .is_none()
    );
    assert!(
        dispatch(
            "git",
            &["ls-tree", "-r", "--name-only", "HEAD"],
            "some/deep/directory/one.rs\nsome/deep/directory/two.rs\n",
            false,
            false
        )
        .unwrap()
        .ends_with("one.rs two.rs\n")
    );
}

#[test]
fn maven_failsafe_preserves_final_summary() {
    let raw = concat!(
        "[INFO] --- failsafe:3.5.2:integration-test (default) @ fixture ---\n",
        "[INFO] Running example.fixture.IntegrationChecks\n",
        "[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.21 s -- in example.fixture.IntegrationChecks\n",
        "[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 0\n[INFO] BUILD SUCCESS\n"
    );
    let compacted = super::dispatch("mvn", &["integration-test"], raw, false, false).unwrap();
    assert!(compacted.contains("[INFO] BUILD SUCCESS"));
    assert!(!compacted.contains("[INFO] Running"));
}

#[test]
fn prefixed_search_and_find_keep_all_matches_and_paths() {
    let raw = "src/really_long_file.rs:3:fn main()\nsrc/really_long_file.rs:4:another: value\n";
    for (name, argv) in [
        ("grep", &["-rnH", "needle", "src"][..]),
        (
            "rg",
            &[
                "--no-config",
                "--with-filename",
                "--line-number",
                "--color=never",
                "needle",
                "src",
            ][..],
        ),
    ] {
        let result = super::dispatch(name, argv, raw, false, false).unwrap();
        assert_eq!(
            result,
            "src/really_long_file.rs:\n  3:fn main()\n  4:another: value\n"
        );
        assert!(
            super::dispatch(
                name,
                argv,
                &format!("{raw}some other output\n"),
                false,
                false
            )
            .is_none()
        );
    }
    let raw = "dir/really_long_path/foo\ndir/really_long_path/bar\n";
    assert_eq!(
        super::dispatch("find", &["dir", "-type", "f"], raw, false, false).as_deref(),
        Some("dir/really_long_path/ foo bar\n")
    );
    assert!(
        super::dispatch("find", &["dir", "-type", "f", "-print0"], raw, false, false).is_none()
    );
}

#[test]
fn porcelain_requires_explicit_human_mode_and_preserves_codes() {
    let args = ["status", "--porcelain=v1"];
    let raw = " M path/one\n M path/two\n M path/three\n M path/four\n?? path/five\n";
    assert!(super::dispatch("git", &args, raw, false, false).is_none());
    assert_eq!(
        super::human_porcelain("git", &args, raw).as_deref(),
        Some("[ M]\npath/one\npath/two\npath/three\npath/four\n[??]\npath/five\n")
    );
    assert!(super::human_porcelain("git", &args, "UU path/conflict\n").is_none());
}
