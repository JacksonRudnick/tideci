mod cli;
mod config;
mod db;
mod dev;
mod dispatcher;
mod export;
mod git;
mod globals;
mod lifecycle;
mod loader;
mod log;
mod logs;
mod mask;
mod notify;
mod params;
mod poll;
mod process;
mod protocol;
mod recovery;
mod runner;
mod scheduler;
mod server;
mod ssh;
mod stop;
mod supervisor;
mod web;

fn main() {
    cli::run();
}
