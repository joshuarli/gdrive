#![forbid(unsafe_code)]

use gcsf::cli::{Unavailable, run};
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = stdout.is_terminal();
    match run(
        std::env::args_os().skip(1),
        stdout.lock(),
        stderr.lock(),
        terminal,
        &mut Unavailable,
    ) {
        Ok(code) => ExitCode::from(code),
        Err(_) => {
            let _ = writeln!(stderr.lock(), "gcsf: could not write output");
            ExitCode::FAILURE
        }
    }
}
