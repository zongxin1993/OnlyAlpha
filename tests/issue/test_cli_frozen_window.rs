#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn compute_pipe_replays_frozen_short_window_without_execution_authority() {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    use onlyalpha_json::{encode_record, json, parse_record};
    use onlyalpha_runtime::research::time_series::{Sampling, Study};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let bar = 60_000_000_000_i64;
    let factor = FactorExpr::compile("Mean($close, 3)").unwrap();
    let study = Study::new(
        3 * bar,
        13 * bar,
        bar,
        1,
        Sampling {
            expected_block_length: 5,
            replicates: 4096,
            confidence_bps: 9500,
            seed: [13; 32],
        },
    )
    .unwrap();
    // CLI 测试映像和正式程序不同。使用同映像的私有子进程验证 Linux 管道与
    // 原计算、末帧和 EOF，不给产品 CLI 增加跳过安装或 Generation 的执行入口。
    #[cfg(target_os = "linux")]
    if controlled_child() {
        linux::verify_parent_and_pipes().unwrap();
        std::io::stdout().write_all(b"\nPIPES_VERIFIED\n").unwrap();
        let request = frame::read_frame(&mut std::io::stdin().lock(), frame::INPUT, true).unwrap();
        assert_eq!(request["protocol"], frame::VERSION);
        let digest =
            onlyalpha_wasm_host::sha256_hex(&frame::encode(&request, frame::INPUT).unwrap());
        let result = panel::compute(&request["input"], &study).map(|value| value.into_members());
        let done = frame::write_research_result(&mut std::io::stdout().lock(), &digest, result);
        std::process::exit(i32::from(done.is_err()));
    }
    let rows = [
        "8", "8", "8", "16", "32", "16", "8", "32", "16", "8", "4", "8",
    ]
    .into_iter()
    .zip(1..)
    .map(|(v, n)| json!([n * bar, v]))
    .collect::<Vec<_>>();
    let request = json!({
        "protocol":"ONLYALPHA_TIME_SERIES_PIPE_V1",
        "scope":{"run":"b1010000-0000-4000-8000-000000000001","number":1,
            "attempt":"b1010000-0000-4000-8000-000000000002",
            "worker":"b1010000-0000-4000-8000-000000000003",
            "generation":"ab".repeat(32),"binding":"fe".repeat(32)},
        "input":{"instrument":"PROBE.ONLYALPHA","rows":rows,"warmup":2,
            "snapshot":"13".repeat(32),"revision":"14".repeat(32),"expression":factor.source(),
            "graph":factor.fingerprint(),"observations_start_ns":3*bar,"observations_end_ns":13*bar,
            "forecast_bars":1,"study":study.to_record(),
            "sampling":{"expected_block_length":5,"replicates":4096,"confidence_bps":9500,"seed":"0d".repeat(32)}}
    });
    let mut prior = None;
    for number in [1, 2, 3] {
        let mut frame = request.clone();
        frame["scope"]["number"] = json!(number);
        frame["scope"]["attempt"] = json!(format!("b1010000-0000-4000-8000-{number:012}"));
        if number == 3 {
            frame["input"]["rows"][2][0] = json!(bar);
        }
        let bytes = encode_record(&frame, 1024 * 1024).unwrap();
        #[cfg(target_os = "macos")]
        let (mut cmd, _parent) = compute("onlyalpha-research-compute");
        #[cfg(target_os = "linux")]
        let mut cmd =
            linux_child("compute_pipe_replays_frozen_short_window_without_execution_authority");
        let mut child = cmd.spawn().unwrap();
        #[cfg(target_os = "linux")]
        ready(&mut child);
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        input.write_all(&bytes).unwrap();
        drop(input);
        let out = child.wait_with_output().unwrap();
        #[cfg(target_os = "macos")]
        let wire = out.stdout.strip_prefix(b"\0\0\0\x04null").unwrap();
        #[cfg(target_os = "linux")]
        let wire = out.stdout.as_slice();
        assert!(wire.len() >= 4, "缺少终结帧长度");
        assert_eq!(
            u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize,
            wire.len() - 4
        );
        let response = parse_record(&wire[4..], 4 * 1024 * 1024).unwrap();
        let digest = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(response["request_sha256"], digest);
        assert_eq!(response["end"], true);
        if number == 3 {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(
                response,
                json!({
                    "protocol":"ONLYALPHA_TIME_SERIES_PIPE_V1",
                    "request_sha256":digest,"error":"RESEARCH_EXECUTION_REJECTED","end":true
                })
            );
            continue;
        }
        assert!(out.status.success());
        let members = &response["members"];
        assert_eq!(members.as_object().unwrap().len(), 4);
        assert_eq!(members["CALCULATION_VALUES"][2]["feature"], "8");
        assert_eq!(members["CALCULATION_VALUES"][2]["target"], "1");
        assert_eq!(members["STATISTICS"].as_array().unwrap().len(), 2);
        if let Some(first) = prior.replace(members.clone()) {
            assert_eq!(first, *members);
        }
    }
}
