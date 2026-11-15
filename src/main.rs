mod cli;
mod config;
mod db;
mod dev;
mod globals;
mod loader;
mod mask;
mod params;
mod poll;
mod process;
mod protocol;
mod runner;
mod server;
mod stop;
mod supervisor;

fn main() {
    cli::run();
}
