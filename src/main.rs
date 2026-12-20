#![forbid(unsafe_code)]

use gcsf::backend::Live;
use gcsf::cli::run;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = stdout.is_terminal();
    let profile = std::env::var("GCSF_PROFILE").unwrap_or_else(|_| "default".to_owned());
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let mut backend = Live::new(profile, home);
    match run(
        std::env::args_os().skip(1),
        stdout.lock(),
        stderr.lock(),
        terminal,
        &mut backend,
    ) {
        Ok(code) => ExitCode::from(code),
        Err(_) => {
            let _ = writeln!(stderr.lock(), "gcsf: could not write output");
            ExitCode::FAILURE
        }
    }
}
