// Portions adapted from RTK CLI, Copyright 2026 RTK AI Labs (Apache-2.0).
// Pin: https://github.com/rtk-ai/rtk/tree/16b02ac8fdd8b8ea6e4b7d178d08854b772b165e
// src/cmds/git/git_cmd.rs: status hints, progress phase names, unified hunk counts.
// Adapted for strict validation of already captured output, without process or filesystem access.

use std::fmt::Write as _;

pub(super) fn compact(
    executable: &str,
    args: &[&str],
    text: &str,
    is_error: bool,
    previews: bool,
) -> Option<String> {
    let progress = matches!(
        (executable, args),
        ("git", ["push" | "pull" | "fetch", "--progress"])
    );
    let color_preview = previews && (executable, args) == ("git", &["diff", "--color=always"]);
    if is_error
        || text.len() > 128 * 1024
        || !text.ends_with('\n')
        || text.split_terminator(['\n', '\r']).take(4_097).count() > 4_096
        || text.split_terminator(['\n', '\r']).any(unsafe_line)
        || text.chars().any(|c| {
            c.is_control()
                && !match c {
                    '\n' | '\t' => true,
                    '\r' => progress,
                    '\x1b' => color_preview,
                    _ => false,
                }
        })
    {
        return None;
    }

    let output = match (executable, args) {
        ("git", ["status"]) => git_status(text),
        ("git", ["ls-tree", "-r", "--name-only", reference]) if simple_label(reference) => {
            if !text
                .lines()
                .all(|path| !path.starts_with('"') && path.split('/').all(simple_label))
            {
                return None;
            }
            fold_ls_tree_paths(text)
        }
        ("git", ["log", "--format=medium"] | ["show", "--no-patch", "--format=medium"]) => {
            git_medium(text)
        }
        ("git", ["push" | "pull" | "fetch", "--progress"]) => git_progress(text),
        (
            "rg",
            [
                "--no-config",
                "--heading",
                "--line-number",
                "--color=never",
                pat,
                root,
            ],
        ) if argument_value(pat) && argument_value(root) => rg_headings(text),
        ("grep", ["-rnH", pattern, root]) if argument_value(pattern) && argument_value(root) => {
            prefixed_matches(text)
        }
        (
            "rg",
            [
                "--no-config",
                "--with-filename",
                "--line-number",
                "--color=never",
                pattern,
                root,
            ],
        ) if argument_value(pattern) && argument_value(root) => prefixed_matches(text),
        ("find", [root, "-type", "f"]) if argument_value(root) => {
            let root = root.trim_end_matches('/');
            if !text.lines().all(|line| {
                line.strip_prefix(root).is_some_and(|path| {
                    path.strip_prefix('/')
                        .is_some_and(|path| path.split('/').all(simple_label))
                })
            }) {
                return None;
            }
            fold_ls_tree_paths(text)
        }
        ("tree", ["--charset=UTF-8"]) => tree(text),
        (
            "ls",
            [
                "-l",
                "--time-style=long-iso",
                "--color=never",
                "--quoting-style=escape",
            ],
        ) => ls_long(text),
        ("wc", [path] | ["-l", path]) if argument_value(path) => wc(text, args.len(), path),
        ("df", ["-lP"]) => df(text),
        (
            "docker",
            [
                "--host",
                "unix:///var/run/docker.sock",
                "logs",
                "--timestamps",
                name,
            ],
        ) if simple_label(name) => docker_logs(text),
        ("cat", [path]) if previews && markdown_path(path) => markdown_preview(text, false),
        ("Read", [path]) if previews && markdown_path(path) => markdown_preview(text, true),
        ("git", ["diff", "--color=always"]) if previews => git_diff_preview(text),
        _ => None,
    }?;
    (output.len() < text.len()).then_some(output)
}

fn unsafe_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    [
        "error:",
        "fatal:",
        "warning:",
        "conflict",
        "hint:",
        "remote: error:",
        "! [",
        "[output truncated",
        "[truncated",
        "... [truncated",
        "[llm-proxy ",
        "<<<<<<<",
        ">>>>>>>",
    ]
    .iter()
    .any(|prefix| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
    })
}

fn argument_value(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('-') && !value.chars().any(char::is_control)
}

fn simple_label(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn hex(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn push_line(output: &mut String, line: &str) {
    output.push_str(line);
    output.push('\n');
}

fn git_status(text: &str) -> Option<String> {
    const HINTS: &[&str] = &[
        "  (use \"git restore --staged <file>...\" to unstage)",
        "  (use \"git add <file>...\" to update what will be committed)",
        "  (use \"git restore <file>...\" to discard changes in working directory)",
        "  (use \"git add <file>...\" to include in what will be committed)",
    ];
    let mut lines = text.lines();
    let first = lines.next()?;
    if !first.strip_prefix("On branch ").is_some_and(argument_value) {
        return None;
    }
    let mut output = String::with_capacity(text.len());
    push_line(&mut output, first);
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Branch,
        Staged,
        Unstaged,
        Untracked,
        Footer,
    }
    let mut section = Section::Branch;
    let mut entries = 0;
    for line in lines {
        if line.is_empty() || (section != Section::Branch && HINTS.contains(&line)) {
            continue;
        }
        if let Some(entry) = line.strip_prefix('\t') {
            let valid = match section {
                Section::Staged | Section::Unstaged => {
                    entry.split_once(':').is_some_and(|(status, path)| {
                        matches!(
                            status,
                            "new file"
                                | "modified"
                                | "deleted"
                                | "renamed"
                                | "copied"
                                | "typechange"
                        ) && path.starts_with(' ')
                            && !path.trim().is_empty()
                    })
                }
                Section::Untracked => !entry.is_empty(),
                _ => false,
            };
            if !valid {
                return None;
            }
            entries += 1;
        } else {
            let next = match (section, line) {
                (Section::Branch, "Changes to be committed:") => Section::Staged,
                (Section::Branch | Section::Staged, "Changes not staged for commit:") => {
                    Section::Unstaged
                }
                (Section::Branch | Section::Staged | Section::Unstaged, "Untracked files:") => {
                    Section::Untracked
                }
                (Section::Branch, "nothing to commit, working tree clean")
                | (
                    Section::Unstaged | Section::Untracked,
                    "no changes added to commit (use \"git add\" and/or \"git commit -a\")"
                    | "nothing added to commit but untracked files present (use \"git add\" to track)",
                ) => Section::Footer,
                (Section::Branch, line)
                    if line
                        .strip_prefix("Your branch is up to date with '")
                        .and_then(|upstream| upstream.strip_suffix("'."))
                        .is_some_and(argument_value) =>
                {
                    Section::Branch
                }
                _ => return None,
            };
            if matches!(
                section,
                Section::Staged | Section::Unstaged | Section::Untracked
            ) && entries == 0
            {
                return None;
            }
            section = next;
            entries = 0;
        }
        push_line(&mut output, line);
    }
    // Only staged reports may legitimately end without the final status footer.
    (section == Section::Footer || (section == Section::Staged && entries != 0)).then_some(output)
}

// Recognize the stable porcelain-v1 records used by RTK's status wrapper.
// Preserve every status pair exactly; never reinterpret rename/conflict quoting.
pub(super) fn porcelain(text: &str) -> Option<String> {
    let mut text_output = String::with_capacity(text.len());
    let mut previous = None;
    for record in text.strip_suffix('\n')?.split('\n') {
        let status = record.get(..2)?;
        let path = record.get(2..)?.strip_prefix(' ')?;
        if !matches!(status, " M" | "M " | "MM" | "A " | " D" | "D " | "??")
            || !path.split('/').all(simple_label)
        {
            return None;
        }
        if previous != Some(status) {
            writeln!(text_output, "[{status}]").ok()?;
            previous = Some(status);
        }
        writeln!(text_output, "{path}").ok()?;
    }
    (text_output.len() < text.len()).then_some(text_output)
}

fn git_medium(text: &str) -> Option<String> {
    // Only drop separator lines, never indentation or bytes within commit messages.
    let mut output = String::with_capacity(text.len());
    let mut state = 0;
    for line in text.lines() {
        match (state, line) {
            (0 | 3 | 4, line)
                if line
                    .strip_prefix("commit ")
                    .is_some_and(|hash| matches!(hash.len(), 40 | 64) && hex(hash)) =>
            {
                state = 1
            }
            (1, line) if line.starts_with("Merge: ") => {}
            (1, line) if line.starts_with("Author: ") => state = 2,
            (2, line) if line.starts_with("Date:   ") => state = 3,
            (3 | 4, "") => continue,
            (3 | 4, line) if line.starts_with("    ") => state = 4,
            _ => return None,
        }
        push_line(&mut output, line);
    }
    (state == 4).then_some(output)
}

fn git_progress(text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len());
    let mut phase = None;
    for record in text.split_inclusive(['\n', '\r']) {
        let (line, terminator) = record.split_at(record.len().checked_sub(1)?);
        if let Some((label, percent, count, total)) = progress_phase(line) {
            if phase.is_some_and(
                |(previous_label, previous_percent, previous_count, previous_total)| {
                    previous_label != label
                        || previous_total != total
                        || previous_percent > percent
                        || previous_count > count
                },
            ) {
                return None;
            }
            if percent < 100 {
                phase = Some((label, percent, count, total));
                continue;
            }
            phase = None;
        } else if phase.is_some() {
            return None;
        }
        if terminator != "\n" {
            return None;
        }
        output.push_str(record);
    }
    phase.is_none().then_some(output)
}

fn progress_phase(line: &str) -> Option<(&str, u8, u64, u64)> {
    let (label, body) = line.split_once(':')?;
    if !matches!(
        label,
        "Counting objects"
            | "Compressing objects"
            | "Writing objects"
            | "Receiving objects"
            | "Resolving deltas"
    ) {
        return None;
    }
    let (pct, counts) = body.trim_start_matches(' ').split_once("% (")?;
    let (counts, suffix) = counts.split_once(')')?;
    let (count, total) = counts.split_once('/')?;
    let pct = pct.parse::<u8>().ok()?;
    let count = count.parse::<u64>().ok()?;
    let total = total.parse::<u64>().ok()?;
    match (pct, suffix.trim_end_matches(' ')) {
        (0..=99, "") if count < total => Some((label, pct, count, total)),
        (100, ", done.") if count == total && total != 0 => Some((label, pct, count, total)),
        _ => None,
    }
}

fn rg_headings(text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len());
    for block in text.strip_suffix('\n')?.split("\n\n") {
        let mut lines = block.split('\n');
        let path = lines.next()?;
        if !argument_value(path) || path.contains(':') || path.starts_with(['{', '[']) {
            return None;
        }
        push_line(&mut output, path);
        let mut previous = 0;
        for line in lines {
            let (number, _) = line.split_once(':')?;
            let number = number.parse::<usize>().ok()?;
            if number <= previous {
                return None;
            }
            previous = number;
            push_line(&mut output, line);
        }
        if previous == 0 {
            return None;
        }
    }
    Some(output)
}

// RTK search.rs groups by path; keep every line and match verbatim and only
// remove repeated path prefixes from adjacent records.
fn prefixed_matches(text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len());
    let mut previous = None;
    for line in text.lines() {
        let (path, rest) = line.split_once(':')?;
        let (number, _) = rest.split_once(':')?;
        if !path.split('/').all(simple_label) || !digits(number) {
            return None;
        }
        if previous != Some(path) {
            previous = Some(path);
            writeln!(output, "{path}:").ok()?;
        }
        writeln!(output, "  {rest}").ok()?;
    }
    Some(output)
}

fn tree(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()? != "." {
        return None;
    }
    let mut output = String::from(".\n");
    let mut depth = 0;
    let mut entries = 0_u64;
    for mut line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        let mut next_depth = 0;
        while let Some(rest) = line
            .strip_prefix("│   ")
            .or_else(|| line.strip_prefix("    "))
        {
            output.push_str(if line.starts_with('│') {
                "|   "
            } else {
                "    "
            });
            line = rest;
            next_depth += 1;
        }
        if (entries == 0 && next_depth != 0) || next_depth > depth + 1 {
            return None;
        }
        depth = next_depth;
        let (connector, path) = if let Some(path) = line.strip_prefix("├── ") {
            ("|-- ", path)
        } else {
            ("`-- ", line.strip_prefix("└── ")?)
        };
        if path.is_empty() || path.starts_with('[') || path.contains(" -> ") {
            return None;
        }
        output.push_str(connector);
        push_line(&mut output, path);
        entries += 1;
    }
    let summary = lines.next()?;
    let (dirs, files) = summary.split_once(", ")?;
    let (dirs, dirs_label) = dirs.split_once(' ')?;
    let (files, files_label) = files.split_once(' ')?;
    let dirs = dirs.parse::<u64>().ok()?;
    let files = files.parse::<u64>().ok()?;
    if dirs_label
        != if dirs == 1 {
            "directory"
        } else {
            "directories"
        }
        || files_label != if files == 1 { "file" } else { "files" }
        || dirs.checked_add(files)? != entries
        || lines.next().is_some()
    {
        return None;
    }
    output.push('\n');
    push_line(&mut output, summary);
    Some(output)
}

fn ls_long(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let total = lines.next()?;
    if !total.strip_prefix("total ").is_some_and(digits) {
        return None;
    }
    let mut output = String::with_capacity(text.len());
    push_line(&mut output, total);
    for line in lines {
        let mut rest = line;
        for i in 0..7 {
            let (field, tail) = rest.split_once(' ')?;
            let valid = match i {
                0 => {
                    field.len() == 10
                        && field.starts_with(['-', 'd'])
                        && field.as_bytes()[1..].iter().all(|b| {
                            matches!(b, b'-' | b'r' | b'w' | b'x' | b's' | b'S' | b't' | b'T')
                        })
                }
                1 | 4 => digits(field),
                2 | 3 => simple_label(field),
                5 => {
                    field.len() == 10
                        && field.as_bytes().iter().enumerate().all(|(i, b)| {
                            if matches!(i, 4 | 7) {
                                *b == b'-'
                            } else {
                                b.is_ascii_digit()
                            }
                        })
                }
                _ => {
                    field.len() == 5
                        && field.split_once(':').is_some_and(|(h, m)| {
                            h.len() == 2 && m.len() == 2 && digits(h) && digits(m)
                        })
                }
            };
            if !valid {
                return None;
            }
            output.push_str(field);
            output.push(' ');
            // After the time column, a single separator precedes the literal filename.
            rest = if i == 6 {
                tail
            } else {
                tail.trim_start_matches(' ')
            };
        }
        if rest.is_empty() || rest.contains('\t') {
            return None;
        }
        push_line(&mut output, rest);
    }
    Some(output)
}

fn wc(text: &str, argc: usize, path: &str) -> Option<String> {
    let line = text.strip_suffix('\n')?;
    let numbers = line.strip_suffix(path)?.strip_suffix(' ')?;
    let mut count = 0;
    for number in numbers.split_ascii_whitespace() {
        if !digits(number) {
            return None;
        }
        count += 1;
    }
    if line.contains('\n') || count != if argc == 1 { 3 } else { 1 } {
        return None;
    }
    Some(format!("{}\n", line.trim_start_matches(' ')))
}

fn df(text: &str) -> Option<String> {
    const HEADER: [&str; 7] = [
        "Filesystem",
        "1024-blocks",
        "Used",
        "Available",
        "Capacity",
        "Mounted",
        "on",
    ];
    let mut lines = text.lines();
    let header = lines.next()?;
    if !header.split_ascii_whitespace().eq(HEADER) {
        return None;
    }
    let mut output = String::from("Filesystem 1024-blocks Used Available Capacity Mounted on\n");
    let mut count = 0;
    for line in lines {
        let mut rest = line;
        for i in 0..5 {
            let (field, tail) = rest.split_once(' ')?;
            if !match i {
                0 => field.starts_with('/') || simple_label(field),
                1..=3 => digits(field),
                _ => field.strip_suffix('%').is_some_and(digits),
            } {
                return None;
            }
            output.push_str(field);
            output.push(' ');
            rest = tail.trim_start_matches(' ');
        }
        if !rest.starts_with('/') {
            return None;
        }
        push_line(&mut output, rest);
        count += 1;
    }
    (count > 0).then_some(output)
}

fn docker_logs(text: &str) -> Option<String> {
    // Match only nanosecond Docker UTC log timestamps and only exact adjacent records.
    let mut records = text.lines().peekable();
    let mut output = String::with_capacity(text.len());
    while let Some(line) = records.next() {
        let (time, body) = line.split_once(' ')?;
        let bytes = time.as_bytes();
        if bytes.len() != 30
            || !bytes.iter().enumerate().all(|(index, byte)| match index {
                4 | 7 => *byte == b'-',
                10 => *byte == b'T',
                13 | 16 => *byte == b':',
                19 => *byte == b'.',
                29 => *byte == b'Z',
                _ => byte.is_ascii_digit(),
            })
            || !body.strip_prefix("INFO ").is_some_and(|message| {
                let message = message.trim_start();
                message.starts_with(|c: char| c.is_alphabetic()) && !unsafe_line(message)
            })
        {
            return None;
        }
        push_line(&mut output, line);
        let mut duplicates = 0;
        while records.next_if_eq(&line).is_some() {
            duplicates += 1;
        }
        if duplicates != 0 {
            writeln!(
                output,
                "[llm-proxy: {duplicates} identical log records omitted]"
            )
            .ok()?;
        }
    }
    Some(output)
}

fn markdown_path(path: &str) -> bool {
    argument_value(path) && path.ends_with(".md")
}

fn markdown_preview(text: &str, numbered: bool) -> Option<String> {
    const KEEP: usize = 8;
    let line_count = text.lines().count();
    if line_count <= KEEP * 2 {
        return None;
    }
    let mut output = String::with_capacity(text.len());
    for (index, line) in text.lines().enumerate() {
        let body = if numbered {
            let (number, body) = line.split_once('\t')?;
            if number.trim_start_matches(' ').parse::<usize>().ok()? != index + 1 {
                return None;
            }
            body
        } else {
            line
        };
        if (index == 0 && !body.starts_with("# ")) || unsafe_line(body) {
            return None;
        }
        if index < KEEP || index >= line_count - KEEP {
            push_line(&mut output, line);
        } else if index == KEEP {
            writeln!(
                output,
                "[llm-proxy preview: {} lines omitted]",
                line_count - 2 * KEEP
            )
            .ok()?;
        }
    }
    Some(output)
}

fn git_diff_preview(text: &str) -> Option<String> {
    // Require explicit human color output and a contiguous, complete ordinary single-file hunk.
    fn file_line<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
        line.strip_prefix("\x1b[1m")?
            .strip_suffix("\x1b[m")?
            .strip_prefix(prefix)
    }
    fn range(group: &str, sign: char) -> Option<usize> {
        let range = group.strip_prefix(sign)?;
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        if !digits(start) || !digits(count) {
            return None;
        }
        count.parse().ok()
    }
    let mut lines = text.lines();
    let mut output = String::with_capacity(text.len());
    let header = lines.next()?;
    let pair = file_line(header, "diff --git a/")?;
    let (old, new) = pair.split_once(" b/")?;
    if old != new || !old.split('/').all(simple_label) {
        return None;
    }
    let index = lines.next()?;
    let (hashes, mode) = file_line(index, "index ")?.split_once(' ')?;
    let (left, right) = hashes.split_once("..")?;
    if !hex(left) || !hex(right) || !matches!(mode, "100644" | "100755") {
        return None;
    }
    let old_file = lines.next()?;
    let new_file = lines.next()?;
    if file_line(old_file, "--- a/")? != old || file_line(new_file, "+++ b/")? != new {
        return None;
    }
    let hunk = lines.next()?;
    let ranges = hunk
        .strip_prefix("\x1b[36m@@ ")?
        .strip_suffix(" @@\x1b[m")?;
    let (left, right) = ranges.split_once(' ')?;
    let mut removed = range(left, '-')?;
    let mut added = range(right, '+')?;
    for line in [header, index, old_file, new_file, hunk] {
        push_line(&mut output, line);
    }
    let mut lines = lines.peekable();
    while let Some(line) = lines.next() {
        if let Some(body) = line
            .strip_prefix(' ')
            .and_then(|line| line.strip_suffix("\x1b[m"))
        {
            if body.contains('\x1b') || unsafe_line(body) {
                return None;
            }
            removed = removed.checked_sub(1)?;
            added = added.checked_sub(1)?;
            push_line(&mut output, line);
            // Preserve the first line of a run, the last one, and all actual changes.
            let mut pending = None;
            let mut omitted = 0;
            while let Some(&next) = lines.peek() {
                let Some(body) = next
                    .strip_prefix(' ')
                    .and_then(|line| line.strip_suffix("\x1b[m"))
                else {
                    break;
                };
                if body.contains('\x1b') || unsafe_line(body) {
                    return None;
                }
                lines.next();
                if pending.replace(next).is_some() {
                    omitted += 1;
                }
                removed = removed.checked_sub(1)?;
                added = added.checked_sub(1)?;
            }
            if omitted != 0 {
                writeln!(
                    output,
                    "[llm-proxy diff preview: {omitted} context lines omitted]"
                )
                .ok()?;
            }
            if let Some(pending) = pending {
                push_line(&mut output, pending);
            }
        } else if let Some(body) = line
            .strip_prefix("\x1b[31m-")
            .and_then(|line| line.strip_suffix("\x1b[m"))
        {
            if body.contains('\x1b') || unsafe_line(body) {
                return None;
            }
            removed = removed.checked_sub(1)?;
            push_line(&mut output, line);
        } else {
            let body = line.strip_prefix("\x1b[32m+")?.strip_suffix("\x1b[m")?;
            let body = body.strip_prefix("\x1b[m\x1b[32m").unwrap_or(body);
            if body.contains('\x1b') || unsafe_line(body) {
                return None;
            }
            added = added.checked_sub(1)?;
            push_line(&mut output, line);
        }
    }
    (removed == 0 && added == 0 && output.contains("[llm-proxy diff preview:")).then_some(output)
}

// Copied unchanged from RTK git_cmd.rs at the pin above; caller restricts the input profile.
fn fold_ls_tree_paths(listing: &str) -> Option<String> {
    let body = listing.strip_suffix('\n')?;
    let mut out = String::with_capacity(listing.len());
    let mut run_dir: Option<&str> = None;
    let mut paths = 0usize;
    for path in body.split('\n') {
        if path.is_empty() || path.ends_with('/') {
            return None;
        }
        paths += 1;
        if path.starts_with('"') || path.contains(' ') {
            if run_dir.take().is_some() {
                out.push('\n');
            }
            if path.starts_with('"') {
                out.push_str(path);
            } else {
                out.push('"');
                out.push_str(path);
                out.push('"');
            }
            out.push('\n');
            continue;
        }
        let (dir, name) = match path.rfind('/') {
            Some(slash) => path.split_at(slash + 1),
            None => ("./", path),
        };
        if run_dir != Some(dir) {
            if run_dir.is_some() {
                out.push('\n');
            }
            out.push_str(dir);
            run_dir = Some(dir);
        }
        out.push(' ');
        out.push_str(name);
    }
    if run_dir.is_some() {
        out.push('\n');
    }
    (paths >= 2 && out.len() < listing.len()).then_some(out)
}

#[cfg(test)]
mod tests;
