use clap::{Parser, builder::PossibleValuesParser};
use dyld_check::{Architecture, Check, ProblemKind};
use std::{
    error::Error,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

/// Find out why a macOS app or tool would not launch on another Mac, before you ship it.
///
/// Exits with 0 if there are no problems, 1 if there are and 2 if the check could not be completed.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The app, bundle, directory, executable or library to check.
    path: PathBuf,
    /// Require this architecture in every executable (repeatable).
    #[arg(long = "arch", value_name = "ARCH")]
    architectures: Vec<Architecture>,
    /// Allow problems of this kind (repeatable).
    #[arg(long, value_name = "KIND", value_parser = PossibleValuesParser::new(ProblemKind::NAMES))]
    allow: Vec<String>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

/// Returns whether the check passed.
fn run(cli: Cli) -> Result<bool, Box<dyn Error>> {
    let report = Check::new(cli.path)
        .require_architectures(cli.architectures)
        .run()?;
    let (allowed, problems): (Vec<_>, Vec<_>) = report
        .problems()
        .iter()
        .partition(|problem| cli.allow.iter().any(|kind| kind == problem.kind().name()));
    let mut output = io::stdout().lock();
    for problem in &problems {
        writeln!(output, "{} [{}]", problem, problem.kind().name())?;
    }
    let count = |count: usize, noun: &str| match count {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    };
    eprintln!(
        "{} in {}{}",
        count(problems.len(), "problem"),
        count(report.images().len(), "image"),
        match allowed.len() {
            0 => String::new(),
            allowed => format!(" ({allowed} allowed)"),
        }
    );
    Ok(problems.is_empty())
}
