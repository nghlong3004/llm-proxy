//! Local Docker table layouts. Unlike RTK's wrapper, these use the native
//! table without injecting a format flag or dropping columns.

const SOCKET: &str = "unix:///var/run/docker.sock";

fn columns(args: &[&str]) -> Option<&'static [&'static str]> {
    match args {
        ["--host", SOCKET, "ps"] => Some(&[
            "CONTAINER ID",
            "IMAGE",
            "COMMAND",
            "CREATED",
            "STATUS",
            "PORTS",
            "NAMES",
        ]),
        ["--host", SOCKET, "images"] => Some(&["REPOSITORY", "TAG", "IMAGE ID", "CREATED", "SIZE"]),
        ["--host", SOCKET, "compose", "ps"] => Some(&[
            "NAME", "IMAGE", "COMMAND", "SERVICE", "CREATED", "STATUS", "PORTS",
        ]),
        _ => None,
    }
}

pub(super) fn docker_profile(args: &[&str]) -> bool {
    columns(args).is_some()
}

pub(super) fn compact(name: &str, args: &[&str], text: &str, is_error: bool) -> Option<String> {
    if name != "docker"
        || is_error
        || text.len() > 64 * 1024
        || !text.ends_with('\n')
        || !text
            .bytes()
            .all(|b| b == b'\n' || (b' '..=b'~').contains(&b))
    {
        return None;
    }
    let columns = columns(args)?;
    let mut lines = text.lines();
    let header = lines.next()?;
    let mut offset = 0;
    let mut starts = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        starts.push(offset);
        offset += column.len();
        if header.get(starts[index]..offset)? != *column {
            return None;
        }
        let spaces = header
            .get(offset..)?
            .bytes()
            .take_while(|b| *b == b' ')
            .count();
        if index + 1 < columns.len() && spaces < 2 {
            return None;
        }
        offset += spaces;
    }
    if offset != header.len() {
        return None;
    }
    let mut output = columns.join("\t");
    output.push('\n');
    let mut count = 0;
    for line in lines {
        count += 1;
        if count > 2048 || line.starts_with([' ', '#']) || line.is_empty() {
            return None;
        }
        for (index, start) in starts.iter().copied().enumerate() {
            if index > 0 {
                output.push('\t');
            }
            let stop = starts.get(index + 1).copied().unwrap_or(line.len());
            let field = if start >= line.len() {
                ""
            } else {
                let field = line.get(start..stop.min(line.len()))?;
                if index + 1 < starts.len() && stop <= line.len() && !field.ends_with("  ") {
                    return None;
                }
                field.trim_end_matches(' ')
            };
            // Only the ports column may be missing from a recognized row.
            if field.is_empty() && columns[index] != "PORTS" {
                return None;
            }
            output.push_str(field);
        }
        output.push('\n');
    }
    (count > 0 && output.len() < text.len()).then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(headers: &[&str], row: &[&str]) -> String {
        let render = |columns: &[&str]| {
            let (last, rest) = columns.split_last().unwrap();
            rest.iter()
                .map(|field| format!("{field:36}"))
                .collect::<String>()
                + last
                + "\n"
        };
        render(headers) + &render(row)
    }

    #[test]
    fn local_tables_preserve_fields_and_empty_ports() {
        for (command, values) in [
            (
                &["--host", SOCKET, "ps"][..],
                &[
                    "abc123",
                    "demo:1",
                    "\"echo  test\"",
                    "2 hours ago",
                    "Up 2 hours (healthy)",
                    "",
                    "demo-1",
                ][..],
            ),
            (
                &["--host", SOCKET, "images"][..],
                &["demo", "latest", "abc123", "2 hours ago", "20 MB"][..],
            ),
            (
                &["--host", SOCKET, "compose", "ps"][..],
                &[
                    "demo-1",
                    "demo:1",
                    "\"echo  test\"",
                    "demo",
                    "2 hours ago",
                    "Up 2 hours (healthy)",
                    "",
                ][..],
            ),
        ] {
            assert!(docker_profile(command));
            let header = columns(command).unwrap();
            let raw = fixture(header, values);
            let compact = compact("docker", command, &raw, false).unwrap();
            assert_eq!(
                compact,
                format!("{}\n{}\n", header.join("\t"), values.join("\t"))
            );
            assert!(super::compact("docker", command, &raw, true).is_none());
            assert!(
                super::compact("docker", command, &(raw + "warning: keep this\n"), false).is_none()
            );
        }
    }

    #[test]
    fn implicit_remote_and_custom_profiles_are_rejected() {
        assert!(!docker_profile(&["compose", "ps"]));
        assert!(!docker_profile(&["--host", "tcp://example.org", "images"]));
        assert!(!docker_profile(&["--host", SOCKET, "ps", "--format=json"]));
    }
}
