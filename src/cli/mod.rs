mod backtest;
mod market_source;
mod research;

use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

pub(crate) fn run() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(OsStr::new("openapi")) {
        if args.next().is_some() {
            eprintln!("用法 OnlyAlpha openapi");
            return ExitCode::from(2);
        }
        return match onlyalpha::http::openapi() {
            Ok(spec) => {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                if out
                    .write_all(spec.as_bytes())
                    .and_then(|_| out.flush())
                    .is_ok()
                {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        };
    }
    if first.as_deref() == Some(OsStr::new("serve")) {
        return match (args.next().as_deref(), args.next()) {
            (Some(arg), None) if arg == OsStr::new("--help") => {
                println!(
                    "用法: OnlyAlpha serve [--http]\n默认使用部署方的专用管道。--http 启用本机回环和独立 Bearer 授权，监听地址随 serve_ready 返回。"
                );
                ExitCode::SUCCESS
            }
            (arg, None) if arg.is_none() || arg == Some(OsStr::new("--http")) => {
                match if arg.is_some() {
                    onlyalpha::worker::serve_http()
                } else {
                    onlyalpha::worker::serve()
                } {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(message) => {
                        eprintln!("{message}");
                        ExitCode::FAILURE
                    }
                }
            }
            _ => {
                eprintln!("服务参数无效。使用 serve --help 查看用法。");
                ExitCode::from(2)
            }
        };
    }
    if first.as_deref() == Some(OsStr::new("worker")) {
        return match (args.next().as_deref(), args.next()) {
            (Some(arg), None) if arg == OsStr::new("--help") => {
                println!(
                    "用法: OnlyAlpha worker\n单写宿主按批认领已冻结的研究、现货回测和 USD-M 线性永续分钟回测作业。现货支持下一开盘和分钟模型。仅核验候选时尚未发布，正式结果须经原子提交。SIGTERM 或 SIGINT 停止新认领，等待已认领作业收尾。\n仅部署方认证的专用输入输出管道可提交 cancel_research 或 cancel_backtest，正文只接受原 command_id。"
                );
                ExitCode::SUCCESS
            }
            (None, None) => match onlyalpha::worker::run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            },
            _ => {
                eprintln!("Worker 参数无效。使用 worker --help 查看用法。");
                ExitCode::from(2)
            }
        };
    }
    if first.as_deref() == Some(OsStr::new("backtest")) {
        return backtest::run(args.collect());
    }
    if first.as_deref() == Some(OsStr::new("market-source")) {
        return market_source::run(args.collect());
    }
    if first.as_deref() == Some(OsStr::new("research")) {
        return research::run(args);
    }
    if first.as_deref() == Some(OsStr::new("runtime-generation")) {
        return generation_operator(args);
    }
    match (first.as_deref(), args.next()) {
        (None, None) => print_help(),
        (Some(option), None) if option == OsStr::new("--help") => print_help(),
        (Some(option), None) if option == OsStr::new("--version") => {
            println!("OnlyAlpha {}", env!("CARGO_PKG_VERSION"));
        }
        (Some(option), None) if option == OsStr::new("--describe-native-runtime") => {
            match onlyalpha::runtime_generation::describe_native_runtime() {
                Ok(descriptor) => println!("{descriptor}"),
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::from(1);
                }
            }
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
           --describe-native-runtime  输出当前 Linux Runtime 工件证明\n\
           market-source --help  显示数据源配置、历史查询与录制读取用法\n\
           runtime-generation --help  显示本机部署操作用法\n\
           backtest --help  显示回测命令用法\n\
           openapi  导出 HTTP v1 OpenAPI 3.1 规范\n\
           serve --help  显示常驻宿主用法\n\
           worker --help  显示有限作业执行命令用法"
    );
}

fn generation_operator(args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    use onlyalpha::runtime_generation::{
        GenerationOperatorCommand as Command, run_generation_operator,
    };

    let args = args.collect::<Vec<_>>();
    let values = args
        .iter()
        .map(|value| value.to_str())
        .collect::<Option<Vec<_>>>();
    let command = match values.as_deref() {
        Some(["--help"]) => {
            println!(
                "用法: OnlyAlpha runtime-generation initialize-deployment\n\
                 OnlyAlpha runtime-generation extend-strategy-research\n\
                 OnlyAlpha runtime-generation extend-manual-backtest\n\
                 OnlyAlpha runtime-generation install\n\
                 OnlyAlpha runtime-generation issue-backtest-release <Generation> [分钟 profile]\n\
                 OnlyAlpha runtime-generation grant-backtest-source <操作 UUID> <主体> <Integration UUID> <修订摘要> <来源 ID> <环境> <标的>\n\
                 OnlyAlpha runtime-generation revoke-backtest-source <操作 UUID> <主体> <Integration UUID> <修订摘要> <来源 ID> <环境> <标的>\n\
                 OnlyAlpha runtime-generation observe-backtest-source <操作 UUID>\n\
                 OnlyAlpha runtime-generation observe-backtest-release <清单 SHA-256>\n\
                 OnlyAlpha runtime-generation activate <命令 UUID> <Generation> <前序 Generation 或 none>\n\
                 OnlyAlpha runtime-generation observe <工作 UUID> <Generation>\n\
                 OnlyAlpha runtime-generation observe-activation <命令 UUID>"
            );
            return ExitCode::SUCCESS;
        }
        Some(["initialize-deployment"]) => Command::InitializeDeployment,
        Some(["extend-strategy-research"]) => Command::ExtendStrategyResearch,
        Some(["extend-manual-backtest"]) => Command::ExtendManualBacktest,
        Some(["install"]) => Command::Install,
        Some(["issue-backtest-release", generation]) => Command::IssueBacktestRelease {
            generation,
            profile: None,
        },
        Some(["issue-backtest-release", generation, profile]) => Command::IssueBacktestRelease {
            generation,
            profile: Some(profile),
        },
        Some(
            [
                verb @ ("grant-backtest-source" | "revoke-backtest-source"),
                operation,
                subject,
                integration,
                revision,
                source,
                environment,
                instrument,
            ],
        ) => Command::SetBacktestSource {
            operation,
            subject,
            integration,
            revision,
            selection: [source, environment, instrument],
            authorized: *verb == "grant-backtest-source",
        },
        Some(["observe-backtest-source", operation]) => {
            Command::ObserveBacktestSource { operation }
        }
        Some(["observe-backtest-release", fingerprint]) => {
            Command::ObserveBacktestRelease { fingerprint }
        }
        Some(["activate", command, generation, expected]) => Command::Activate {
            command,
            generation,
            expected_current: (*expected != "none").then_some(*expected),
        },
        Some(["observe", work, generation]) => Command::Observe { work, generation },
        Some(["observe-activation", command]) => Command::ObserveActivation { command },
        _ => {
            eprintln!("OnlyAlpha Generation 参数无效。使用 runtime-generation --help 查看用法。");
            return ExitCode::from(2);
        }
    };
    match run_generation_operator(command) {
        Ok(result) => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}
