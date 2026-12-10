use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

pub(super) fn run(args: Vec<OsString>) -> ExitCode {
    if matches!(args.as_slice(), [option] if option == "--help") {
        println!(
            "提交回测    OnlyAlpha backtest --request <文件> --submission-id <ID>\n\
             查询回测    OnlyAlpha backtest --run-id <ID>\n\
             查询原回执  OnlyAlpha backtest --lookup-submission-id <ID>"
        );
        return ExitCode::SUCCESS;
    }

    let mut request = None;
    let mut submission_id = None;
    let mut run_id = None;
    let mut lookup_submission_id = None;
    let pairs = args.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return usage_error();
    }
    for pair in pairs {
        let value = pair[1].as_os_str();
        if value.is_empty() || value.as_encoded_bytes().starts_with(b"-") {
            return usage_error();
        }
        let option = pair[0].as_os_str();
        let slot = match option.to_str() {
            Some("--request") => &mut request,
            Some("--submission-id") => &mut submission_id,
            Some("--run-id") => &mut run_id,
            Some("--lookup-submission-id") => &mut lookup_submission_id,
            _ => return usage_error(),
        };
        if slot.replace(value).is_some() {
            return usage_error();
        }
    }

    match (request, submission_id, run_id, lookup_submission_id) {
        (Some(_), Some(id), None, None) | (None, None, None, Some(id)) => {
            unavailable("提交 ID", id)
        }
        (None, None, Some(id), None) => unavailable("Run ID", id),
        _ => usage_error(),
    }
}

fn usage_error() -> ExitCode {
    eprintln!("回测参数无效。使用 OnlyAlpha backtest --help 查看用法。");
    ExitCode::from(2)
}

fn unavailable(identity: &str, id: &OsStr) -> ExitCode {
    eprintln!("回测服务尚未接入。{identity} {id:?}");
    ExitCode::FAILURE
}
