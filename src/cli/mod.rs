mod backtest;

use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

pub(crate) fn run() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(OsStr::new("backtest")) {
        return backtest::run(args.collect());
    }
    match (first.as_deref(), args.next()) {
        (None, None) => print_help(),
        (Some(option), None) if option == OsStr::new("--help") => print_help(),
        (Some(option), None) if option == OsStr::new("--version") => {
            println!("OnlyAlpha {}", env!("CARGO_PKG_VERSION"));
        }
        _ => {
            eprintln!("OnlyAlpha 参数无效。使用 --help 查看用法。");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn print_help() {
    println!(
        "用法: OnlyAlpha [--help | --version | backtest --help]\n\
           --help           显示用法\n\
           --version        显示版本\n\
           backtest --help  显示回测命令用法"
    );
}
