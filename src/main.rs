mod cli;
mod interlock;
mod net;
mod policy;
mod portal;
mod power;
mod probe;
mod scm;
mod service;
mod store;
mod wifi;

use clap::Parser;

fn main() {
    let args = cli::Cli::parse();
    if let Err(err) = cli::dispatch(args) {
        eprintln!("错误：{err:#}");
        std::process::exit(1);
    }
}
