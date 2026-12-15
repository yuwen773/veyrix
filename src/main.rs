mod cli;
mod diag_export;
mod elevated_worker;
mod history;
mod history_pipe;
mod interlock;
mod json_out;
mod login;
mod net;
mod policy;
mod portal;
mod power;
mod probe;
mod reconnect_pipe;
mod scm;
mod service;
mod service_pipe;
mod store;
mod wifi;

use clap::{Parser, error::ErrorKind};

use crate::json_out::{CliError, ErrorCode};

fn main() {
    let mut worker_args = std::env::args_os().skip(1);
    if worker_args.next().as_deref() == Some(std::ffi::OsStr::new("__elevated-ipc")) {
        let id = worker_args.next();
        let allowed = worker_args.next().is_none()
            && id
                .as_ref()
                .and_then(|id| id.to_str())
                .is_some_and(|id| elevated_worker::run(id).is_ok());
        std::process::exit(i32::from(!allowed));
    }
    let args = cli::Cli::try_parse().unwrap_or_else(|err| {
        if !matches!(
            err.kind(),
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
        ) && std::env::args_os()
            .skip(1)
            .take_while(|arg| arg != "--")
            .any(|arg| arg == "--json")
        {
            // clap 的错误可能带有任意原始参数，避免将它们复制到 JSON。
            let err = CliError::new(ErrorCode::InvalidArgument, "命令参数无效，请查看 --help");
            json_out::print_error(&err.into_anyhow());
            std::process::exit(2);
        }
        err.exit();
    });
    let json_mode = args.wants_json();
    if let Err(err) = cli::dispatch(args) {
        if json_mode {
            json_out::print_error(&err);
        } else {
            eprintln!("错误：{err:#}");
        }
        std::process::exit(1);
    }
}
