use super::compact;

const STAGED: &str = concat!(
    "On branch main\n\n",
    "Changes to be committed:\n",
    "  (use \"git restore --staged <file>...\" to unstage)\n",
    "\tmodified:   src/đổi tên.rs\n",
);
const DOCKER: &[&str] = &[
    "--host",
    "unix:///var/run/docker.sock",
    "logs",
    "--timestamps",
    "worker",
];
const LOG: &str = "2026-11-27T01:02:03.000000000Z INFO Unicode worker is waiting for a new delivery: đã khởi tạo\n";

fn shown(executable: &str, args: &[&str], text: &str) -> String {
    compact(executable, args, text, false, false).unwrap()
}

#[test]
fn git_status_drops_only_known_hints_and_blank_lines() {
    assert_eq!(
        shown("git", &["status"], STAGED),
        "On branch main\nChanges to be committed:\n\tmodified:   src/đổi tên.rs\n"
    );
}

#[test]
fn git_status_preserves_machine_formats_and_conflict_or_unknown_status() {
    for args in [
        &["status", "--porcelain"][..],
        &["status", "-z"],
        &["status", "--short"],
        &["status", "--porcelain=v2"],
        &["-c", "status.short=true", "status"],
    ] {
        assert_eq!(compact("git", args, STAGED, false, true), None);
    }
    for text in [
        format!("{STAGED}\nUnmerged paths:\n\tboth modified: merge.rs\n"),
        format!("{STAGED}\nwarning: index changed\n"),
        format!("{STAGED}\nChanges not staged for commit:\n\tmodified:   change.rs\n"),
        "On branch main\n\nYour branch is up to date with 'origin/main'.\n".into(),
    ] {
        assert_eq!(compact("git", &["status"], &text, false, true), None);
    }
}

#[test]
fn git_medium_log_and_show_preserve_metadata_and_message_spacing() {
    let text = "commit 0123456789012345678901234567890123456789\nAuthor: Tên <test@example.invalid>\nDate:   Thu Nov 27 01:02:03 2026 +0000\n\n    subject\n    \n    body\n";
    for args in [
        &["log", "--format=medium"][..],
        &["show", "--no-patch", "--format=medium"],
    ] {
        assert_eq!(shown("git", args, text), text.replace("\n\n", "\n"));
    }
    for args in [
        &["log", "--pretty=%H"][..],
        &["show", "--format=medium"],
        &["log", "--raw"],
    ] {
        assert_eq!(compact("git", args, text, false, true), None);
    }
    let bad = text.replace("    body\n", "diff --git a/x b/x\n");
    assert_eq!(
        compact("git", &["log", "--format=medium"], &bad, false, false),
        None
    );
}

#[test]
fn git_progress_only_removes_intermediate_records_with_confirmed_end() {
    let start = "Counting objects:  10% (1/10)\nCounting objects:  20% (2/10)\n";
    let end = "Counting objects: 100% (10/10), done.\n   deadbeef..1234567 main -> main\n";
    for subcommand in ["push", "pull", "fetch"] {
        let args = [subcommand, "--progress"];
        assert_eq!(shown("git", &args, &format!("{start}{end}")), end);
        assert_eq!(compact("git", &args, start, false, true), None);
        assert_eq!(
            compact(
                "git",
                &args,
                &format!("{start}{end} ! [rejected] main -> main\n"),
                false,
                true
            ),
            None
        );
    }
    assert_eq!(
        compact(
            "git",
            &["push", "--porcelain"],
            &format!("{start}{end}"),
            false,
            true
        ),
        None
    );
}

#[test]
fn rg_preserves_every_match_and_its_location() {
    let args = [
        "--no-config",
        "--heading",
        "--line-number",
        "--color=never",
        "test",
        "src",
    ];
    let raw = "src/đổi tên.rs\n1:test one\n14:test two\n\nsrc/b.rs\n2:test three\n";
    assert_eq!(shown("rg", &args, raw), raw.replace("\n\n", "\n"));
    assert_eq!(
        compact("rg", &["--json", "test", "src"], raw, false, true),
        None
    );
    assert_eq!(
        compact("rg", &args, &raw.replace("14:", "1:"), false, false),
        None
    );
    assert_eq!(
        compact("rg", &args, &raw.replace("14:", "14-"), false, false),
        None
    );
}

#[test]
fn tree_preserves_paths_structure_and_counts_and_refuses_missing_records() {
    let text = ".\n├── directory\n│   └── a file\n└── tên.rs\n\n1 directory, 2 files\n";
    assert_eq!(
        shown("tree", &["--charset=UTF-8"], text),
        ".\n|-- directory\n|   `-- a file\n`-- tên.rs\n\n1 directory, 2 files\n"
    );
    assert_eq!(
        compact(
            "tree",
            &["--charset=UTF-8"],
            &text.replace("2 files", "3 files"),
            false,
            false
        ),
        None
    );
    assert_eq!(compact("tree", &["-J"], text, false, true), None);
}

#[test]
fn wc_keeps_verbatim_unicode_paths_and_all_requested_columns() {
    assert_eq!(
        shown("wc", &["some file.đ"], "    59   90 1234 some file.đ\n"),
        "59   90 1234 some file.đ\n"
    );
    assert_eq!(
        shown("wc", &["-l", "some file.đ"], "   59 some file.đ\n"),
        "59 some file.đ\n"
    );
    assert_eq!(compact("wc", &["-l", "x"], "  1 2 x\n", false, true), None);
    assert_eq!(compact("wc", &["-l", "x"], "1 x\n", false, true), None);
}

#[test]
fn df_keeps_values_and_mount_names() {
    let text = "Filesystem    1024-blocks    Used    Available    Capacity    Mounted on\n/dev/a     950    25    925    3%     /mnt/đổi tên\ntmpfs    0   0   0   0%      /\n";
    assert_eq!(
        shown("df", &["-lP"], text),
        "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/a 950 25 925 3% /mnt/đổi tên\ntmpfs 0 0 0 0% /\n"
    );
    assert_eq!(compact("df", &["--output"], text, false, false), None);
    assert_eq!(
        compact(
            "df",
            &["-lP"],
            &text.replace("925", "unknown"),
            false,
            false
        ),
        None
    );
}

#[test]
fn docker_local_logs_fold_only_exact_adjacent_records() {
    let other = LOG.replace("000000000Z", "000000001Z");
    let text = format!("{LOG}{LOG}{other}{LOG}{LOG}{LOG}");
    let expected = format!(
        "{LOG}[llm-proxy: 1 identical log records omitted]\n{other}{LOG}[llm-proxy: 2 identical log records omitted]\n"
    );
    assert_eq!(shown("docker", DOCKER, &text), expected);
    assert_eq!(
        compact("docker", DOCKER, &text, false, true),
        Some(expected)
    );
    for args in [
        &["logs", "--timestamps", "worker"][..],
        &["--host", "ssh://host", "logs", "--timestamps", "worker"],
        &["--context", "default", "logs", "--timestamps", "worker"],
    ] {
        assert_eq!(compact("docker", args, &text, false, true), None);
    }
    for suffix in [
        "error: missing container\n",
        "stack trace\n",
        "2026-11-27T01:02:03.000000000Z {\"value\":1}\n",
    ] {
        assert_eq!(
            compact("docker", DOCKER, &format!("{text}{suffix}"), false, false),
            None
        );
    }
}

#[test]
fn git_terminal_progress_handles_carriage_returns_but_not_ambiguous_records() {
    let initial = "Counting objects:  20% (2/10)      \rCounting objects:  30% (3/10)\r";
    let done = "Counting objects: 100% (10/10), done.\nTo origin\n";
    let args = ["push", "--progress"];
    let text = format!("{initial}{done}");
    assert_eq!(shown("git", &args, &text), done);
    assert_eq!(
        compact("git", &args, &text.replace("3/10", "3/11"), false, false),
        None
    );
    assert_eq!(
        compact("git", &args, &text.replace("30%", "10%"), false, false),
        None
    );
    assert_eq!(
        compact(
            "git",
            &args,
            &text.replace("To origin\n", "To origin\r\n"),
            false,
            false
        ),
        None
    );
}

#[test]
fn explicit_long_ls_keeps_columns_timestamp_and_filename_bytes() {
    let args = [
        "-l",
        "--time-style=long-iso",
        "--color=never",
        "--quoting-style=escape",
    ];
    let raw = "total 40\n-rw-r--r--  1 long  group    90 2026-11-27 07:30  đổi tên\ndrwxr-xr-x  3 long  group  4096 2026-11-26 18:37 path\\npart\n";
    assert_eq!(
        shown("ls", &args, raw),
        "total 40\n-rw-r--r-- 1 long group 90 2026-11-27 07:30  đổi tên\ndrwxr-xr-x 3 long group 4096 2026-11-26 18:37 path\\npart\n"
    );
    assert_eq!(compact("ls", &["-l"], raw, false, false), None);
    assert_eq!(
        compact("ls", &args, &raw.replace("drwx", "lrwx"), false, false),
        None
    );
}

fn markdown() -> String {
    let mut raw = String::from("# Tên chương\n");
    for i in 2..=22 {
        raw.push_str(&format!(
            "Paragraph {i}: Unicode — văn bản dùng làm dữ liệu mẫu.\n"
        ));
    }
    raw
}

#[test]
fn cat_and_native_read_only_preview_when_enabled_and_recognized() {
    let raw = markdown();
    let numbered = raw
        .lines()
        .enumerate()
        .map(|(i, line)| format!("    {}\t{line}\n", i + 1))
        .collect::<String>();
    for (command, text) in [("cat", raw.as_str()), ("Read", numbered.as_str())] {
        assert_eq!(compact(command, &["chapter.md"], text, false, false), None);
        let result = compact(command, &["chapter.md"], text, false, true).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            result,
            format!(
                "{}\n[llm-proxy preview: 6 lines omitted]\n{}\n",
                lines[..8].join("\n"),
                lines[14..].join("\n")
            )
        );
    }
    for (command, args) in [
        ("cat", &["chapter.json"][..]),
        ("cat", &["-n", "chapter.md"]),
        ("Read", &["chapter.md", "2"]),
        ("head", &["-n", "22", "chapter.md"]),
        ("tail", &["-n", "22", "chapter.md"]),
        ("jq", &[".", "chapter.json"]),
    ] {
        assert_eq!(compact(command, args, &raw, false, true), None);
    }
    assert_eq!(
        compact(
            "Read",
            &["chapter.md"],
            &numbered.replace(" 11\t", " 13\t"),
            false,
            true
        ),
        None
    );
    assert_eq!(
        compact(
            "cat",
            &["chapter.md"],
            &raw.replace("Paragraph 10:", "[output truncated]"),
            false,
            true
        ),
        None
    );
}

fn colored_patch() -> String {
    let header = concat!(
        "\x1b[1mdiff --git a/f.txt b/f.txt\x1b[m\n",
        "\x1b[1mindex de98044..7be73ce 100644\x1b[m\n",
        "\x1b[1m--- a/f.txt\x1b[m\n",
        "\x1b[1m+++ b/f.txt\x1b[m\n",
        "\x1b[36m@@ -1,5 +1,5 @@\x1b[m\n",
    );
    format!(
        "{header} adjacent الأولى\x1b[m\n {}\x1b[m\n adjacent الثانية\x1b[m\n\x1b[31m-b\x1b[m\n\x1b[32m+\x1b[m\x1b[32mB\x1b[m\n c\x1b[m\n",
        "Long context text to exercise selective omission".repeat(3)
    )
}

#[test]
fn git_diff_preview_keeps_changes_hunk_counts_and_paths() {
    let raw = colored_patch();
    let args = ["diff", "--color=always"];
    let expected = raw
        .lines()
        .map(|line| {
            if line.starts_with(" Long context") {
                "[llm-proxy diff preview: 1 context lines omitted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(compact("git", &args, &raw, false, true), Some(expected));
    assert_eq!(compact("git", &args, &raw, false, false), None);
    assert_eq!(compact("git", &["diff"], &raw, false, true), None);
    assert_eq!(
        compact("git", &["diff", "--binary"], &raw, false, true),
        None
    );
    assert_eq!(
        compact("git", &args, &raw.replace("+1,5", "+1,6"), false, true),
        None
    );
    assert_eq!(
        compact(
            "git",
            &args,
            &raw.replace("adjacent الأولى", "<<<<<<< HEAD"),
            false,
            true
        ),
        None
    );
}

#[test]
fn errors_controls_incomplete_and_over_bound_outputs_pass_through() {
    assert_eq!(compact("git", &["status"], STAGED, true, true), None);
    for text in [
        STAGED.trim_end().to_string(),
        STAGED.replace("main", "main\0"),
        STAGED.replace('\n', "\r\n"),
        STAGED.replace("src/", "\x1b[1msrc/"),
        format!("{STAGED}{}", "\n".repeat(4097)),
        format!("{STAGED}{}\n", "a".repeat(128 * 1024)),
    ] {
        assert_eq!(compact("git", &["status"], &text, false, true), None);
    }
}

#[test]
fn commands_without_a_proven_lossless_format_remain_unchanged() {
    for (command, args) in [
        ("git", &["ls-tree", "--name-only", "HEAD"][..]),
        ("git", &["branch"]),
        ("git", &["stash", "list"]),
        ("git", &["worktree", "list"]),
        ("grep", &["-n", "test", "file"]),
        ("find", &["."]),
        ("ls", &["-1"]),
        ("docker", &["ps"]),
        ("psql", &["-h", "127.0.0.1"]),
        ("curl", &["http://127.0.0.1/"]),
        ("env", &[]),
        ("systemctl", &["status", "example"]),
        ("jj", &["status"]),
    ] {
        assert_eq!(compact(command, args, STAGED, false, true), None);
    }
}
