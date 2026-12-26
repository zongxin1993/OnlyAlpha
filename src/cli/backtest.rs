use onlyalpha::http::client::{self, Request};
use std::ffi::OsString;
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

    let (id, identity, request) = match (request, submission_id, run_id, lookup_submission_id) {
        (Some(file), Some(id), None, None) => (id, "提交 ID", Some(file)),
        (None, None, None, Some(id)) => (id, "提交 ID", None),
        (None, None, Some(id), None) => (id, "Run ID", None),
        _ => return usage_error(),
    };
    let Some(raw) = id.to_str() else {
        return usage_error();
    };
    let call = match request {
        Some(file) => Request::Confirm(std::path::Path::new(file), raw),
        None if run_id.is_some() => Request::Run(raw),
        None => Request::Lookup(raw),
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("UNAVAILABLE {identity} {id:?}");
        return ExitCode::FAILURE;
    };
    match runtime.block_on(client::backtest(call)) {
        Ok(bytes) => {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            if out
                .write_all(&bytes)
                .and_then(|_| out.write_all(b"\n"))
                .and_then(|_| out.flush())
                .is_ok()
            {
                ExitCode::SUCCESS
            } else {
                eprintln!("OUTPUT_ERROR {identity} {id:?}");
                ExitCode::FAILURE
            }
        }
        Err(e) if e.usage => usage_error(),
        Err(e) => {
            let run = e
                .run_id
                .filter(|r| r != raw)
                .map(|r| format!(" Run ID {r}"))
                .unwrap_or_default();
            eprintln!("{} {identity} {id:?}{run}", e.status);
            ExitCode::FAILURE
        }
    }
}

fn usage_error() -> ExitCode {
    eprintln!("回测参数无效。使用 OnlyAlpha backtest --help 查看用法。");
    ExitCode::from(2)
}
