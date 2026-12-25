//! Untrusted declarations for the worker's capability filter. No installation,
//! Generation, work binding or execution authority is created by these cases.

use onlyalpha::admission::RunCommandKind::{Backtest, Research};
use onlyalpha::runtime_generation::{Error, execution_advertised};
use onlyalpha_json::{Value, json};

fn declaration(capabilities: &Value, probe: &Value) -> Value {
    json!({
        "loaded_image": {"execution_capabilities": capabilities},
        "catalog": {"installed_probe": probe},
        "tested_core": {"probe": probe},
    })
}

fn untrusted_evidence(kind: &str) -> Value {
    let hash = "a".repeat(64);
    match kind {
        "RESEARCH" => json!({
            "contract":"ONLYALPHA_TIME_SERIES_EXECUTION_PROBE_V1",
            "complete_pairs":[4,4], "altered_body_rejected":true,
            "altered_binding_rejected":true, "content_sha256":hash,
        }),
        "BACKTEST" => json!({
            "contract":"ONLYALPHA_SPOT_EXECUTION_PROBE_V2",
            "execution_config_version":5, "account_checkpoint_version":6, "final_quantity":"0",
            "bars":6, "trades":2, "fill_sequences":[4,6],
            "fees":"0.00200000", "final_cash":"9999.99760000",
            "artifact_size":2_282_960,
            "artifact_sha256":"1305fe41c9aa95247ed89537ab8720729787c8e0a013dc96c42dcd3e49a6d395",
            "altered_body_rejected":true, "altered_binding_rejected":true,
            "content_sha256":hash,
        }),
        _ => panic!("未知的执行探针类别"),
    }
}

include!("../../issue/test_storage_generation_capabilities.rs");
