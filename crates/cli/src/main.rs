//! `crashwalk run`, `crashwalk replay` and `crashwalk serve`.

mod junit;
mod serve;
mod text;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use crashwalk_explore::{explore, replay, Options, Project, Report};
use crashwalk_supervisor::signals::Interrupts;
use crashwalk_supervisor::RunDir;

const SURVIVED: u8 = 0;
const BROKEN: u8 = 1;
const NOT_TESTED: u8 = 2;

/// Stops a real service at every step it takes outside its own process, delivers the job again, and
/// checks the result.
///
/// Exit codes: 0 every fault was survived, 1 at least one fault broke an invariant, 2 something could
/// not be tested, 128 plus the signal number when interrupted.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Test every step of the job
    Run(RunArgs),
    /// Run one fault again
    Replay(ReplayArgs),
    /// Show a saved report as a timeline in the browser
    Serve(ServeArgs),
}

#[derive(Args)]
struct RunArgs {
    /// The project file
    #[arg(short, long, default_value = "crashwalk.toml")]
    config: PathBuf,
    /// How many scenarios run at the same time [default: half of the processors, at most 4]
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=32))]
    lanes: Option<u16>,
    #[command(flatten)]
    files: Files,
}

#[derive(Args)]
struct ReplayArgs {
    /// The project file
    #[arg(short, long, default_value = "crashwalk.toml")]
    config: PathBuf,
    /// The fault, as printed by `crashwalk run`, such as kill@5f2c91aa.1
    fault: crashwalk_explore::Fault,
    #[command(flatten)]
    files: Files,
}

#[derive(Args)]
struct Files {
    /// Save the full report, for `crashwalk serve` and for other programs (- for standard output)
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
    /// Save the results in the JUnit format that CI systems read (- for standard output)
    #[arg(long, value_name = "FILE")]
    junit: Option<PathBuf>,
}

#[derive(Args)]
struct ServeArgs {
    /// A report written with --json
    report: PathBuf,
    /// The port on this computer [default: a free one]
    #[arg(long, default_value_t = 0, hide_default_value = true)]
    port: u16,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => return complain(&format!("cannot start: {error}")),
    };
    let result = runtime.block_on(async {
        // From here on a signal ends the work in order, and not the program at once.
        let interrupts = Interrupts::listen().map_err(|error| format!("cannot listen for signals: {error}"))?;
        match cli.command {
            Command::Run(args) => work(interrupts, &args.config, &args.files, None, args.lanes).await,
            Command::Replay(args) => work(interrupts, &args.config, &args.files, Some(args.fault), None).await,
            Command::Serve(args) => serve::serve(interrupts, &args.report, args.port).await,
        }
    });
    match result {
        Ok(code) => ExitCode::from(code),
        Err(message) => complain(&message),
    }
}

fn complain(message: &str) -> ExitCode {
    eprintln!("crashwalk: {message}");
    ExitCode::from(NOT_TESTED)
}

async fn work(
    mut interrupts: Interrupts,
    config: &Path,
    files: &Files,
    fault: Option<crashwalk_explore::Fault>,
    lanes: Option<u16>,
) -> Result<u8, String> {
    let to_stdout = |file: &Option<PathBuf>| file.as_deref() == Some(Path::new("-"));
    if to_stdout(&files.json) && to_stdout(&files.junit) {
        return Err("only one of --json and --junit can go to standard output".into());
    }
    let project = Project::load(config).map_err(|error| error.to_string())?;
    let (run, cleaned) = RunDir::create().map_err(|error| error.to_string())?;
    if cleaned > 0 {
        eprintln!("crashwalk: removed what {cleaned} killed run(s) had left behind");
    }

    let program = std::env::args().next().unwrap_or_else(|| "crashwalk".into());
    let command = |fault: crashwalk_explore::Fault| {
        format!("{} replay -c {} {fault}", quote(&program), quote(&config.display().to_string()))
    };
    let live = std::io::stderr().is_terminal();
    let progress = |done: usize, all: usize| {
        if live {
            eprint!("\r{done} of {all} faults{}", if done == all { "\r\x1b[K" } else { "" });
        }
    };
    let half = std::thread::available_parallelism().map_or(1, |count| count.get() / 2);
    let options =
        Options { lanes: lanes.map_or(half.clamp(1, 4), usize::from), replay_command: &command, progress: &progress };

    let result = tokio::select! {
        result = async {
            match fault {
                None => explore(&project, &run, &options).await,
                Some(fault) => replay(&project, &run, fault, &options).await,
            }
        } => result,
        (number, name) = interrupts.next() => {
            // Leaving the select ended the work. Nothing new can start, so what is found now is all.
            if live {
                eprintln!();
            }
            run.close().map_err(|error| error.to_string())?;
            eprintln!("crashwalk: stopped by {name}; everything it started has ended");
            return Ok(u8::try_from(128 + number).unwrap_or(NOT_TESTED));
        }
    };
    let closed = run.close();
    let report = result.map_err(|error| error.to_string())?;

    let text = if fault.is_some() { text::replayed(&report) } else { text::explored(&report) };
    if to_stdout(&files.json) || to_stdout(&files.junit) {
        eprint!("{text}");
    } else {
        print(&text)?;
    }
    if let Some(file) = &files.json {
        let json = serde_json::to_string_pretty(&report).map_err(|error| format!("cannot write JSON: {error}"))?;
        save(file, &(json + "\n"))?;
    }
    if let Some(file) = &files.junit {
        save(file, &junit::junit(&report))?;
    }
    closed.map_err(|error| error.to_string())?;
    Ok(exit_code(&report))
}

/// A broken invariant counts more than something untested: it is certain.
fn exit_code(report: &Report) -> u8 {
    let counts = report.counts();
    if counts.broken > 0 {
        BROKEN
    } else if counts.untested > 0 {
        NOT_TESTED
    } else {
        SURVIVED
    }
}

fn print(text: &str) -> Result<(), String> {
    match std::io::stdout().write_all(text.as_bytes()) {
        // Someone piped the output into `head`. The exit code still tells the result.
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => Err(format!("cannot print: {error}")),
        Ok(()) | Err(_) => Ok(()),
    }
}

fn save(file: &Path, text: &str) -> Result<(), String> {
    if file == Path::new("-") {
        return print(text);
    }
    std::fs::write(file, text).map_err(|error| format!("cannot write {}: {error}", file.display()))
}

/// Quote a word for a POSIX shell, if it needs that.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_quoted_for_the_shell() {
        for (word, quoted) in [
            ("samples/a.toml", "samples/a.toml"),
            ("my folder/a.toml", "'my folder/a.toml'"),
            ("it's", r"'it'\''s'"),
            ("$(x)", "'$(x)'"),
            ("", "''"),
        ] {
            assert_eq!(quote(word), quoted);
        }
    }

    #[test]
    fn the_arguments_are_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
