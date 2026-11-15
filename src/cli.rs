use std::path::PathBuf;

use clap::{Parser, Subcommand};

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
    },
    /// Start the server
    Serve,
}

pub fn run() {
    let args = Args::parse();

    match args.command {
        Command::Run { file } => println!("Run with file: {}", file.display()),
        Command::Serve => println!("Serve"),
    }
}
