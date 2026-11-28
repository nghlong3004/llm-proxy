// Portions adapted from RTK (https://github.com/rtk-ai/rtk), commit 16b02ac8.
// Copyright 2026 RTK AI Labs
// SPDX-License-Identifier: Apache-2.0
// Modified: remove only recognized progress records; keep original summaries,
// failure blocks, and all unrecognized text. No subprocess or JSON reporter.

pub(super) fn compact(
    executable: &str,
    args: &[&str],
    text: &str,
    is_error: bool,
) -> Option<String> {
    // Cursor updates and styled output are not part of these plain-text grammars.
    if text.len() > 4 * 1024 * 1024
        || text.bytes().enumerate().any(|(index, byte)| {
            byte.is_ascii_control()
                && !matches!(byte, b'\n' | b'\t')
                && !(byte == b'\r' && text.as_bytes().get(index + 1) == Some(&b'\n'))
        })
    {
        return None;
    }

    let name = executable.rsplit('/').next()?;
    match (name, args) {
        ("cargo", ["test", ..])
            if !args.iter().any(|arg| {
                matches!(
                    *arg,
                    "--nocapture" | "--no-capture" | "--show-output" | "--list"
                ) || arg.starts_with("--format")
            }) =>
        {
            cargo(text)
        }
        ("cargo", ["nextest", "run", ..])
            if !args.iter().any(|arg| {
                matches!(*arg, "--no-capture" | "--nocapture")
                    || arg.starts_with("--message-format")
            }) =>
        {
            nextest(text)
        }
        ("pytest", _) | ("python" | "python3", ["-m", "pytest", ..])
            if !args.iter().any(|arg| {
                matches!(
                    *arg,
                    "-s" | "--capture" | "--capture=no" | "--capture=tee-sys"
                ) || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('s'))
            }) =>
        {
            pytest(text)
        }
        (_, _) if is_error => None,
        ("npm" | "pnpm", ["test"]) => package_test(text),
        ("go", ["test", ..]) => go(text),
        ("jest", _) => jest(text),
        ("vitest", ["run", ..]) => vitest(text),
        ("playwright", ["test", ..]) => playwright(text),
        ("bun", ["test", ..]) => bun(text),
        ("deno", ["test", ..]) => deno(text),
        ("gradle" | "gradlew", _) if args.iter().any(|arg| gradle_task(arg)) => gradle(text),
        ("mvn" | "mvnw", _)
            if args
                .iter()
                .any(|arg| matches!(*arg, "test" | "integration-test")) =>
        {
            maven(text)
        }
        ("sbt", _)
            if args.iter().any(|arg| {
                matches!(
                    *arg,
                    "test" | "it:test" | "Test / test" | "IntegrationTest / test"
                ) || arg.starts_with("testOnly ")
            }) =>
        {
            sbt(text)
        }
        _ => None,
    }
}

// Accept only an exact script banner; commands and arguments are never inferred
// from arbitrary progress lines in the body or read from package.json.
fn package_test(text: &str) -> Option<String> {
    let text_start = text.strip_prefix('\n').unwrap_or(text);
    let (header, remaining) = text_start.split_once('\n')?;
    let package = line_body(header).strip_prefix("> ")?;
    let (package, event) = package.split_once(' ')?;
    if event.split(' ').next()? != "test" || !package.contains('@') {
        return None;
    }
    let (command, body) = remaining.split_once('\n')?;
    let command = command.strip_prefix("> ")?;
    let filtered = match command {
        "jest" | "jest --runInBand" => jest(body),
        "vitest run" => vitest(body),
        "playwright test --reporter=list" => playwright(body),
        _ => None,
    }?;
    Some(format!("{}{filtered}", &text[..text.len() - body.len()]))
}

// Decide on newline-free views, but copy retained slices verbatim (including CRLF).
fn omit(text: &str, mut skip: impl FnMut(&str, Option<&str>) -> bool) -> Option<String> {
    let mut lines = text.split_inclusive('\n').peekable();
    let mut output = String::new();
    let mut copied = 0;
    let mut offset = 0;
    while let Some(raw) = lines.next() {
        if skip(line_body(raw), lines.peek().map(|next| line_body(next))) {
            output.push_str(&text[copied..offset]);
            copied = offset + raw.len();
        }
        offset += raw.len();
    }
    (copied != 0).then(|| {
        output.push_str(&text[copied..]);
        output
    })
}

fn line_body(raw: &str) -> &str {
    raw.strip_suffix('\n')
        .map_or(raw, |line| line.strip_suffix('\r').unwrap_or(line))
}

fn number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn decimal(value: &str) -> bool {
    value.split_once('.').map_or_else(
        || number(value),
        |(whole, fraction)| number(whole) && number(fraction),
    )
}

fn duration(value: &str) -> bool {
    ["µs", "ns", "ms", "s", "m"]
        .into_iter()
        .find_map(|unit| value.strip_suffix(unit))
        .is_some_and(decimal)
}

fn counted(value: &str, suffix: &str) -> bool {
    value.strip_suffix(suffix).is_some_and(number)
}

fn timed(value: &str, delimiter: &str, end: char) -> bool {
    value
        .strip_suffix(end)
        .and_then(|line| line.rsplit_once(delimiter))
        .is_some_and(|(name, elapsed)| !name.is_empty() && duration(elapsed))
}

// RTK cargo_cmd.rs: unlike should_skip, only recognize run/progress rows in a
// libtest run, and permanently stop removing rows once a diagnostic can start.
fn cargo_result(line: &str) -> bool {
    let Some((status, counts)) = line
        .strip_prefix("test result: ")
        .and_then(|rest| rest.split_once(". "))
    else {
        return false;
    };
    let mut counts = counts.split("; ");
    matches!(status, "ok" | "FAILED")
        && [
            " passed",
            " failed",
            " ignored",
            " measured",
            " filtered out",
        ]
        .into_iter()
        .all(|suffix| counts.next().is_some_and(|value| counted(value, suffix)))
        && counts.next().is_none_or(|value| {
            value.strip_prefix("finished in ").is_some_and(duration) && counts.next().is_none()
        })
}

fn cargo_run(line: &str) -> bool {
    line.strip_prefix("running ")
        .is_some_and(|count| counted(count, " test") || counted(count, " tests"))
}

fn cargo_pass(line: &str) -> bool {
    line.strip_prefix("test ")
        .and_then(|name| name.strip_suffix(" ... ok"))
        .is_some_and(|name| !name.trim().is_empty())
}

fn cargo(text: &str) -> Option<String> {
    if !text.lines().any(cargo_result) {
        return None;
    }
    let mut active = false;
    let mut protected = false;
    omit(text, |line, _| {
        if protected {
            return false;
        }
        if matches!(line, "failures:" | "successes:")
            || line.starts_with("---- ")
            || (line.starts_with("test ") && line.ends_with(" ... FAILED"))
        {
            protected = true;
            return false;
        }
        if cargo_result(line) {
            active = false;
        } else if !active && cargo_run(line) {
            active = true;
            return true;
        } else if active && cargo_pass(line) {
            return true;
        } else if active && !line.is_empty() {
            // Ignored cases, dot mode, and uncaptured text may interleave. Keep
            // everything after an unrecognized row, even a summary-shaped line.
            protected = true;
        }
        false
    })
}

// RTK cargo_cmd.rs nextest status rows; do not merge attempts or trim their logs.
fn nextest(text: &str) -> Option<String> {
    if !text.lines().any(|line| {
        line.trim_start()
            .strip_prefix("Summary [")
            .and_then(|value| value.split_once("] "))
            .is_some_and(|(elapsed, result)| {
                duration(elapsed.trim())
                    && result.split_once(" run: ").is_some_and(|(count, cases)| {
                        (counted(count, " tests") || counted(count, " test"))
                            && cases.split_once(" passed").is_some_and(|(n, _)| number(n))
                    })
            })
    }) {
        return None;
    }
    let mut active = false;
    let mut protected = false;
    omit(text, |line, _| {
        if protected {
            return false;
        }
        let trimmed = line.trim_start();
        if !active {
            active = trimmed
                .strip_prefix("Starting ")
                .and_then(|value| value.split_once(" across "))
                .is_some_and(|(count, _)| counted(count, " tests") || counted(count, " test"));
        } else if line != trimmed
            && trimmed.strip_prefix("PASS [").is_some_and(|rest| {
                rest.split_once("] ")
                    .is_some_and(|(time, name)| duration(time.trim()) && !name.trim().is_empty())
            })
        {
            return true;
        } else if !trimmed.is_empty() {
            protected = true;
        }
        false
    })
}

// RTK pytest_cmd.rs: require a native test summary, not any `in <seconds>` line.
fn pytest(text: &str) -> Option<String> {
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let (counts, elapsed) = last.trim_matches('=').trim().rsplit_once(" in ")?;
    if !duration(elapsed)
        || !counts.split(", ").all(|entry| {
            [
                " passed",
                " failed",
                " skipped",
                " deselected",
                " xfailed",
                " xpassed",
                " warning",
                " warnings",
                " error",
                " errors",
            ]
            .into_iter()
            .any(|status| counted(entry, status))
        })
    {
        return None;
    }
    let mut protected = false;
    omit(text, |line, _| {
        if line.starts_with("===") && !line.contains("test session starts") {
            protected = true;
        }
        if protected {
            return false;
        }
        let Some((row, percent)) = line.rsplit_once('[') else {
            return false;
        };
        let row = row.trim_end();
        !row.is_empty()
            && row.len() <= 100
            && row.bytes().all(|byte| byte == b'.')
            && percent
                .strip_suffix("%]")
                .and_then(|value| value.trim_start().parse::<u8>().ok())
                .is_some_and(|percent| percent <= 100)
    })
}

// RTK go_cmd.rs consumes JSON events. For native text only an adjacent matching
// RUN/PASS pair with no intervening test output qualifies for removal.
fn go(text: &str) -> Option<String> {
    if !text.lines().any(|line| {
        line.strip_prefix("ok\t")
            .and_then(|row| row.trim_start().split_once('\t'))
            .is_some_and(|(package, elapsed)| !package.is_empty() && duration(elapsed.trim()))
    }) {
        return None;
    }
    let mut matched_pass = false;
    let mut protected = false;
    omit(text, |line, next| {
        if protected {
            return false;
        }
        if std::mem::take(&mut matched_pass) {
            return true;
        }
        matched_pass = line.strip_prefix("=== RUN   ").is_some_and(|name| {
            !name.is_empty()
                && !name.chars().any(char::is_whitespace)
                && next
                    .and_then(|line| line.strip_prefix("--- PASS: "))
                    .is_some_and(|row| {
                        row.strip_prefix(name)
                            .and_then(|rest| rest.strip_prefix(" ("))
                            .and_then(|rest| rest.strip_suffix(')'))
                            .is_some_and(duration)
                    })
        });
        if !matched_pass && !line.is_empty() && line != "PASS" && !line.starts_with("ok\t") {
            // An incomplete pair can contain arbitrary, progress-shaped test output.
            protected = true;
        }
        matched_pass
    })
}

// RTK's Jest/Vitest/Playwright implementations prefer structured reporters.
// These only cover the native text rows and never attempt to parse reporter JSON.
fn green_totals(text: &str, suites: &str, tests: &str) -> bool {
    [suites, tests].into_iter().all(|label| {
        text.lines().any(|line| {
            line.trim_start().strip_prefix(label).is_some_and(|rest| {
                let rest = rest.trim_start();
                rest.split_once(" passed")
                    .is_some_and(|(count, tail)| number(count) && !tail.contains("failed"))
            })
        })
    })
}

fn jest(text: &str) -> Option<String> {
    if !green_totals(text, "Test Suites:", "Tests:") {
        return None;
    }
    let mut protected = false;
    omit(text, |line, _| {
        protected |= line.trim_start() == "● Console";
        !protected
            && line.strip_prefix("PASS ").is_some_and(|path| {
                !path.chars().any(char::is_whitespace)
                    && path.split('/').next_back().is_some_and(|file| {
                        [".test.", ".spec."]
                            .into_iter()
                            .any(|ext| file.contains(ext))
                    })
            })
    })
}

fn vitest(text: &str) -> Option<String> {
    if !green_totals(text, "Test Files", "Tests")
        || !text
            .lines()
            .any(|line| line.trim_start().starts_with("RUN  v"))
    {
        return None;
    }
    let mut protected = false;
    omit(text, |line, _| {
        protected |= line.starts_with("stdout | ") || line.starts_with("stderr | ");
        !protected
            && line.strip_prefix(" ✓ ").is_some_and(|row| {
                row.rsplit_once(") ").is_some_and(|(file, time)| {
                    file.rsplit_once(" (").is_some_and(|(_, count)| {
                        counted(count, " tests") || counted(count, " test")
                    }) && duration(time)
                })
            })
    })
}

fn playwright(text: &str) -> Option<String> {
    let last = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?
        .trim();
    if !last
        .split_once(" passed (")
        .is_some_and(|(n, rest)| number(n) && rest.strip_suffix(')').is_some_and(duration))
        || !text.lines().any(|line| {
            line.strip_prefix("Running ")
                .and_then(|row| row.split_once(" using "))
                .is_some_and(|(count, workers)| {
                    (counted(count, " tests") || counted(count, " test"))
                        && (counted(workers, " workers") || counted(workers, " worker"))
                })
        })
    {
        return None;
    }
    let mut active = false;
    let mut protected = false;
    omit(text, |line, _| {
        if !active {
            active = line.starts_with("Running ") && line.contains(" using ");
            return false;
        }
        if protected || line.trim().is_empty() {
            return false;
        }
        let progress = line.strip_prefix("  ✓ ").is_some_and(|rest| {
            rest.trim_start()
                .split_once(' ')
                .is_some_and(|(index, row)| {
                    number(index) && row.contains(" › ") && timed(row, " (", ')')
                })
        });
        protected = !progress;
        progress
    })
}

// RTK's Bun/Deno runner integrations live in core/runner.rs. Leave error runs
// alone; even a green run can contain errors logged intentionally by tests.
fn bun(text: &str) -> Option<String> {
    if !text.lines().next()?.starts_with("bun test v")
        || !text.lines().any(|line| line.trim() == "0 fail")
        || !text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())?
            .starts_with("Ran ")
    {
        return None;
    }
    let mut active = false;
    let mut protected = false;
    omit(text, |line, _| {
        if protected || line.is_empty() || line.starts_with("bun test v") {
            return false;
        }
        if [
            ".test.ts:",
            ".test.tsx:",
            ".test.js:",
            ".test.jsx:",
            ".spec.ts:",
            ".spec.js:",
        ]
        .into_iter()
        .any(|ending| line.ends_with(ending))
            && !line.contains(char::is_whitespace)
        {
            active = true;
            return false;
        }
        let progress = active
            && line
                .strip_prefix("(pass) ")
                .is_some_and(|row| timed(row, " [", ']'));
        protected = !progress;
        progress
    })
}

fn deno(text: &str) -> Option<String> {
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let (n, time) = last
        .strip_prefix("ok | ")?
        .split_once(" passed | 0 failed (")?;
    if !number(n) || !time.strip_suffix(')').is_some_and(duration) {
        return None;
    }
    let mut active = false;
    let mut protected = false;
    omit(text, |line, _| {
        // A captured payload can itself contain an output end marker; do not rearm.
        protected |=
            line.starts_with("-----") && line.ends_with("-----") && line.contains("output");
        if protected {
            return false;
        }
        if line
            .strip_prefix("running ")
            .and_then(|row| row.split_once(" from "))
            .is_some_and(|(n, file)| {
                !file.is_empty() && (counted(n, " test") || counted(n, " tests"))
            })
        {
            active = true;
            return false;
        }
        active && !line.starts_with(char::is_whitespace) && timed(line, " ... ok (", ')')
    })
}

fn gradle_task(task: &str) -> bool {
    task.rsplit(':').next().is_some_and(|name| {
        name == "test"
            || (name.starts_with("test") && name.ends_with("UnitTest"))
            || (name.starts_with("connected") && name.ends_with("AndroidTest"))
    })
}

// RTK gradlew_cmd.rs: retain task/device context, instrumentation payloads,
// build summaries, and all non-PASSED events.
fn gradle(text: &str) -> Option<String> {
    if !text
        .lines()
        .any(|line| line.starts_with("BUILD SUCCESSFUL in "))
    {
        return None;
    }
    let mut test_task = false;
    let mut connected = false;
    let mut protected = false;
    omit(text, |line, _| {
        if protected {
            return false;
        }
        if let Some(task) = line.strip_prefix("> Task ") {
            test_task = gradle_task(task);
            connected = task
                .rsplit(':')
                .next()
                .is_some_and(|name| name.starts_with("connected"));
            return false;
        }
        if !test_task || line.is_empty() || (connected && instrumentation_progress(line)) {
            return false;
        }
        let progress = line
            .strip_suffix(" PASSED")
            .and_then(|row| row.split_once(" > "))
            .is_some_and(|(class, case)| {
                class.contains('.')
                    && class.split('.').all(|part| {
                        !part.is_empty()
                            && part
                                .chars()
                                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
                    })
                    && !case.trim().is_empty()
            });
        protected = !progress;
        progress
    })
}

fn instrumentation_progress(line: &str) -> bool {
    matches!(
        line,
        "." | "INSTRUMENTATION_STATUS_CODE: 0" | "INSTRUMENTATION_STATUS_CODE: 1"
    ) || line
        .strip_prefix("INSTRUMENTATION_STATUS: ")
        .and_then(|row| row.split_once('='))
        .is_some_and(|(key, value)| match key {
            "stream" => value.is_empty(),
            "current" | "numtests" => number(value),
            "class" | "id" | "test" => !value.is_empty() && !value.contains(char::is_whitespace),
            _ => false,
        })
}

// RTK mvn_cmd.rs Surefire lane open/close records; this only handles adjacent
// pairs for a non-parallel, passing Maven invocation, never Maven daemon output.
fn maven(text: &str) -> Option<String> {
    if !text.lines().any(|line| line == "[INFO] BUILD SUCCESS")
        || !text.lines().any(|line| {
            line.strip_prefix("[INFO] Tests run: ").is_some_and(|row| {
                row.split_once(", Failures: 0, Errors: 0, Skipped: ")
                    .is_some_and(|(n, skipped)| number(n) && number(skipped))
            })
        })
    {
        return None;
    }
    let mut closed = false;
    let mut protected = false;
    omit(text, |line, next| {
        if protected {
            return false;
        }
        if std::mem::take(&mut closed) {
            return true;
        }
        closed = line.strip_prefix("[INFO] Running ").is_some_and(|class| {
            class.contains('.')
                && !class.chars().any(char::is_whitespace)
                && next
                    .and_then(|line| line.strip_prefix("[INFO] Tests run: "))
                    .and_then(|row| {
                        row.split_once(", Failures: 0, Errors: 0, Skipped: 0, Time elapsed: ")
                    })
                    .is_some_and(|(n, close)| {
                        number(n)
                            && close.split_once(" s ").is_some_and(|(elapsed, name)| {
                                decimal(elapsed)
                                    && (name.strip_prefix("-- in ") == Some(class)
                                        || name.strip_prefix("- in ") == Some(class))
                            })
                    })
        });
        if !closed && line.starts_with("[INFO] Running ") {
            protected = true;
        }
        closed
    })
}

// RTK sbt_cmd.rs: only ScalaTest and timed MUnit success rows with a clean report.
fn sbt(text: &str) -> Option<String> {
    let scala = text.lines().any(|line| line == "[info] All tests passed.")
        && text
            .lines()
            .any(|line| line.starts_with("[info] Tests: succeeded "));
    let munit = text.lines().any(|line| {
        line.strip_prefix("[info] Passed: Total ")
            .and_then(|row| row.split_once(", Failed 0, Errors 0, Passed "))
            .is_some_and(|(all, passed)| number(all) && all == passed)
    });
    if !(scala || munit)
        || !text
            .lines()
            .any(|line| line.starts_with("[success] Total time: "))
        || text
            .lines()
            .any(|line| line.starts_with("[error]") || line.contains("*** FAILED ***"))
    {
        return None;
    }
    omit(text, |line, _| {
        (scala
            && line
                .strip_prefix("[info]   - ")
                .is_some_and(|name| !name.is_empty()))
            || (munit
                && line
                    .strip_prefix("[info]   + ")
                    .and_then(|row| row.rsplit_once(' '))
                    .is_some_and(|(name, elapsed)| !name.is_empty() && duration(elapsed)))
    })
}

#[cfg(test)]
mod tests;
