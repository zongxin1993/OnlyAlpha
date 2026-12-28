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
    let Some(input) = read_input(io::stdin()) else {
        return ExitCode::from(2);
    };
    execute(op, input)
}

fn read_input(reader: impl Read) -> Option<onlyalpha_json::Value> {
    let limit = onlyalpha::admission::OperatorRequest::FRAME_LIMIT;
    let mut bytes = Vec::new();
    if reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > limit
    {
        return None;
    }
    onlyalpha_json::parse_record(&bytes, limit).ok()
}

#[test]
fn minute_capacity_accepts_a_daily_revision_list_and_bounds_the_input() {
    use onlyalpha_json::json;
    let parts = (0..731i64)
        .map(|day| {
            let start = 1_704_067_200_000_000_000 + day * 86_400_000_000_000;
            json!({"integration_id":"f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68",
            "integration_revision_fingerprint":"a".repeat(64),
            "market_data_revision_fingerprint":format!("{day:064x}"),
            "start_ns":start,"end_ns":start + 86_400_000_000_000})
        })
        .collect::<Vec<_>>();
    let record = json!({"source":{"kind":"RECORDED_RANGE","parts":parts}});
    let mut raw = onlyalpha_json::compact_bytes(&record);
    assert!(raw.len() > 128 * 1024);
    assert!(read_input(&raw[..]) == Some(record));
    raw.resize(onlyalpha::admission::OperatorRequest::FRAME_LIMIT + 1, b' ');
    assert!(read_input(&raw[..]).is_none());
}

fn execute(op: &str, input: onlyalpha_json::Value) -> ExitCode {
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
