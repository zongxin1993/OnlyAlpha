//! Historical validation under one deployment-frozen continuous Spot simulation rule.
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlySessionType,
    instrument::OnlyInstrument,
    market::{OnlyBar, OnlyBarSemantic},
    time::OnlyTimestamp,
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use onlyalpha_market_crypto::{reference::raw_sha256, spot::SpotRuleSnapshot};
use onlyalpha_wasm_guest::market_history::exports::onlyalpha::provider::market_history::*;

const CONFIG_LIMIT: usize = 4096;
const SNAPSHOT_LIMIT: usize = 128 * 1024;
const BAR_LIMIT: usize = 16 * 1024;
const MINUTE_NS: i64 = 60_000_000_000;

struct Market;
struct FrozenRules {
    profile: RuleProfile,
    instrument: OnlyInstrument,
    semantic: OnlyBarSemantic,
    volume_digits: u8,
}

impl Guest for Market {
    type Rules = FrozenRules;

    fn metadata() -> Declaration {
        Declaration {
            plugin_id: "onlyalpha-market-crypto".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    fn bind(configuration: Vec<u8>, snapshot: Vec<u8>) -> Result<Rules, String> {
        freeze(&configuration, &snapshot)
            .map(Rules::new)
            .map_err(str::to_owned)
    }
}

fn freeze(configuration: &[u8], snapshot: &[u8]) -> Result<FrozenRules, &'static str> {
    const CONFIG: &str = "SPOT_HISTORY_RULE_CONFIG";
    const SNAPSHOT: &str = "SPOT_HISTORY_RULE_SNAPSHOT";
    let input = parse_record(configuration, CONFIG_LIMIT).map_err(|_| CONFIG)?;
    let version = input["rule_version"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 96)
        .ok_or(CONFIG)?;
    let minutes = input["period_minutes"]
        .as_u64()
        .filter(|n| matches!(n, 1 | 3 | 5 | 15 | 30 | 60 | 120 | 240))
        .ok_or(CONFIG)? as u16;
    let from_ns = input["from_ns"].as_i64().ok_or(CONFIG)?;
    let until_ns = input["until_ns"]
        .as_i64()
        .filter(|n| *n > from_ns)
        .ok_or(CONFIG)?;
    let captured = input["captured_at_ns"].as_i64().ok_or(CONFIG)?;
    let snapshot_sha256 = raw_sha256(snapshot);
    let expected = json!({
        "schema_version":1,"rule_version":version,"market":"CRYPTO_SPOT","instrument":"BTCUSDT.BINANCE",
        "calendar":"UTC_CONTINUOUS","basis":"FROZEN_SIMULATION","period_minutes":minutes,
        "from_ns":from_ns,"until_ns":until_ns,"captured_at_ns":captured,"snapshot_sha256":snapshot_sha256
    });
    if encode_record(&expected, CONFIG_LIMIT).map_err(|_| CONFIG)? != configuration {
        return Err(CONFIG);
    }
    let source = parse_record(snapshot, SNAPSHOT_LIMIT).map_err(|_| SNAPSHOT)?;
    let symbols = source["symbols"]
        .as_array()
        .filter(|s| s.len() == 1)
        .ok_or(SNAPSHOT)?;
    let raw = &symbols[0];
    let captured = SpotRuleSnapshot::capture(
        raw.clone(),
        OnlyTimestamp::from_unix_nanos(captured.into()),
        &format!("exchangeInfo#{snapshot_sha256}"),
    )
    .map_err(|_| SNAPSHOT)?;
    let instrument = captured.model_instrument().map_err(|_| SNAPSHOT)?;
    let volume_digits = raw["baseAssetPrecision"]
        .as_u64()
        .filter(|n| *n <= 18)
        .ok_or(SNAPSHOT)? as u8;
    let semantic = OnlyBarSemantic::fixed_duration(minutes.into(), None).map_err(|_| CONFIG)?;
    Ok(FrozenRules {
        profile: RuleProfile {
            rule_version: version.into(),
            market: "CRYPTO_SPOT".into(),
            instrument: instrument.specification().instrument_id().to_string(),
            from_ns,
            until_ns,
            basis: "FROZEN_SIMULATION".into(),
            minutes,
            configuration_sha256: raw_sha256(configuration),
            snapshot_sha256,
        },
        instrument,
        semantic,
        volume_digits,
    })
}

impl GuestRules for FrozenRules {
    fn profile(&self) -> RuleProfile {
        self.profile.clone()
    }

    fn check_page(
        &self,
        request: Window,
        offset: u32,
        bars: Vec<Vec<u8>>,
    ) -> Result<(), Violation> {
        let rejected = |row, code: &str| Violation {
            row,
            code: code.into(),
        };
        if request.instrument != self.profile.instrument || request.minutes != self.profile.minutes
        {
            return Err(rejected(None, "SPOT_HISTORY_INSTRUMENT_OR_PERIOD"));
        }
        if request.start_ns < self.profile.from_ns || request.end_ns > self.profile.until_ns {
            return Err(rejected(None, "SPOT_HISTORY_RULE_COVERAGE"));
        }
        let stride = MINUTE_NS * i64::from(request.minutes);
        if request.start_ns >= request.end_ns
            || request.start_ns.rem_euclid(stride) != 0
            || request.end_ns.rem_euclid(stride) != 0
        {
            return Err(rejected(None, "SPOT_HISTORY_GRID"));
        }
        if bars.is_empty() || bars.len() > 8 {
            return Err(rejected(None, "SPOT_HISTORY_PAGE_SIZE"));
        }
        for (position, bytes) in bars.into_iter().enumerate() {
            let index = offset
                .checked_add(position as u32)
                .ok_or_else(|| rejected(None, "SPOT_HISTORY_OFFSET"))?;
            let timestamp = i128::from(request.start_ns) + i128::from(index) * i128::from(stride);
            let end = timestamp + i128::from(stride);
            let bad = |code| rejected(Some(index), code);
            let record: Value =
                parse_record(&bytes, BAR_LIMIT).map_err(|_| bad("SPOT_HISTORY_BAR"))?;
            let bar = OnlyBar::from_record(&record).map_err(|_| bad("SPOT_HISTORY_BAR"))?;
            if end > i128::from(request.end_ns)
                || bar.bar_start().timestamp().total_nanoseconds() != timestamp
                || bar.bar_end().timestamp().total_nanoseconds() != end
                || bar.bar_type().semantic() != &self.semantic
                || bar.instrument_id() != self.instrument.specification().instrument_id()
                || bar.session_type() != &OnlySessionType::Continuous
                || bar.trading_day() != &bar.bar_start().date()
            {
                return Err(bad("SPOT_HISTORY_CALENDAR_GRID"));
            }
            if !*bar.is_closed() || bar.ts_event() != bar.bar_end() {
                return Err(bad("SPOT_HISTORY_CLOSE"));
            }
            for price in [bar.open(), bar.high(), bar.low(), bar.close()] {
                if price.value().is_zero()
                    || price.value().is_negative()
                    || !self
                        .instrument
                        .specification()
                        .validates_price(price)
                        .unwrap_or(false)
                {
                    return Err(bad("SPOT_HISTORY_PRICE"));
                }
            }
            // Traded volume is an aggregate. A minimum order size or LOT_SIZE step
            // does not constrain it, including minutes in which no trade occurred.
            if bar.volume().precision() > self.volume_digits {
                return Err(bad("SPOT_HISTORY_VOLUME_PRECISION"));
            }
        }
        Ok(())
    }
}

onlyalpha_wasm_guest::market_history::export!(Market with_types_in onlyalpha_wasm_guest::market_history);
