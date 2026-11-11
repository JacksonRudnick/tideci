use clap::Parser;

#[derive(Parser)]
#[command(name = "tide", version = "0.1.0", about = "A simple CLI for TideCI")]
struct Args {
	command: String,

	#[arg(value_name = "INPUT")]
	input: String,
}

pub fn run() {
	let args = Args::parse();

	match args.command.as_str() {
		"run" => {
			if args.input.is_empty() {
				// Handle the case where the input file is not provided
			} else {
				// Handle the "run" command with the provided input file
				println!("Run with file: {}", args.input);
			}
		}
		"serve" => {
			// Handle the "serve" command here
			println!("Serve with no file");
		}
		_ => {
			// Handle unknown commands here
		}
	}
}