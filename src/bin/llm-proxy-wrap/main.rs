//! Explicit client-side command adapter. The HTTP server does not run this code.
mod process;

use clap::Parser;
use std::{ffi::OsString, process::ExitCode};

#[derive(Parser)]
#[command(about = "Run a local command once; compact recognized human-readable stdout")]
struct Cli {
    /// Preserve stdout and stderr byte-for-byte.
    #[arg(long, conflicts_with_all = ["previews", "human_porcelain"])]
    raw: bool,
    /// Allow previews that explicitly mark omitted content.
    #[arg(long)]
    previews: bool,
    /// Format the output of `git status --porcelain=v1` for humans.
    #[arg(long, conflicts_with = "previews")]
    human_porcelain: bool,
    /// Program and arguments following --.
    #[arg(required = true, last = true, num_args = 1..)]
    command: Vec<OsString>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mode = if cli.raw {
        process::Mode::Raw
    } else if cli.previews {
        process::Mode::Preview
    } else if cli.human_porcelain {
        process::Mode::HumanPorcelain
    } else {
        process::Mode::Compact
    };
    match process::run(&cli.command, mode) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("llm-proxy-wrap: {error}");
            ExitCode::from(error.code())
        }
    }
}
