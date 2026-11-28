use super::compact;

const CARGO_OK: &str = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
const CARGO_FAILED: &str = "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";

fn check(executable: &str, args: &[&str], input: &str, is_error: bool, expected: &str) {
    assert_eq!(
        compact(executable, args, input, is_error).as_deref(),
        Some(expected)
    );
}

#[test]
fn cargo_compacts_multiple_green_suites() {
    let preamble = "   Compiling proj v0.0.1\n     Running unittests src/lib.rs\n\n";
    let progress = "running 1 test\ntest example ... ok\n";
    check(
        "cargo",
        &["test"],
        &format!("{preamble}{progress}{CARGO_OK}{progress}{CARGO_OK}"),
        false,
        &format!("{preamble}{CARGO_OK}{CARGO_OK}"),
    );
}

#[test]
fn cargo_keeps_running_and_pass_shaped_failure_context() {
    let diagnostic = concat!(
        "test example ... FAILED\n\nfailures:\n\n---- example stdout ----\n",
        "running database migration failed: fixture assertion context\n",
        "running 3 tests\ntest diagnostic ... ok\n   Compiling diagnostic input\n",
        "thread 'example' panicked at src/lib.rs:9:1: assertion mismatch\n",
        "failures:\n    example\n\n"
    );
    check(
        "cargo",
        &["test"],
        &format!("running 2 tests\ntest good ... ok\n{diagnostic}{CARGO_FAILED}"),
        true,
        &format!("{diagnostic}{CARGO_FAILED}"),
    );
}

#[test]
fn cargo_freezes_after_failure_section_even_if_its_text_looks_like_a_summary() {
    let diagnostic = format!(
        "failures:\n---- example stdout ----\n{CARGO_OK}running 1 test\ntest diagnostic ... ok\n{CARGO_FAILED}"
    );
    check(
        "cargo",
        &["test"],
        &format!("running 1 test\n{diagnostic}"),
        true,
        &diagnostic,
    );
}

#[test]
fn cargo_leaves_uncaptured_and_compile_errors_unchanged() {
    let input = format!("running 1 test\ntest example ... ok\n{CARGO_OK}");
    for opt in [
        "--nocapture",
        "--no-capture",
        "--show-output",
        "--list",
        "--format=json",
    ] {
        assert_eq!(
            compact("cargo", &["test", "--", opt], &input, false),
            None,
            "{opt}"
        );
    }
    assert_eq!(
        compact(
            "cargo",
            &["test"],
            "Compiling crate\nerror[E0308]: mismatched types\n",
            true
        ),
        None
    );
}

#[test]
fn nextest_keeps_all_attempt_details_and_recap() {
    let start = " Nextest run ID aaaa with nextest profile: default\n    Starting 2 tests across 1 binary\n";
    let details = concat!(
        "  TRY 1 FAIL [   0.003s] (───) fx tests::bad\n  stdout ───\n",
        "     PASS [   0.031s] fixture text, not a test status\n",
        "panic and multiline diff\n  TRY 2 FAIL [   0.004s] (2/2) fx tests::bad\n",
        "────────────\n     Summary [   0.123s] 2 tests run: 1 passed, 1 failed\n",
        "error: test run failed\n"
    );
    check(
        "cargo",
        &["nextest", "run"],
        &format!("{start}        PASS [   0.002s] (1/2) fx tests::ok\n{details}"),
        true,
        &format!("{start}{details}"),
    );
}

#[test]
fn pytest_preserves_assertion_diff_and_warnings() {
    let details = concat!(
        "============================= FAILURES ===================================\n",
        "test_warn.py:9: in test_total\nE   AssertionError: totals differ\n",
        ".                         [99%]\n", // Printed diagnostic, not progress.
        "============================= warnings summary ===========================\n",
        "test_warn.py:5: UserWarning: deprecated knob\n",
        "================== 1 failed, 4 passed, 1 warning in 0.01s ================\n"
    );
    check(
        "python3",
        &["-m", "pytest", "-q"],
        &format!(
            "....                        [80%]\n.F                           [100%]\n{details}"
        ),
        true,
        &format!(".F                           [100%]\n{details}"),
    );
}

#[test]
fn pytest_requires_complete_summary_and_captured_mode() {
    let input = "...                        [100%]\n3 passed in 0.12s\n";
    check("pytest", &["-q"], input, false, "3 passed in 0.12s\n");
    for args in [&["-qs"][..], &["--capture", "no"], &["--capture=tee-sys"]] {
        assert_eq!(compact("pytest", args, input, false), None);
    }
    assert_eq!(
        compact("pytest", &[], "... [100%]\nThis passed in 0.12s\n", false),
        None
    );
}

#[test]
fn go_drops_only_adjacent_matching_run_pass_pairs() {
    let logged = "=== RUN   TestLog\n    example_test.go:9: diagnostic\n=== RUN   PrintedByTest\n--- PASS: PrintedByTest (0.01s)\n--- PASS: TestLog (0.00s)\n";
    let summary = "PASS\nok\texample.com/proj\t0.001s\n";
    check(
        "/usr/local/go/bin/go",
        &["test", "-v", "./..."],
        &format!("=== RUN   TestOK\n--- PASS: TestOK (0.00s)\n{logged}{summary}"),
        false,
        &format!("{logged}{summary}"),
    );
}

#[test]
fn jest_compacts_suite_progress_but_keeps_console_output_and_counts() {
    let kept = "  ● Console\n\n    console.warn\n      diagnostic\n\nTest Suites: 1 passed, 1 total\nTests:       2 passed, 2 total\n";
    check(
        "jest",
        &["--runInBand"],
        &format!("PASS src/example.test.js\n{kept}"),
        false,
        kept,
    );
}

#[test]
fn vitest_compacts_file_progress_but_keeps_stdout() {
    let start = "\n RUN  v3.2.1 /workspace\n\n";
    let stdout =
        "stdout | src/example.test.ts > check\nkept log\n ✓ diagnostic.test.ts (2 tests) 5ms\n";
    let summary = "\n Test Files  1 passed (1)\n      Tests  2 passed (2)\n   Duration  112ms\n";
    check(
        "vitest",
        &["run"],
        &format!("{start} ✓ src/example.test.ts (2 tests) 5ms\n{stdout}{summary}"),
        false,
        &format!("{start}{stdout}{summary}"),
    );
}

#[test]
fn playwright_list_reporter_keeps_worker_header_and_summary() {
    let start = "Running 2 tests using 1 worker\n\n";
    let summary = "\n  2 passed (1.2s)\n";
    check(
        "playwright",
        &["test", "--reporter=list"],
        &format!(
            "{start}  ✓  1 [chromium] › a.spec.ts:3:1 › opens page (12ms)\n  ✓  2 [chromium] › a.spec.ts:4:1 › saves form (21ms)\n{summary}"
        ),
        false,
        &format!("{start}{summary}"),
    );
}

#[test]
fn bun_preserves_real_console_errors_on_green_runs() {
    let start = "bun test v1.3.14 (0d9b296a)\n\nexample.test.ts:\n";
    let rest = "error: caught and handled\n(pass) diagnostic [0.01ms]\nchecklist: ✓ a ✗ b\n\n 1 pass\n 0 fail\nRan 1 test across 1 file. [5.0ms]\n";
    check(
        "bun",
        &["test"],
        &format!("{start}(pass) works [0.12ms]\n{rest}"),
        false,
        &format!("{start}{rest}"),
    );
}

#[test]
fn deno_keeps_progress_shaped_payload_inside_captured_output() {
    let start = "Check tests/green_test.ts\nrunning 2 tests from ./green_test.ts\n";
    let captured = "logs a stack ...\n------- output -------\nerror: handled\ninner ... ok (225µs)\n----- output end -----\n";
    let summary = "\nok | 2 passed | 0 failed (11ms)\n";
    check(
        "deno",
        &["test", "--no-color"],
        &format!("{start}first ... ok (41µs)\n{captured}logs a stack ... ok (2ms)\n{summary}"),
        false,
        &format!("{start}{captured}logs a stack ... ok (2ms)\n{summary}"),
    );
}

#[test]
fn gradle_keeps_pass_markers_outside_test_tasks() {
    let start =
        "> Task :app:setup\ncom.example.State > setup PASSED\n> Task :app:testDebugUnitTest\n";
    let summary = "\n6 tests completed, 0 failed\n\nBUILD SUCCESSFUL in 18s\n4 actionable tasks: 1 executed, 3 up-to-date\n";
    check(
        "./gradlew",
        &[":app:testDebugUnitTest"],
        &format!("{start}com.example.MathTest > adds PASSED\n{summary}"),
        false,
        &format!("{start}{summary}"),
    );
}

#[test]
fn gradle_connected_keeps_device_protocol_and_summary() {
    let start = "Starting 1 test on Pixel_6\n> Task :app:connectedDebugAndroidTest\nINSTRUMENTATION_STATUS: stream=\n";
    let end =
        "INSTRUMENTATION_STATUS_CODE: 0\nTests run: 1,  Failures: 0\nBUILD SUCCESSFUL in 9s\n";
    check(
        "./gradlew",
        &["connectedDebugAndroidTest"],
        &format!("{start}com.example.MathTest > adds[Pixel_6] PASSED\n{end}"),
        false,
        &format!("{start}{end}"),
    );
}

#[test]
fn maven_retains_aggregates_skips_and_output_inside_class() {
    let logged = "[INFO] Running com.example.WithOutput\ndiagnostic\n[INFO] Running com.example.Printed\n[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.001 s -- in com.example.Printed\n[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.001 s -- in com.example.WithOutput\n";
    let skipped = "[INFO] Running com.example.Skipped\n[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 1, Time elapsed: 0.001 s -- in com.example.Skipped\n";
    let summary = "[INFO] Results:\n[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 1\n[INFO] BUILD SUCCESS\n";
    check(
        "mvn",
        &["-B", "test"],
        &format!(
            "[INFO] Running com.example.Pass\n[INFO] Tests run: 1, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.001 s -- in com.example.Pass\n{logged}{skipped}{summary}"
        ),
        false,
        &format!("{logged}{skipped}{summary}"),
    );
}

#[test]
fn sbt_compacts_scalatest_progress() {
    let start = "[info] FooSpec:\n[info] Foo behavior\n";
    let summary = "[info] Tests: succeeded 1, failed 0, canceled 0, ignored 0, pending 0\n[info] All tests passed.\n[success] Total time: 12 s, completed Nov 28, 2026 2:10:00 PM\n";
    check(
        "sbt",
        &["it:test"],
        &format!("{start}[info]   - behaves\n{summary}"),
        false,
        &format!("{start}{summary}"),
    );
}

#[test]
fn sbt_compacts_munit_rows_only_when_timed() {
    let start = "[info] FooSuite:\n[info]   + log line\n";
    let summary = "[info] Passed: Total 1, Failed 0, Errors 0, Passed 1\n[success] Total time: 12 s, completed Nov 28, 2026 2:10:00 PM\n";
    check(
        "sbt",
        &["test"],
        &format!("{start}[info]   + example works 0.13s\n{summary}"),
        false,
        &format!("{start}{summary}"),
    );
}

#[test]
fn all_non_error_only_filters_leave_reported_errors_untouched() {
    let cases: &[(&str, &[&str], &str)] = &[
        (
            "go",
            &["test", "-v"],
            "=== RUN   TestBad\n--- FAIL: TestBad (0.00s)\n",
        ),
        ("jest", &[], "FAIL src/a.test.ts\n"),
        ("vitest", &["run"], " FAIL  src/a.test.ts\n"),
        ("playwright", &["test"], "  1 failed\n"),
        (
            "bun",
            &["test"],
            "bun test v1.2.20\nerror: snapshot mismatch\n 1 fail\n",
        ),
        ("deno", &["test"], "error: TS2322 [ERROR]\n"),
        ("gradlew", &["test"], "BUILD FAILED in 3s\n"),
        (
            "gradlew",
            &["connectedAndroidTest"],
            "INSTRUMENTATION_RESULT: shortMsg=Process crashed\n",
        ),
        (
            "mvn",
            &["test"],
            "[ERROR] org.junit.AssertionError\n[INFO] BUILD FAILURE\n",
        ),
        (
            "sbt",
            &["test"],
            "[error] boom\n[info]   - failed *** FAILED ***\n",
        ),
    ];
    for (exe, args, input) in cases {
        assert_eq!(compact(exe, args, input, true), None, "{exe}");
    }
}

#[test]
fn mismatched_commands_and_unrecognized_output_are_unmodified() {
    let cargo = format!("running 1 test\ntest example ... ok\n{CARGO_OK}");
    let cases: &[(&str, &[&str], &str)] = &[
        ("cargo", &["build"], &cargo),
        ("sh", &["-c", "cargo test"], &cargo),
        ("go", &["test", "-json"], "{\"Action\":\"pass\"}\n"),
        ("vitest", &["watch"], " RUN  v2.3.4\n"),
        ("vitest", &["run"], "{\"numPassedTests\":2}\n"),
        ("playwright", &["test"], "{\"stats\":{\"expected\":1}}\n"),
        ("deno", &["test"], "7 passed\n"),
        ("sbt", &["compile"], "[success] Total time: 1 s\n"),
        ("mvn", &["verify"], "[INFO] BUILD SUCCESS\n"),
    ];
    for (exe, args, input) in cases {
        assert_eq!(compact(exe, args, input, false), None, "{exe}");
    }
}

#[test]
fn no_deletions_returns_none() {
    assert_eq!(
        compact("go", &["test"], "ok\texample.com/proj\t0.001s\n", false),
        None
    );
}

#[test]
fn unsupported_control_sequences_are_unchanged() {
    let raw = format!("\x1b[1mrunning 1 test\x1b[0m\ntest example ... ok\n{CARGO_OK}");
    assert_eq!(compact("cargo", &["test"], &raw, false), None);
    let raw = format!("running 1 test\rtest example ... ok\n{CARGO_OK}");
    assert_eq!(compact("cargo", &["test"], &raw, false), None);
}

#[test]
fn retained_crlf_is_byte_identical() {
    check(
        "pytest",
        &["-q"],
        "... [100%]\r\n3 passed in 0.12s\r\n",
        false,
        "3 passed in 0.12s\r\n",
    );
}

#[test]
fn connected_instrumentation_payload_can_contain_pass_shaped_diagnostics() {
    let header = "> Task :app:connectedDebugAndroidTest\n";
    let payload = "INSTRUMENTATION_STATUS: stream=fixture diagnostics\ncom.example.State > reported PASSED\nBUILD SUCCESSFUL in 5s\n";
    check(
        "gradle",
        &["connectedDebugAndroidTest"],
        &format!("{header}com.example.State > legitimate PASSED\n{payload}"),
        false,
        &format!("{header}{payload}"),
    );
}

#[test]
fn refuses_oversized_output() {
    let text = format!(
        "{}\n... [100%]\n3 passed in 0.01s\n",
        " ".repeat(4 * 1024 * 1024)
    );
    assert_eq!(compact("pytest", &["-q"], &text, false), None);
}
