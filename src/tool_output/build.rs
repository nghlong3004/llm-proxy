//! Conservative, text-only build and package progress filters.
//!
//! Format provenance: Apache-2.0 RTK CLI, copyright 2026 RTK AI Labs, commit
//! 16b02ac8fdd8b8ea6e4b7d178d08854b772b165e (rtk-ai/rtk).
//! Independently implemented from the CLI output examples in `src/cmds/rust/cargo_cmd.rs`,
//! `src/cmds/js/{next,pnpm}_cmd.rs`, `src/filters/{basedpyright,pre-commit,quarto-render}.toml`,
//! and `tests/fixtures/{gradlew_build_raw.txt,mvn_install_slice_raw.txt,ng_build/}`.
//! No RTK implementation, fixture files, engine or daemon code is copied.

const MAX_TEXT_BYTES: usize = 128 * 1024;
const MAX_LINES: usize = 4096;
const MARKER: &str = "[compacted: progress]\n";

/// Arguments exclude the executable; only fixture-backed invocations are matched.
/// `None` means retain the entire input verbatim, including on ambiguity.
pub(super) fn compact(
    executable: &str,
    args: &[&str],
    text: &str,
    is_error: bool,
) -> Option<String> {
    if is_error
        || args.len() > 8
        || !matches!(
            executable,
            "cargo"
                | "gradle"
                | "gradlew"
                | "./gradlew"
                | "mvn"
                | "mvnw"
                | "./mvnw"
                | "pnpm"
                | "next"
                | "ng"
                | "basedpyright"
                | "pre-commit"
                | "quarto"
        )
        || text.len() > MAX_TEXT_BYTES
        || !text.ends_with('\n')
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return None;
    }
    let lines: Vec<_> = text.split_inclusive('\n').take(MAX_LINES + 1).collect();
    if lines.len() > MAX_LINES {
        return None;
    }
    let result = match (executable, args) {
        ("cargo", [sub @ ("build" | "check" | "clippy"), flags @ ..])
            if flags.iter().all(|flag| {
                matches!(
                    *flag,
                    "--locked" | "--offline" | "--all-targets" | "--all-features" | "--release"
                )
            }) =>
        {
            cargo(&lines, false, sub)
        }
        ("cargo", ["install", name]) if identifier(name) => cargo(&lines, true, "install"),
        ("gradle" | "gradlew" | "./gradlew", ["build"] | ["build", "--console=plain"]) => {
            gradle(&lines)
        }
        ("mvn" | "mvnw" | "./mvnw", ["install"]) => maven(&lines),
        ("pnpm", ["install"]) => pnpm(&lines),
        ("next", ["build"]) => next(&lines),
        ("ng", ["build"]) => angular(&lines),
        ("basedpyright", ["--verbose"]) => basedpyright(&lines),
        ("pre-commit", ["run"] | ["run", "--all-files"]) => pre_commit(&lines),
        ("quarto", ["render", path]) if path.ends_with(".qmd") && !path.starts_with('-') => {
            quarto(&lines)
        }
        _ => None,
    }?;
    (result.len() < text.len()).then_some(result)
}

fn bare(line: &str) -> &str {
    // split_inclusive above yields only LF-terminated lines.
    line.strip_suffix('\n').unwrap_or(line)
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn identifier(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn version(value: &str) -> bool {
    let Some((main, _)) = value.split_once('.') else {
        return false;
    };
    digits(main)
        && value.ends_with(|ch: char| ch.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

fn cargo_record(value: &str) -> bool {
    let Some((name, rest)) = value.split_once(" v") else {
        return false;
    };
    if !identifier(name) {
        return false;
    }
    if let Some((revision, path)) = rest.split_once(" (") {
        version(revision) && path.starts_with('/') && path.ends_with(')')
    } else {
        version(rest)
    }
}

fn cargo_status(line: &str, build_only: bool) -> Option<(&'static str, &str)> {
    let prefixes = ["   Compiling ", "    Checking ", "  Downloaded "];
    let (prefix, details) = prefixes.iter().find_map(|prefix| {
        line.strip_prefix(prefix)
            .filter(|details| cargo_record(bare(details)))
            .map(|details| (*prefix, details))
    })?;
    (!build_only || prefix != "  Downloaded ").then_some((prefix, details))
}

fn cargo(lines: &[&str], install: bool, subcommand: &str) -> Option<String> {
    let finished = |line: &str| {
        let Some((profile, duration)) = bare(line)
            .strip_prefix("    Finished ")
            .and_then(|tail| tail.split_once(" target(s) in "))
        else {
            return false;
        };
        !profile.is_empty() && duration.ends_with('s')
    };
    let tail = *lines.last()?;
    let prefix = if install {
        // Require both Cargo's installation header and final package action.
        let package = bare(lines.first()?).strip_prefix("  Installing ")?;
        let (through_finish, action) =
            lines.split_at(lines.iter().position(|line| finished(line))? + 1);
        if !cargo_record(package)
            || !matches!(action, [_, result] if result.starts_with("   Installed package `")
                || result.starts_with("   Replaced package `"))
        {
            return None;
        }
        through_finish
            .iter()
            .skip(1)
            .take_while(|line| {
                **line == "  Downloading crates ...\n" || cargo_status(line, false).is_some()
            })
            .count()
            + 1
    } else {
        if !finished(tail) {
            return None;
        }
        lines
            .iter()
            .take_while(|line| cargo_status(line, true).is_some())
            .count()
    };
    let start = usize::from(install);
    fold_runs(lines, start..prefix, |line| {
        let (prefix, detail) = cargo_status(line, !install)?;
        let label = match prefix {
            "   Compiling " if subcommand != "check" => "Cargo compiling",
            "    Checking " => "Cargo checking",
            "  Downloaded " => "Cargo downloaded",
            _ => return None,
        };
        Some((label, detail))
    })
}

fn fold_runs(
    lines: &[&str],
    scan: std::ops::Range<usize>,
    classify: impl for<'a> Fn(&'a str) -> Option<(&'static str, &'a str)>,
) -> Option<String> {
    let mut result = String::new();
    let mut written = 0;
    let mut index = scan.start;
    while index < scan.end {
        let Some((label, detail)) = classify(lines[index]) else {
            index += 1;
            continue;
        };
        let remaining = &lines[index + 1..scan.end];
        let (count, savings) = remaining
            .iter()
            .map_while(|line| {
                classify(line)
                    .filter(|(kind, _)| *kind == label)
                    .map(|(_, detail)| line.len() - detail.len())
            })
            .fold(
                (1, lines[index].len() - detail.len()),
                |(count, savings), removed| (count + 1, savings + removed),
            );
        let end = index + count;
        let marker = format!("[compacted: {label}]\n");
        if savings > marker.len() {
            for line in &lines[written..index] {
                result.push_str(line);
            }
            result.push_str(&marker);
            for line in &lines[index..end] {
                result.push_str(classify(line)?.1);
            }
            written = end;
        }
        index = end;
    }
    if written == 0 {
        return None;
    }
    for line in &lines[written..] {
        result.push_str(line);
    }
    Some(result)
}

fn gradle_status(line: &str) -> Option<(&'static str, &str)> {
    // Keep the task+status verbatim; only the repeated Gradle prefix is removed.
    let detail = line.strip_prefix("> Task ")?;
    let (task, status) = bare(detail).split_once(' ')?;
    let label = match status {
        "UP-TO-DATE" => "Gradle up-to-date tasks",
        "NO-SOURCE" => "Gradle no-source tasks",
        _ => return None,
    };
    let task = task.strip_prefix(':')?;
    task.split(':').all(identifier).then_some((label, detail))
}

fn gradle(lines: &[&str]) -> Option<String> {
    let [.., summary, actions] = lines else {
        return None;
    };
    let (count, statuses) = bare(actions).split_once(" actionable tasks: ")?;
    if !digits(count) || statuses.is_empty() || !summary.starts_with("BUILD SUCCESSFUL in ") {
        return None;
    }
    let has_daemon_header =
        lines.first() == Some(&"Starting a Gradle Daemon (subsequent builds will be faster)\n");
    let start = lines.iter().take_while(|line| {
        matches!(**line, "\n" | "Starting a Gradle Daemon (subsequent builds will be faster)\n")
        || (has_daemon_header && **line == "Daemon will be stopped at the end of the build after running out of JVM memory\n")
        || line.strip_prefix("> Configure project :").is_some_and(|project| {
            bare(project).split(':').all(identifier)
        })
    }).count();
    let end = start
        + lines[start..]
            .iter()
            .take_while(|line| gradle_status(line).is_some())
            .count();
    fold_runs(lines, start..end, gradle_status)
}

fn maven(lines: &[&str]) -> Option<String> {
    const DIVIDER: &str =
        "[INFO] ------------------------------------------------------------------------\n";
    let [
        "[INFO] Scanning for projects...\n",
        ..,
        stop,
        "[INFO] BUILD SUCCESS\n",
        divider,
        time,
        finish,
        last,
    ] = lines
    else {
        return None;
    };
    if *stop != DIVIDER
        || *divider != DIVIDER
        || *last != DIVIDER
        || !time.starts_with("[INFO] Total time: ")
        || !finish.starts_with("[INFO] Finished at: ")
    {
        return None;
    }
    // Only alter the fixed Maven startup line and its adjacent optional divider.
    let skip = usize::from(lines.get(1) == Some(&DIVIDER)) + 1;
    replace(lines, 0..skip)
}

fn pnpm_progress(line: &str) -> Option<bool> {
    let (counters, done) = match line.strip_suffix(", done") {
        Some(counters) => (counters, true),
        None => (line, false),
    };
    let (resolved, rest) = counters
        .strip_prefix("Progress: resolved ")?
        .split_once(", reused ")?;
    let (reused, rest) = rest.split_once(", downloaded ")?;
    let (downloaded, added) = rest.split_once(", added ")?;
    [resolved, reused, downloaded, added]
        .into_iter()
        .all(digits)
        .then_some(done)
}

fn pnpm(lines: &[&str]) -> Option<String> {
    let final_line = bare(lines.last()?);
    let (duration, version_str) = final_line
        .strip_prefix("Done in ")?
        .split_once(" using pnpm v")?;
    if duration.is_empty() || !version(version_str) {
        return None;
    }
    let mut index = 0;
    while matches!(
        lines.get(index).map(|line| pnpm_progress(bare(line))),
        Some(Some(false))
    ) {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    let package_count = bare(lines.get(index)?).strip_prefix("Packages: +")?;
    let bar = bare(lines.get(index + 1)?);
    if !digits(package_count) || bar.is_empty() || !bar.bytes().all(|byte| byte == b'+') {
        return None;
    }
    lines[index + 2..]
        .iter()
        .map_while(|line| pnpm_progress(bare(line)))
        .find(|done| *done)?;
    replace(lines, 0..index)
}

fn next(lines: &[&str]) -> Option<String> {
    let start = usize::from(lines.first()? == &"\n");
    let [
        heading,
        "\n",
        "   Creating an optimized production build ...\n",
        "✓ Compiled successfully\n",
        "✓ Linting and checking validity of types\n",
        "✓ Collecting page data\n",
        report @ ..,
    ] = &lines[start..]
    else {
        return None;
    };
    if !version(bare(heading).strip_prefix("   ▲ Next.js ")?)
        || !report.iter().any(|line| line.starts_with("Route (app) "))
        || !report.last()?.starts_with("✓ Built in ")
    {
        return None;
    }
    replace(lines, start + 4..start + 6)
}

fn angular(lines: &[&str]) -> Option<String> {
    let [
        "❯ Building...\n",
        "✔ Building...\n",
        table,
        report @ ..,
        location,
    ] = lines.strip_suffix(&["\n"]).unwrap_or(lines)
    else {
        return None;
    };
    if !table.starts_with("Initial chunk files |")
        || !report
            .iter()
            .any(|line| line.starts_with("Application bundle generation complete. ["))
        || !location.starts_with("Output location: ")
    {
        return None;
    }
    replace(lines, 0..2)
}

fn basedpyright(lines: &[&str]) -> Option<String> {
    let [header, "Searching for source files\n", found, .., summary] = lines else {
        return None;
    };
    let (files, suffix) = bare(found)
        .strip_prefix("Found ")?
        .split_once(" source file")?;
    let [errors, warnings, information] = bare(summary)
        .split(", ")
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    let count = |part: &str, singular: &str| {
        part.strip_suffix('s')
            .unwrap_or(part)
            .strip_suffix(singular)
            .is_some_and(digits)
    };
    if !version(bare(header).strip_prefix("basedpyright ")?)
        || !digits(files)
        || !matches!(suffix, "s" | "")
        || !count(errors, " error")
        || !count(warnings, " warning")
        || !count(information, " information")
    {
        return None;
    }
    replace(lines, 1..2)
}

fn pre_commit(lines: &[&str]) -> Option<String> {
    let [
        environment,
        "[INFO] Once installed this environment will be reused.\n",
        rest @ ..,
    ] = lines
    else {
        return None;
    };
    let repo = bare(environment)
        .strip_prefix("[INFO] Installing environment for https://")?
        .strip_suffix('.')?;
    if !repo.split_once('/').is_some_and(|(host, path)| {
        !host.is_empty() && !path.is_empty() && !repo.contains(char::is_whitespace)
    }) {
        return None;
    }
    let extra = usize::from(rest.first() == Some(&"[INFO] This may take a few minutes...\n"));
    let (hook, status) = bare(rest.get(extra)?).rsplit_once("........")?;
    if hook.is_empty() || !matches!(status, "Passed" | "Failed" | "Skipped") {
        return None;
    }
    replace(lines, 1..2 + extra)
}

fn quarto(lines: &[&str]) -> Option<String> {
    let [
        start,
        "  Validating schema\n",
        "  Resolving resources\n",
        "pandoc to html5\n",
        ..,
        artifact,
    ] = lines
    else {
        return None;
    };
    if !bare(start)
        .strip_prefix("processing file: ")?
        .ends_with(".qmd")
        || bare(artifact).strip_prefix("Output created: ")?.is_empty()
    {
        return None;
    }
    replace(lines, 1..3)
}

fn replace(lines: &[&str], omit: std::ops::Range<usize>) -> Option<String> {
    if lines[omit.clone()]
        .iter()
        .map(|line| line.len())
        .sum::<usize>()
        <= MARKER.len()
    {
        return None;
    }
    let mut result = lines[..omit.start].concat();
    result.push_str(MARKER);
    result.extend(lines[omit.end..].iter().copied());
    Some(result)
}

#[cfg(test)]
mod tests;
