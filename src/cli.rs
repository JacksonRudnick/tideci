use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand};

use crate::loader;

#[derive(Parser)]
#[command(name = "tide", version, about = "A simple CLI for TideCI")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a job file
    Run {
        /// Path to the job file
        file: PathBuf,
        /// Validate the file and print the parsed job without running it
        #[arg(long)]
        check: bool,
    },
    /// Start the server
    Serve,
}

pub fn run() {
    let args = Args::parse();

    match args.command {
        Command::Run { file, check } => {
            let path = file.display().to_string();
            let source =
                std::fs::read_to_string(&file).unwrap_or_else(|e| fail(format!("{path}: {e}")));
            let job = loader::load(&path, &source).unwrap_or_else(|errors| fail(errors.join("\n")));
            if check {
                print!("{job}");
            }
        }
        Command::Serve => println!("Serve"),
    }
}

fn fail(err: impl std::fmt::Display) -> ! {
    eprintln!("{err}");
    exit(1)
}
