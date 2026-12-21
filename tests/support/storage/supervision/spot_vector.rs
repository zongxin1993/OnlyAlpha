//! 子进程和父端分别用当前 storage 映像、真实市场组件和独立 Runtime 重开六根模拟输入。
use crate::sha256 as sha256_hex;
use moving_average_strategy::MovingAverageStrategy;
use onlyalpha::runtime_generation::Error;
use onlyalpha_json::{Value, json};
use onlyalpha_strategy::callback::{
    InstrumentStrategy, NativeInstrumentEntry, NativeInstrumentRegistry,
};
use onlyalpha_wasm_host::spot_market::SpotPolicy;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[path = "../../../../src/worker/spot/calculation.rs"]
mod calculation;
#[path = "../../../../src/worker/spot/failure.rs"]
mod failure;
#[path = "../../../../examples/strategy/moving_average_strategy.rs"]
mod moving_average_strategy;
#[path = "../../../../src/worker/spot/simulation.rs"]
mod simulation;

const PROBE_SIZE: usize = 2_281_870;
const PROBE_SHA256: &str =
    "0b3e233af00417c7268e75ad13fb484a2de19a4d583907084aba51d867530058";
const MOVING_AVERAGE_ENTRY: &str = MovingAverageStrategy::ENTRY_POINT;

fn current_image() -> &'static str {
    static IMAGE: OnceLock<String> = OnceLock::new();
    IMAGE.get_or_init(|| {
        #[cfg(target_os = "linux")]
        let mut file = File::open("/proc/self/exe").unwrap();
        // 这里只识别私有 storage 测试映像，不作为 Worker 的部署证明。
        #[cfg(target_os = "macos")]
        let mut file = File::open(std::env::current_exe().unwrap()).unwrap();
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        loop {
            let n = file.read(&mut buffer).unwrap();
            if n == 0 {
                return hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            }
            hash.update(&buffer[..n]);
        }
    })
}

fn registry_for_executable(image: &str) -> Result<&'static NativeInstrumentRegistry, Error> {
    static REGISTRY: OnceLock<&'static NativeInstrumentRegistry> = OnceLock::new();
    static ENTRIES: [NativeInstrumentEntry; 1] =
        [NativeInstrumentEntry::of::<MovingAverageStrategy>()];
    assert_eq!(image, current_image());
    Ok(*REGISTRY.get_or_init(|| NativeInstrumentRegistry::install(image, &ENTRIES).unwrap()))
}

pub(super) fn probe_directory() -> PathBuf {
    #[cfg(target_os = "linux")]
    return PathBuf::from("/artifacts");
    #[cfg(target_os = "macos")]
    {
        let path = PathBuf::from(crate::required("ONLYALPHA_BACKTEST_MARKET_WASM"));
        assert_eq!(path, path.canonicalize().unwrap());
        assert_eq!(path.file_name().unwrap(), "spot-probe.wasm");
        let directory = path.parent().unwrap();
        assert!(directory.metadata().unwrap().permissions().readonly());
        directory.to_owned()
    }
}

pub(super) struct Fixture {
    run: calculation::Run,
    policy: SpotPolicy,
    below: bool,
}

pub(super) fn fixture(directory: &Path, below: bool) -> Fixture {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(directory.join("spot-probe.wasm"))
        .unwrap();
    let metadata = file.metadata().unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.len(), PROBE_SIZE as u64);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        assert!(metadata.permissions().readonly());
        assert_eq!(metadata.nlink(), 1);
    }
    let mut bytes = Vec::new();
    file.take(PROBE_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len(), PROBE_SIZE);
    assert_eq!(sha256_hex(&bytes), PROBE_SHA256);
    let (run, policy) = simulation::simulated_run(
        &bytes,
        current_image(),
        "spot-terminal-probe",
        if below { "0.00001" } else { "0.01" },
        simulation::minimum_notional(),
    )
    .unwrap();
    Fixture { run, policy, below }
}

impl Fixture {
    pub(super) fn compute(self) -> Result<Vec<u8>, Value> {
        self.run.compute(self.policy).map_err(|cause| {
            assert!(self.below);
            let error = cause.rejection().expect("缺少已证实的终局拒绝");
            let expected = json!({
                "category": "EXECUTION_REJECTED",
                "stage": "FINISH",
                "code": "SPOT_SIMULATION_MIN_NOTIONAL"
            });
            assert_eq!(error, expected);
            error
        })
    }

    pub(super) fn verify(self, body: &[u8]) {
        assert!(!self.below);
        let proof = self.run.verify(&self.policy, body).unwrap();
        assert_eq!(proof.digest(), sha256_hex(body));
        assert_eq!(proof.close_curve().len(), 6);
        assert_eq!(proof.economic_result()["execution"]["trade_count"], 2);
        assert_eq!(
            proof.economic_result()["final_account"]["cash"],
            "9999.99760000"
        );
    }
}

pub(super) fn reject_encoding_as_execution(error: &Value) {
    // 验证结果编码失败不能冒充由交易规则产生的拒绝。
    let encoding = onlyalpha_json::encode_record(error, 1).unwrap_err();
    let cause = failure::ComputationFailure::ValidationEncoding(encoding);
    assert!(cause.rejection().is_none());
}
