//! 独立模拟时钟与规则，仅核验当前映像的计算能力，不代表历史市场证据。
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::failure::Stage;
use super::simulation::{LIMIT, minimum_notional, simulated_run};
use super::*;
use onlyalpha_json::{encode_record, parse_record};
use std::fs;

pub(in crate::worker) fn probe(image_sha: &str) -> Result<Value> {
    verify_probe(&market_probe_bytes()?, image_sha, false)
}

pub(crate) fn market_probe_bytes() -> Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd =
        open("/artifacts/spot-probe.wasm", flags, Mode::empty()).map_err(|_| Error::Missing)?;
    let mut file = fs::File::from(fd);
    let meta = file.metadata().map_err(|_| Error::Unavailable)?;
    if !meta.is_file() || meta.len() != PROBE_SIZE as u64 {
        return Err(Error::RuleInstallation);
    }
    let bytes = crate::storage::protected_files::read_bounded(&mut file, PROBE_SIZE)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() != PROBE_SIZE || sha256_hex(&bytes) != PROBE_SHA256 {
        return Err(Error::RuleInstallation);
    }
    Ok(bytes)
}

/// 独立功能验证复用同一模拟向量，不授予安装或执行资格。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn verify_spot_probe(bytes: &[u8]) -> Result<Value> {
    let image = std::env::current_exe()
        .and_then(fs::read)
        .map_err(|_| Error::Unavailable)?;
    let image_sha = sha256_hex(&image);
    let proof = verify_probe(bytes, &image_sha, true)?;
    // 横盘时没有协议回执，冷读仍须核对原生回调身份。
    let (run, policy) = super::simulation::simulated_prices(
        bytes,
        &image_sha,
        "spot-execution-probe",
        "0.01",
        minimum_notional(),
        ["100.00"; 6],
    )?;
    let idle = run.complete(policy)?;
    if idle.session().economic_result()["execution"]["trade_count"] != 0 {
        return Err(Error::Corrupt);
    }
    checked(crate::publication::check_probe(
        &idle
            .completion_bytes()
            .map_err(ComputationFailure::encode)?,
        super::simulation::START,
        &super::economic_trace::digest(&idle)?,
    ))?;
    verify_baseline_failures(bytes, &image_sha)?;
    Ok(proof)
}

// 单独的受控反例不参与 G01 签发。每例重开组件和回放，先走原准备验证。
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn verify_baseline_failures(bytes: &[u8], image_sha: &str) -> Result<()> {
    // 首根基准名义额为 100 × 1.0002 × 0.00001 = 0.0010002，低于 0.10。
    let notional = json!({
        "filterType":"NOTIONAL","minNotional":"0.10","applyMinToMarket":true,
        "maxNotional":"10000","applyMaxToMarket":false,"avgPriceMins":0,
    });
    for (id, quantity, filter, code, terminal) in [
        (
            "spot-probe-notional",
            "0.00001",
            notional,
            "SPOT_SIMULATION_NOTIONAL",
            true,
        ),
        (
            "spot-probe-min-notional",
            "0.00001",
            minimum_notional(),
            "SPOT_SIMULATION_MIN_NOTIONAL",
            true,
        ),
        // 同为 Invalid，超过 LOT_SIZE.maxQty 不在本次明确的终局拒绝范围内。
        (
            "spot-probe-lot",
            "10.00001",
            minimum_notional(),
            "SPOT_SIMULATION_LOT_SIZE",
            false,
        ),
    ] {
        let (run, policy) = simulated_run(bytes, image_sha, id, quantity, filter)?;
        run.validate(&policy)?;
        let failure = run.compute(policy).err().ok_or(Error::Corrupt)?;
        let ComputationFailure::InvalidBaselineQuote {
            code: actual,
            source,
        } = &failure
        else {
            return Err(Error::Corrupt);
        };
        let expected =
            terminal.then(|| json!({"category":"EXECUTION_REJECTED","stage":"FINISH","code":code}));
        let rejection = failure.rejection();
        // 同一原始错误脱离报价类型后，不能单凭文本认定终局拒绝。
        if actual != code
            || rejection != expected
            || ComputationFailure::execution(Stage::Finish, source.clone())
                .rejection()
                .is_some()
        {
            return Err(Error::Corrupt);
        }
        if let Some(error) = rejection {
            checked(crate::worker::pipe::check_probe_rejection(id, error))?;
        }
    }
    Ok(())
}

fn fixture(bytes: &[u8], image_sha: &str) -> Result<(Run, SpotPolicy)> {
    simulated_run(
        bytes,
        image_sha,
        "spot-execution-probe",
        "0.01",
        minimum_notional(),
    )
}

fn verify_probe(bytes: &[u8], image_sha: &str, check_transport: bool) -> Result<Value> {
    if bytes.len() != PROBE_SIZE || sha256_hex(bytes) != PROBE_SHA256 {
        return Err(Error::RuleInstallation);
    }
    let (payload, hashes) = {
        let (run, policy) = fixture(bytes, image_sha)?;
        let validation = run.validate(&policy)?;
        if validation["observations"] != 6
            || validation["minimum_observations"] != json!([2, 3])
            || validation["complete_rows"] != 4
            || validation["callback_count"] != 6
        {
            return Err(Error::Corrupt);
        }
        let local = run.complete(policy)?;
        let mut hashes = json!({});
        crate::worker::pipe::EconomicDigests::from_proof(&local)?.record(&mut hashes);
        let payload = local
            .completion_bytes()
            .map_err(ComputationFailure::encode)?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if check_transport {
            checked(crate::worker::pipe::check_probe_frames(
                bytes, &payload, &local,
            ))?;
            checked(crate::publication::check_probe(
                &payload,
                super::simulation::START,
                hashes["economic_trace_v1_sha256"]
                    .as_str()
                    .ok_or(Error::Corrupt)?,
            ))?;
        }
        (payload, hashes)
    };
    // A separate instance must be able to derive the same complete original record.
    let (run, policy) = fixture(bytes, image_sha)?;
    let proof = run.verify(&policy, &payload)?;
    let result = proof.economic_result();
    if hashes["economic_sha256"] != sha256_hex(&onlyalpha_json::compact_bytes(result))
        || hashes["economic_trace_v1_sha256"]
            != "df56956ee1b81a54c4f6ad851683c92cd258cc004eab3ba3d9a74a0ba4442c4f"
    {
        return Err(Error::Corrupt);
    }
    let evidence = proof.causal_evidence();
    let configuration = &evidence["execution_binding"]["configuration"];
    let checkpoint = &evidence["account_checkpoint"];
    let positions = result["final_positions"].as_array().ok_or(Error::Corrupt)?;
    let [position] = positions.as_slice() else {
        return Err(Error::Corrupt);
    };
    let account = &result["final_account"];
    let trades = &result["execution"]["trade_count"];
    let opens = proof
        .execution_facts()
        .iter()
        .filter(|row| row["family"] == "OPEN")
        .map(|row| &row["body"])
        .collect::<Vec<_>>();
    let fills = opens
        .iter()
        .enumerate()
        .filter(|(_, open)| open["status"] == "FILLED")
        .map(|(i, _)| i + 1)
        .collect::<Vec<_>>();
    if configuration != run.configuration.record()
        || configuration != &result["scope"]
        || configuration["schema_version"] != 5
        || configuration["account_checkpoint_version"] != 6
        || configuration["admission_limits"]
            != json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"})
        || checkpoint["schema_version"] != 6
        || position["instrument"] != "BTCUSDT.BINANCE"
        || position["snapshot"]["status"] != "CLOSED"
        || position["snapshot"]["quantity"] != "0"
        || proof.close_curve().len() != 6
        || opens.len() != 6
        || trades != 2
        || fills != [4, 6]
        || opens[3]["signal"]["side"] != "BUY"
        || opens[5]["signal"]["side"] != "SELL"
        || account["cash"] != "9999.99760000"
        || account["fees"] != "0.00200000"
        || proof.digest() != sha256_hex(&payload)
    {
        return Err(Error::Corrupt);
    }
    let original = checked(parse_record(&payload, LIMIT))?;
    let rejects = |altered: &Value| -> Result<bool> {
        let resealed = checked(encode_record(altered, LIMIT))?;
        Ok(sha256_hex(&resealed) != proof.digest() && run.verify(&policy, &resealed).is_err())
    };
    let mut altered = original.clone();
    altered["economic_result"]["final_account"]["cash"] = json!("10000.00000000");
    let body_rejected = rejects(&altered)?;
    let mut altered = original;
    let evidence = &mut altered["causal_evidence"];
    evidence["execution_binding"]["resolver"]["market_artifact_sha256"] =
        json!(sha256_hex(b"different-market"));
    evidence["run"]["execution"] = json!(sha256_hex(&checked(encode_record(
        &evidence["execution_binding"],
        LIMIT
    ))?));
    let binding_rejected = rejects(&altered)?;
    if !body_rejected || !binding_rejected {
        return Err(Error::Corrupt);
    }
    Ok(json!({
        "contract":"ONLYALPHA_SPOT_EXECUTION_PROBE_V2","bars":proof.close_curve().len(),
        "execution_config_version":configuration["schema_version"],
        "account_checkpoint_version":checkpoint["schema_version"],
        "final_quantity":position["snapshot"]["quantity"],
        "trades":trades,"fill_sequences":fills,"fees":account["fees"],"final_cash":account["cash"],
        "altered_body_rejected":body_rejected,"altered_binding_rejected":binding_rejected,
        "artifact_size":bytes.len(),"artifact_sha256":PROBE_SHA256,"content_sha256":proof.digest(),
    }))
}
