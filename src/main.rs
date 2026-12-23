use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(mambu_api_tools::cli::run(std::env::args_os()))
}
