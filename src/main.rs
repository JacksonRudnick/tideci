mod cli;
mod config;
mod db;
mod dev;
mod dispatcher;
mod git;
mod globals;
mod lifecycle;
mod loader;
mod log;
mod mask;
mod params;
mod poll;
mod process;
mod protocol;
mod runner;
mod server;
mod ssh;
mod stop;
mod supervisor;

fn main() {
    cli::run();
}
