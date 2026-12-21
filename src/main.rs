mod cli;

use std::process::ExitCode;

fn main() -> ExitCode {
    onlyalpha::worker::computation_entry().unwrap_or_else(cli::run)
}
