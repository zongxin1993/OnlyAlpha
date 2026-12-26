//! 通过插件与 Runtime 的公开入口验证归档回放，模拟时钟和费率仅用于本组金样。
#[path = "../../../examples/strategy/moving_average_strategy.rs"]
mod moving_average_strategy;
#[path = "support/archive_spot.rs"]
mod spot;
#[path = "support/archive_usdm.rs"]
mod usdm;
#[path = "../../../examples/strategy/weekly_momentum_top10.rs"]
mod weekly_momentum_top10;

use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, NativeInstrumentEntry, NativeInstrumentRegistry, NativePortfolioEntry,
        NativePortfolioRegistry, PortfolioStrategy, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
};
use onlyalpha_wasm_host::sha256_hex;
use std::{env, error::Error, fs, path::PathBuf, sync::OnceLock};

struct ReplayRunner {
    kernel: String,
    registry: &'static NativeInstrumentRegistry,
}

// 单一宿主每次启动只能安装一张完整的原生入口表，单独选例也使用同一组入口。
fn runner() -> &'static ReplayRunner {
    static ENTRIES: [NativeInstrumentEntry; 3] = [
        NativeInstrumentEntry::of::<moving_average_strategy::MovingAverageStrategy>(),
        NativeInstrumentEntry::of::<usdm::LongRoundTrip>(),
        NativeInstrumentEntry::of::<usdm::archive::ArchiveRoundTrip>(),
    ];
    static HOST: OnceLock<ReplayRunner> = OnceLock::new();
    HOST.get_or_init(|| {
        let kernel = sha256_hex(&fs::read(env::current_exe().unwrap()).unwrap());
        let registry = NativeInstrumentRegistry::install(&kernel, &ENTRIES).unwrap();
        ReplayRunner { kernel, registry }
    })
}

fn inputs() -> PathBuf {
    env::var_os("ONLYALPHA_BACKTEST_INPUT_DIR")
        .expect("缺少 Binance 归档目录")
        .into()
}

#[test]
fn spot_monthly_archive_and_market_component_replay() -> Result<(), Box<dyn Error>> {
    spot::check(&inputs(), runner())
}

#[test]
fn usdm_recorded_tls_history_replay() -> Result<(), Box<dyn Error>> {
    usdm::check_history(runner())
}

#[test]
fn usdm_official_archive_replay() -> Result<(), Box<dyn Error>> {
    usdm::archive::check(&inputs(), runner())
}

#[test]
fn weekly_momentum_author_loads_through_registry() -> Result<(), Box<dyn Error>> {
    use weekly_momentum_top10::WeeklyMomentumTop10;
    static ENTRIES: [NativePortfolioEntry; 1] = [NativePortfolioEntry::of::<WeeklyMomentumTop10>()];
    let registry = NativePortfolioRegistry::install(&runner().kernel, &ENTRIES)?;
    let name = WeeklyMomentumTop10::ENTRY_POINT;
    assert_eq!(name, "weekly_momentum_top10");
    let definition = StrategyDefinition::new(
        StrategySchedule::PortfolioWeeklyClose,
        sha256_hex(&registry.artifact_manifest(name)?),
        [(
            "momentum".into(),
            FactorBinding {
                revision: sha256_hex(b"momentum revision"),
                expression_sha256: sha256_hex(b"Delta($close,1)"),
            },
        )]
        .into(),
        Default::default(),
        StrategyInputBinding {
            universe_sha256: sha256_hex(b"universe"),
            bar_semantic_sha256: sha256_hex(b"bar"),
            calendar_version: sha256_hex(b"calendar"),
            visibility_policy_sha256: sha256_hex(b"visibility"),
        },
    )?;
    let loaded = registry.load(name, definition.clone())?;
    assert_eq!(loaded.definition(), &definition);
    assert_eq!(
        loaded.execution_fingerprint(),
        registry.load(name, definition)?.execution_fingerprint()
    );
    Ok(())
}
