use super::{MAX_LINES, MAX_TEXT_BYTES, compact};

const CARGO_BUILD: &str = concat!(
    "   Compiling a v1.2.3\n",
    "   Compiling b v2.0.0\n",
    "   Compiling c v0.1.0 (/tmp/sáng)\n",
    "warning: bad name\n  --> src/é.rs:4:2\n   |\n   | ^\n",
    "    Finished dev [unoptimized + debuginfo] target(s) in 12.34s\n",
);
const GRADLE: &str = concat!(
    "Starting a Gradle Daemon (subsequent builds will be faster)\n",
    "Daemon will be stopped at the end of the build after running out of JVM memory\n",
    "\n> Configure project :app\n",
    "> Task :app:generateDebugSources UP-TO-DATE\n",
    "> Task :app:compileDebug UP-TO-DATE\n",
    "> Task :app:packageDebug UP-TO-DATE\n",
    "> Task :app:assembleDebug UP-TO-DATE\n",
    "> Task :app:mergeAssets UP-TO-DATE\n",
    "> Task :app:generateMetadata UP-TO-DATE\n",
    "\nw: app/src/λ.kt:4:2 Deprecated API\n",
    "Artifact: builds/output.apk\n\n",
    "BUILD SUCCESSFUL in 3s\n6 actionable tasks: 6 up-to-date\n",
);
const MAVEN: &str = concat!(
    "[INFO] Scanning for projects...\n",
    "[INFO] --------------------------< io.example:demo >---------------------------\n",
    "[INFO] Building Demo 1.0.0\n[INFO]   from pom.xml\n",
    "[WARNING] /app/src/Main.java:[19,14] unchecked conversion\n",
    "[INFO] --- install:3.1.4:install (default-install) @ demo ---\n",
    "[INFO] Installing target/demo.jar to /tmp/repo/demo/1.0.0/demo-1.0.0.jar\n",
    "[INFO] ------------------------------------------------------------------------\n",
    "[INFO] BUILD SUCCESS\n",
    "[INFO] ------------------------------------------------------------------------\n",
    "[INFO] Total time:  00:01 min\n[INFO] Finished at: 2026-01-01T00:00:00Z\n",
    "[INFO] ------------------------------------------------------------------------\n",
);
const PNPM: &str = concat!(
    "Progress: resolved 1, reused 0, downloaded 0, added 0\n",
    "Packages: +2\n++\n",
    "Progress: resolved 2, reused 0, downloaded 1, added 0\n",
    "Progress: resolved 2, reused 0, downloaded 2, added 2, done\n",
    "\ndependencies:\n+ café 1.2.3\n+ quux 4.5.6\n",
    " WARN  Issues with peer dependencies found\n",
    "└── ✕ unmet peer quux@3.0.0: found 4.5.6\n",
    "Integrity: sha512-4sFg\n",
    "\nDone in 504ms using pnpm v10.34.9\n",
);
const NEXT: &str = concat!(
    "\n   ▲ Next.js 15.2.0\n\n",
    "   Creating an optimized production build ...\n",
    "✓ Compiled successfully\n",
    "✓ Linting and checking validity of types\n",
    "✓ Collecting page data\n",
    "src/módulo.ts:5:2  Warning: Unused variable.  @typescript-eslint/no-unused-vars\n",
    "\nRoute (app)                    Size     First Load JS\n",
    "└ ○ /index                   3.0 kB         93 kB\n",
    "✓ Built in 18.4s\n",
);
const ANGULAR: &str = concat!(
    "❯ Building...\n✔ Building...\n",
    "Initial chunk files | Names        | Raw size | Estimated transfer size\n",
    "main-KD9XSD2E.js    | main         |  124 kB  | 33.6 kB\n",
    "\nApplication bundle generation complete. [1.230 seconds] - 2026-01-01T00:00:00.000Z\n",
    "\n▲ [WARNING] src/app/app.scss exceeded maximum budget. [plugin angular-compiler]\n",
    "\nOutput location: /tmp/ứng-dụng/dist\n",
);
const BASEDPYRIGHT: &str = concat!(
    "basedpyright 1.22.0\nSearching for source files\nFound 42 source files\n",
    "\n/tmp/app.py\n  /tmp/app.py:8:9 - warning: Not accessed (reportUnusedVariable)\n",
    "\n0 errors, 1 warning, 0 informations\n",
);
const PRE_COMMIT: &str = concat!(
    "[INFO] Installing environment for https://example.invalid/noexec.\n",
    "[INFO] Once installed this environment will be reused.\n",
    "[INFO] This may take a few minutes...\n",
    "Check end of files.......................................................Passed\n",
    "Check YAML..............................................................Failed\n",
    "- hook id: check-yaml\n- exit code: 1\napp/config.yml:5:7 warning\n",
);
const QUARTO: &str = concat!(
    "processing file: tài-liệu.qmd\n  Validating schema\n  Resolving resources\n",
    "pandoc to html5\nWARNING: missing heading at tài-liệu.qmd:6:3\n",
    "Output created: _site/tài-liệu.html\n",
);

#[test]
fn cargo_build_folds_only_recognized_initial_records_and_keeps_all_details() {
    let expected = concat!(
        "[compacted: Cargo compiling]\na v1.2.3\nb v2.0.0\nc v0.1.0 (/tmp/sáng)\n",
        "warning: bad name\n  --> src/é.rs:4:2\n   |\n   | ^\n",
        "    Finished dev [unoptimized + debuginfo] target(s) in 12.34s\n",
    );
    assert_eq!(
        compact(
            "cargo",
            &["build", "--locked", "--release"],
            CARGO_BUILD,
            false
        )
        .as_deref(),
        Some(expected)
    );
}

#[test]
fn cargo_check_and_clippy_preserve_identifiers_rule_and_location() {
    let fixture = CARGO_BUILD
        .replace("   Compiling ", "    Checking ")
        .replace(
            "warning: bad name",
            "warning: bad name [clippy::disallowed_names]",
        );
    for mode in ["check", "clippy"] {
        let filtered = compact("cargo", &[mode, "--all-targets"], &fixture, false).unwrap();
        assert!(filtered.starts_with("[compacted: Cargo checking]\na v1.2.3\n"));
        assert!(
            filtered.contains("warning: bad name [clippy::disallowed_names]\n  --> src/é.rs:4:2")
        );
    }
}

#[test]
fn cargo_install_keeps_versions_and_install_location() {
    let input = format!(
        "  Installing c v0.1.0\n  Downloading crates ...\n{CARGO_BUILD}  Replacing /tmp/c\n   Replaced package `c v0.0.1` with `c v0.1.0` (/tmp/c)\n"
    );
    let result = compact("cargo", &["install", "c"], &input, false).unwrap();
    assert!(result.starts_with(
        "  Installing c v0.1.0\n  Downloading crates ...\n[compacted: Cargo compiling]\n"
    ));
    assert!(result.ends_with("   Replaced package `c v0.0.1` with `c v0.1.0` (/tmp/c)\n"));
}

#[test]
fn gradle_preserves_task_paths_and_statuses_with_each_alias() {
    let expected = GRADLE
        .replace(
            "> Task :app:generateDebugSources UP-TO-DATE\n",
            "[compacted: Gradle up-to-date tasks]\n:app:generateDebugSources UP-TO-DATE\n",
        )
        .replace("> Task ", "");
    for executable in ["gradle", "gradlew", "./gradlew"] {
        for args in [&["build"][..], &["build", "--console=plain"][..]] {
            assert_eq!(
                compact(executable, args, GRADLE, false).as_deref(),
                Some(expected.as_str())
            );
        }
    }
}

#[test]
fn maven_keeps_module_goals_artifacts_and_diagnostics_with_each_alias() {
    let expected = MAVEN.replacen(
        "[INFO] Scanning for projects...\n",
        "[compacted: progress]\n",
        1,
    );
    for executable in ["mvn", "mvnw", "./mvnw"] {
        assert_eq!(
            compact(executable, &["install"], MAVEN, false).as_deref(),
            Some(expected.as_str())
        );
    }
}

#[test]
fn pnpm_keeps_dependency_versions_and_last_progress_and_resolver_messages() {
    let expected = PNPM.replacen(
        "Progress: resolved 1, reused 0, downloaded 0, added 0\n",
        "[compacted: progress]\n",
        1,
    );
    assert_eq!(compact("pnpm", &["install"], PNPM, false), Some(expected));
}

#[test]
fn next_keeps_route_table_warning_and_terminal_time() {
    let expected = NEXT.replacen(
        "✓ Linting and checking validity of types\n✓ Collecting page data\n",
        "[compacted: progress]\n",
        1,
    );
    assert_eq!(compact("next", &["build"], NEXT, false), Some(expected));
}

#[test]
fn angular_keeps_bundle_sizes_budget_warning_and_output_path() {
    let expected = ANGULAR.replacen(
        "❯ Building...\n✔ Building...\n",
        "[compacted: progress]\n",
        1,
    );
    assert_eq!(compact("ng", &["build"], ANGULAR, false), Some(expected));
}

#[test]
fn basedpyright_keeps_version_counts_rule_and_location() {
    let expected =
        BASEDPYRIGHT.replacen("Searching for source files\n", "[compacted: progress]\n", 1);
    assert_eq!(
        compact("basedpyright", &["--verbose"], BASEDPYRIGHT, false),
        Some(expected)
    );
}

#[test]
fn pre_commit_keeps_repository_hook_status_and_failure_detail_when_flag_is_false() {
    let expected = PRE_COMMIT.replacen(
        "[INFO] Once installed this environment will be reused.\n[INFO] This may take a few minutes...\n",
        "[compacted: progress]\n",
        1,
    );
    for args in [&["run"][..], &["run", "--all-files"][..]] {
        assert_eq!(
            compact("pre-commit", args, PRE_COMMIT, false).as_deref(),
            Some(expected.as_str())
        );
    }
}

#[test]
fn quarto_keeps_input_and_output_paths_and_warning_context() {
    let expected = QUARTO.replacen(
        "  Validating schema\n  Resolving resources\n",
        "[compacted: progress]\n",
        1,
    );
    assert_eq!(
        compact("quarto", &["render", "tài-liệu.qmd"], QUARTO, false),
        Some(expected)
    );
}

const CASES: &[(&str, &[&str], &str)] = &[
    ("cargo", &["build"], CARGO_BUILD),
    ("gradlew", &["build"], GRADLE),
    ("mvn", &["install"], MAVEN),
    ("pnpm", &["install"], PNPM),
    ("next", &["build"], NEXT),
    ("ng", &["build"], ANGULAR),
    ("basedpyright", &["--verbose"], BASEDPYRIGHT),
    ("pre-commit", &["run"], PRE_COMMIT),
    ("quarto", &["render", "tài-liệu.qmd"], QUARTO),
];

#[test]
fn any_error_flag_forces_full_passthrough() {
    for &(command, args, input) in CASES {
        assert_eq!(compact(command, args, input, true), None, "{command}");
    }
}

#[test]
fn non_fixture_controls_and_missing_end_of_line_force_passthrough() {
    for &(command, args, input) in CASES {
        for sample in [
            input.trim_end().into(),
            input.replacen('\n', "\u{1b}[0m\n", 1),
            input.replacen('\n', "\0\n", 1),
            input.replacen('\n', "\r\n", 1),
        ] {
            assert_eq!(compact(command, args, &sample, false), None, "{command}");
        }
    }
}

#[test]
fn machine_formats_unknown_flags_and_excluded_commands_are_untouched() {
    for &(command, args, input) in CASES {
        let mut custom = args.to_vec();
        custom.push("--unknown-format=json");
        assert_eq!(compact(command, &custom, input, false), None, "{command}");
        assert_eq!(
            compact(command, args, "{\"output\":[\"Building...\"]}\n", false),
            None
        );
    }
    assert_eq!(
        compact(
            "cargo",
            &["build", "--message-format=json"],
            CARGO_BUILD,
            false
        ),
        None
    );
    for command in ["ctest", "swift", "dotnet", "brew", "trunk", "pio", "gcc"] {
        assert_eq!(
            compact(command, &["build"], CARGO_BUILD, false),
            None,
            "{command}"
        );
    }
}

#[test]
fn truncated_or_unmatched_success_frames_are_untouched() {
    for &(command, args, input) in CASES {
        let (_, rest) = input.trim_start_matches('\n').split_once('\n').unwrap();
        assert_eq!(compact(command, args, rest, false), None, "{command}");
        if command != "pre-commit" {
            let (prefix, _) = input.trim_end_matches('\n').rsplit_once('\n').unwrap();
            assert_eq!(
                compact(command, args, &format!("{prefix}\n"), false),
                None,
                "{command}"
            );
        }
    }
}

#[test]
fn cargo_diagnostic_context_is_not_reclassified_after_diagnostic_start() {
    let input = CARGO_BUILD.replace(
        "warning: bad name\n",
        concat!(
            "warning: bad name\n",
            "   Compiling a v1.2.3\n",
            "   Compiling b v2.0.0\n",
            "   Compiling c v0.1.0\n",
        ),
    );
    let result = compact("cargo", &["build"], &input, false).unwrap();
    assert_eq!(
        result.split_once("warning:").unwrap().1,
        input.split_once("warning:").unwrap().1
    );
}

#[test]
fn cargo_no_savings_and_invalid_progress_are_untouched() {
    let small =
        "   Compiling a v1.2.3\n    Finished dev [unoptimized + debuginfo] target(s) in 1.0s\n";
    assert_eq!(compact("cargo", &["build"], small, false), None);
    let invalid = CARGO_BUILD.replacen("a v1.2.3", "a v1.2.3: checksum mismatch", 1);
    assert_eq!(compact("cargo", &["build"], &invalid, false), None);
}

#[test]
fn work_limit_holds_for_many_short_lines_or_long_unicode_text() {
    let many_lines = format!(
        "{}{}",
        "   Compiling a v1.2.3\n".repeat(MAX_LINES),
        CARGO_BUILD
    );
    let large = format!("{}{}", "ข".repeat(MAX_TEXT_BYTES / 2), CARGO_BUILD);
    assert_eq!(compact("cargo", &["build"], &many_lines, false), None);
    assert_eq!(compact("cargo", &["build"], &large, false), None);
}

#[test]
fn output_is_deterministic_and_shorter_after_the_marker() {
    for &(command, args, input) in CASES {
        let first = compact(command, args, input, false).unwrap();
        let second = compact(command, args, input, false).unwrap();
        assert_eq!(first, second, "{command}");
        assert!(first.len() < input.len(), "{command}");
        assert_eq!(compact(command, args, &first, false), None, "{command}");
    }
}
