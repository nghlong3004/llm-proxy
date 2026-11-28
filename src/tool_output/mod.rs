//! Pure output strategies shared by the proxy and explicit local wrapper.
mod build;
mod listings;
mod tables;
mod test_runners;

pub const COMPACTION_MARKER: &str = "[tool output compacted]\n";

pub fn dispatch(
    executable: &str,
    args: &[&str],
    text: &str,
    is_error: bool,
    previews: bool,
) -> Option<String> {
    if (executable.contains('/') && !matches!(executable, "./gradlew" | "./mvnw"))
        || args.iter().any(|arg| {
            matches!(
                arg.split('=').next(),
                Some(
                    "--json"
                        | "-json"
                        | "--output-json"
                        | "--message-format"
                        | "--reporter-json"
                        | "--help"
                        | "--version"
                )
            )
        })
    {
        return None;
    }
    test_runners::compact(executable, args, text, is_error)
        .or_else(|| build::compact(executable, args, text, is_error))
        .or_else(|| listings::compact(executable, args, text, is_error, previews))
        .or_else(|| tables::compact(executable, args, text, is_error))
}

/// Only the exact fixture-backed Docker commands qualify for local capture.
pub fn local_docker_profile(args: &[&str]) -> bool {
    tables::docker_profile(args)
        || matches!(args, ["--host", "unix:///var/run/docker.sock", "logs", "--timestamps", name]
        if !name.is_empty() && !name.starts_with('-') && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)
        }))
}

/// Reformat an explicitly requested porcelain capture for human display only.
pub fn human_porcelain(executable: &str, args: &[&str], text: &str) -> Option<String> {
    if executable != "git" || args != ["status", "--porcelain=v1"] {
        return None;
    }
    listings::porcelain(text)
}

#[cfg(test)]
mod tests;
