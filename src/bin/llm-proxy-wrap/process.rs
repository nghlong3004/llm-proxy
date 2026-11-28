use llm_proxy::tool_output::{COMPACTION_MARKER, dispatch, human_porcelain, local_docker_profile};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Read, Write},
    process::{Command, ExitStatus, Stdio},
};

const CAPTURE_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("command is outside the local wrapper scope; invoke it directly if appropriate")]
    Unsupported,
    #[error("could not start the command: {0}")]
    Launch(io::Error),
    #[error("child I/O failed: {0}")]
    Io(#[from] io::Error),
}

impl Error {
    pub fn code(&self) -> u8 {
        match self {
            Self::Unsupported => 2,
            Self::Launch(error) if error.kind() == io::ErrorKind::NotFound => 127,
            Self::Launch(_) => 126,
            Self::Io(_) => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Raw,
    Compact,
    Preview,
    HumanPorcelain,
}

pub fn run(command: &[OsString], mode: Mode) -> Result<u8, Error> {
    let (program, arguments) = command.split_first().ok_or(Error::Unsupported)?;
    let name = program.to_str().ok_or(Error::Unsupported)?;
    let args: Option<Vec<_>> = arguments.iter().map(|arg| arg.to_str()).collect();
    let args = args.ok_or(Error::Unsupported)?;
    let capture = if mode == Mode::HumanPorcelain {
        if name != "git" || args != ["status", "--porcelain=v1"] {
            return Err(Error::Unsupported);
        }
        true
    } else {
        profile(name, &args, mode == Mode::Preview).ok_or(Error::Unsupported)?
    };
    let mut command = Command::new(program);
    command.args(arguments);
    if !capture || mode == Mode::Raw || io::stdout().is_terminal() || io::stdin().is_terminal() {
        return command.status().map(exit_code).map_err(Error::Launch);
    }

    // Only stdout is buffered. Stderr and stdin are inherited, so neither
    // stream can deadlock waiting for the stdout reader to finish.
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(Error::Launch)?;
    let result = (|| {
        let pipe = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout pipe"))?;
        let mut output = io::stdout().lock();
        let buffered = read_stdout(pipe, &mut output)?;
        let status = child.wait()?;
        if let Some(bytes) = buffered {
            write_output(&mut output, &bytes, status.success(), name, &args, mode)?;
        }
        output.flush()?;
        Ok(exit_code(status))
    })();
    if result.is_err() {
        // A closed downstream pipe or read error must not leave a child running.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn read_stdout(mut pipe: impl Read, output: &mut impl Write) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = Vec::with_capacity(CAPTURE_BYTES);
    (&mut pipe)
        .take((CAPTURE_BYTES + 1) as u64)
        .read_to_end(&mut prefix)?;
    if prefix.len() <= CAPTURE_BYTES {
        return Ok(Some(prefix));
    }
    output.write_all(&prefix)?;
    io::copy(&mut pipe, output)?;
    Ok(None)
}

fn write_output(
    output: &mut impl Write,
    original: &[u8],
    success: bool,
    name: &str,
    args: &[&str],
    mode: Mode,
) -> io::Result<()> {
    if success
        && let Ok(text) = std::str::from_utf8(original)
        && !text.starts_with(COMPACTION_MARKER)
        && let Some(filtered) = if mode == Mode::HumanPorcelain {
            human_porcelain(name, args, text)
        } else {
            dispatch(name, args, text, false, mode == Mode::Preview)
        }
        && !filtered.trim().is_empty()
        && filtered.len() + COMPACTION_MARKER.len() < original.len()
    {
        output.write_all(COMPACTION_MARKER.as_bytes())?;
        return output.write_all(filtered.as_bytes());
    }
    output.write_all(original)
}

// Some profiles require a particular flag and output grammar to compact; this
// preflight only decides whether capturing a finite human stdout is acceptable.
fn profile(name: &str, args: &[&str], previews: bool) -> Option<bool> {
    let verb = args.first().copied().unwrap_or_default();
    let capture = match name {
        "git" => match verb {
            "status" | "log" | "show" | "branch" | "ls-tree" => true,
            "diff" => previews,
            "stash" | "worktree" if args.get(1) == Some(&"list") => true,
            "add" | "commit" | "checkout" | "stash" | "worktree" => false,
            _ => return None,
        },
        "cargo"
            if matches!(
                verb,
                "test" | "nextest" | "build" | "check" | "clippy" | "install"
            ) =>
        {
            true
        }
        "go" if matches!(verb, "test" | "build" | "vet" | "mod") => true,
        "bun" if matches!(verb, "test" | "install") => true,
        "deno" | "playwright" if verb == "test" => true,
        "npm" if matches!(verb, "test" | "install") => true,
        "pnpm" if matches!(verb, "test" | "install" | "list" | "outdated") => true,
        "next" | "ng" if verb == "build" => true,
        "python" | "python3" if args.starts_with(&["-m", "pytest"]) => true,
        "pytest" | "jest" | "vitest" | "golangci-lint" | "tsc" | "eslint" | "prettier"
        | "biome" | "oxlint" | "nx" | "turbo" | "ruff" | "mypy" | "basedpyright" | "ty"
        | "sqlfluff" | "gradle" | "gradlew" | "./gradlew" | "mvn" | "mvnw" | "./mvnw" | "sbt"
        | "make" | "quarto" | "just" | "task" | "pre-commit" | "shellcheck" | "yamllint"
        | "markdownlint" | "hadolint" | "pip" | "uv" | "poetry" | "rg" | "grep" | "ast-grep"
        | "sg" | "ls" | "tree" | "find" | "wc" | "df" | "du" | "stat" | "ps" => true,
        "mise" if matches!(verb, "run" | "exec") => true,
        "systemctl" if verb == "status" => true,
        "docker" if local_docker_profile(args) => true,
        "cat" | "diff" | "jq" => previews,
        "head" | "tail" | "env" => false,
        _ => return None,
    };
    let machine_or_live = args.iter().any(|arg| {
        matches!(
            arg.split('=').next().unwrap_or_default(),
            "--watch"
                | "--watchAll"
                | "--follow"
                | "--interactive"
                | "--json"
                | "-json"
                | "--message-format"
                | "--porcelain"
                | "--format"
                | "--output"
                | "--help"
                | "--version"
                | "-z"
                | "-f"
                | "-it"
        )
    }) || matches!((name, verb), ("vitest", "" | "watch"));
    Some(capture && !machine_or_live)
}

fn exit_code(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return (code & 255) as u8;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (128 + signal) as u8;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_overflow_preserves_every_byte() {
        let input = vec![0xff; CAPTURE_BYTES * 3];
        let mut output = Vec::new();
        assert!(
            read_stdout(input.as_slice(), &mut output)
                .unwrap()
                .is_none()
        );
        assert_eq!(output, input);
    }

    #[test]
    fn git_remote_and_excluded_commands_cannot_spawn() {
        assert_eq!(profile("git", &["fetch"], false), None);
        assert_eq!(profile("ctest", &[], false), None);
        assert_eq!(profile("docker", &["ps"], false), None);
        assert_eq!(
            profile("cargo", &["test", "--message-format=json"], false),
            Some(false)
        );
    }
}
