//! Local command adapter to the same source operator as the Rust API.
use onlyalpha::admission::AdmissionOperator;
use std::{
    ffi::OsString,
    io::{self, Read},
    process::ExitCode,
};

pub(super) fn run(args: Vec<OsString>) -> ExitCode {
    let op = match args.as_slice() {
        [arg] if arg == "--help" => {
            println!(
                "OnlyAlpha market-source <register | publish | observe | disable | query-history | observe-history | import | observe-import | seal-references | read-references | list | read>（标准输入为 JSON 请求）"
            );
            return ExitCode::SUCCESS;
        }
        [arg] => match arg.to_str() {
            Some("query-history") => "query_history",
            Some("observe-history") => "observe_history_acquisition",
            Some("register") => "register_data_source",
            Some("publish") => "publish_data_source",
            Some("observe") => "observe_data_source",
            Some("disable") => "disable_data_source",
            Some("import") => "import_frozen_bars",
            Some("observe-import") => "observe_frozen_acquisition",
            Some("seal-references") => "seal_references",
            Some("read-references") => "read_references",
            Some("list") => "list_recorded_revisions",
            Some("read") => "read_recorded_bars",
            _ => return ExitCode::from(2),
        },
        _ => return ExitCode::from(2),
    };
    let limit = 128 * 1024;
    let mut bytes = Vec::new();
    if io::stdin()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > limit
    {
        return ExitCode::from(2);
    }
    let Ok(input) = onlyalpha_json::parse_record(&bytes, limit) else {
        return ExitCode::from(2);
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    let Ok(api) = AdmissionOperator::from_env() else {
        return ExitCode::FAILURE;
    };
    runtime.block_on(async {
        let result = api.dispatch(op, &input).await;
        let closed = api.close().await;
        match (result, closed) {
            (Ok(data), Ok(())) => {
                println!("{data}");
                ExitCode::SUCCESS
            }
            (Err(error), _) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
            (_, Err(error)) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    })
}
