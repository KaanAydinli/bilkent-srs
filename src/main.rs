//! srs: unofficial terminal dashboard for Bilkent STARS/SRS.

mod client;
mod presentation;
mod ui;

use std::process::ExitCode;

const HELP: &str = "\
srs: terminal dashboard for Bilkent STARS/SRS

USAGE:
    srs              open the terminal dashboard
    srs --classic    use the line-based login flow
    srs --help       show this help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {}
        ["--classic"] => {
            return match client::run_classic() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("srs: {e:#}");
                    ExitCode::FAILURE
                }
            };
        }
        ["-h" | "--help" | "help"] => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprint!("srs: unknown arguments\n\n{HELP}");
            return ExitCode::from(2);
        }
    }

    let mut term = ratatui::init();
    let result = ui::run(&mut term);
    ratatui::restore();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("srs: {e:#}");
            ExitCode::FAILURE
        }
    }
}
