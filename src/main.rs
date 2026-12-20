#![forbid(unsafe_code)]

use gdrive::backend::Live;
use gdrive::cli::{Failure, run};
use gdrive::profile::Paths;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let terminal = stdout.is_terminal();
    let result = run(
        std::env::args_os().skip(1),
        std::env::var_os("GDRIVE_PROFILE"),
        stdout.lock(),
        stderr.lock(),
        terminal,
        |profile| {
            let paths = Paths::from_env()
                .map_err(|_| Failure::Local("HOME must be set to an absolute path"))?;
            match std::env::var("GDRIVE_LOOPBACK_PORT") {
                Err(std::env::VarError::NotPresent) => Ok(Live::new(paths, profile)),
                Ok(port) if port.parse::<u16>().is_ok_and(|port| port != 0) => {
                    Ok(Live::with_loopback(paths, profile, port.parse().unwrap_or_default()))
                }
                _ => Err(Failure::Local("GDRIVE_LOOPBACK_PORT must be a port number")),
            }
        },
    );
    match result {
        Ok(code) => ExitCode::from(code),
        Err(_) => {
            let _ = writeln!(io::stderr(), "gdrive: could not write output");
            ExitCode::FAILURE
        }
    }
}
