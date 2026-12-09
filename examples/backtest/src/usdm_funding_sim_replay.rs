//! Evidence and assertions for one offline funding settlement using real source rows.
use super::{
    ReplayRunner, ReplaySample, funding_sim_evidence, instrument, replay, run_configured_sample,
};
use onlyalpha_data_source_binance::{
    spot_archive::SpotMinuteArchive,
    spot_normalize,
    usdm_archive::{UsdmArchiveKind, UsdmMinuteArchive},
    usdm_funding_replay::{SOURCE, TardisFundingObservation},
};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    market::OnlyBar,
    market_rules::OnlyStaticLimitRules,
    market_source::OnlyMarketSourceCut,
    numeric::{OnlyDecimal, only_add},
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
use onlyalpha_runtime::{
    CompletedSession, EventOutcome, TradingEvent, TradingRunError, TradingRunState,
    research::Cell,
    trading::{StrategyDecision, backtest::Source},
};
use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult,
};
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};
use std::{error::Error, path::Path};

const RULES: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-funding-sim-rules-v1.json");
const CONFIGURATION: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-funding-sim-configuration-v1.json");
const PREVIOUS_CONFIGURATION: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-run-configuration.json");
const RULES_SHA256: &str = "3b7110d96dbc0908331f735384e23edb196c77a43a5b0e90b97b63efebdc5d9a";
const CONFIGURATION_SHA256: &str =
    "87192db908d70e4892ea89a49c4ccfd35a058f05e4d8dfffbcfd47b9d1b244b6";
const SCENARIO: &str = "binance-usdm-funding-sim-2026-12-01-v1";
const DAY_MS: i64 = 1_796_083_200_000;
const WINDOW_START_MS: i64 = 1_796_111_640_000;
const BOUNDARY_MS: i64 = 1_796_112_000_000;
const BOUNDARY: u64 = 1_796_112_000_000_000_000;
const OPEN_AT: u64 = 1_796_111_760_000_000_000;
const FILL_AT: u64 = 1_796_111_820_000_000_000;
const SECOND: u64 = 1_000_000_000;
const MARK_DELAY: u64 = SECOND;
const VISIBLE_AT: u64 = BOUNDARY + 20 * SECOND;
const ECONOMIC_CLOCK: u64 = BOUNDARY + 21 * SECOND;
const TERMINAL: u64 = BOUNDARY + 22 * SECOND;
const QUANTITY: &str = "0.002";
const TICK: &str = "0.10";
const RATE: &str = "0.00009480";
const MARK_PRICE: &str = "60669.90000000";
const RAW_LINE_SHA256: &str = "a7b7d8ad4d273062a7c99274db864e0c3787cc255d9d93ce12c5708d9d1979b8";
const CASH_AFTER_FILL: &str = "99.93940670";
const CASH_AFTER_FUNDING: &str = "99.92790369";
const FUNDING_CASH: &str = "-0.01150301";

pub(super) struct FundingLong;

impl InstrumentStrategy for FundingLong {
    const ENTRY_POINT: &'static str = "binance_usdm_funding_sim_long";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        if context.time.as_of != &OnlyTimestamp::from_unix_nanos(OPEN_AT.into()) {
            return InstrumentDecision::hold("outside the scenario entry time");
        }
        let Some(close) = context.factors.get("close")? else {
            return InstrumentDecision::hold("close is unavailable");
        };
        let intent = OnlyExecutionIntent::new(
            OnlyOrderSide::Buy,
            OnlyPositionSide::Long,
            OnlyPositionEffect::Open,
            OnlyCloseScope::Any,
            OnlyExposureConstraint::None,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            context.instrument.clone(),
            intent,
            QUANTITY.parse()?,
            only_add(close, &TICK.parse()?)?,
            OnlyTimeInForce::Gtc,
            "single funding settlement simulation",
        )?)
    }
}

struct Fixture {
    bars: Vec<OnlyBar>,
    contract_sha256: String,
    dataset: Value,
    spot_window: String,
    mark: UsdmMinuteArchive,
    index: UsdmMinuteArchive,
    instrument: OnlyInstrumentId,
    tardis_ndjson: String,
}

#[derive(Clone, PartialEq)]
struct OriginalObservation {
    line: usize,
    captured_at: String,
    raw: String,
    sha256: String,
}

impl OriginalObservation {
    fn evidence(&self) -> Value {
        json!({"line_zero_based": self.line, "tardis_captured_at": self.captured_at,
            "line_sha256": self.sha256})
    }
}

#[derive(Clone)]
struct Prepared {
    dataset_binding: String,
    data_version: String,
    rows: Vec<Value>,
    observations: Vec<OriginalObservation>,
    primary_line: usize,
}

impl Prepared {
    fn capture_evidence(&self) -> Value {
        json!({
            "primary_line_zero_based": self.primary_line,
            "observations": self.observations.iter().map(OriginalObservation::evidence).collect::<Vec<_>>(),
        })
    }
}

#[derive(PartialEq)]
struct Observation {
    time: OnlyTimestamp,
    close: Cell,
    intents: Vec<StrategyDecision>,
}

struct Replay {
    observations: Vec<Observation>,
    result: Result<(CompletedSession, Vec<Value>), (String, Value)>,
}

fn require(condition: bool, message: &str) -> Result<(), Box<dyn Error>> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn verify_configuration(bytes: &[u8]) -> Result<Value, Box<dyn Error>> {
    require(sha256_hex(RULES) == RULES_SHA256, "SIM_RULES_DIGEST")?;
    let rules: Value = serde_json::from_slice(RULES)?;
    let config: Value = serde_json::from_slice(bytes)?;
    let terms = &config["perpetual"];
    let canonical = terms["compiled_policy_json"]
        .as_str()
        .ok_or("SIM_RULES_POLICY_MISSING")?;
    let digest = terms["policy_fingerprint"]
        .as_str()
        .ok_or("SIM_RULES_POLICY_DIGEST")?;
    let policy: Value = serde_json::from_str(canonical)?;
    let market = onlyalpha_broker::digest(&rules["market"]);
    let account = onlyalpha_broker::digest(&rules["account"]);
    let binding = onlyalpha_broker::digest(&json!({
        "schema_version": 1, "scenario": SCENARIO, "rules_sha256": RULES_SHA256,
        "market_reference": market, "account_reference": account,
    }));
    require(
        policy["rules_sha256"] == RULES_SHA256
            && policy["market_reference"] == market
            && policy["account_reference"] == account
            && policy["rules_authority"] == rules["authority"]
            && policy["scenario"] == SCENARIO
            && policy["as_of"] == rules["as_of"]
            && policy["coverage_start"] == rules["market"]["coverage_start"]
            && policy["coverage_end"] == rules["market"]["coverage_end"]
            && policy["account_coverage_start"] == rules["account"]["coverage_start"]
            && policy["account_coverage_end"] == rules["account"]["coverage_end"]
            && policy["binding_fingerprint"] == binding
            && terms["market_binding"] == binding
            && terms["funding_schedule"] == rules["market"]["funding_schedule"]
            && terms["margin_segments"] == rules["account"]["margin_segments"]
            && terms["source"] == SOURCE,
        "SIM_RULES_PROJECTION",
    )?;
    OnlyStaticLimitRules::from_compiled_policy_json(canonical, digest)?;
    require(
        sha256_hex(bytes) == CONFIGURATION_SHA256,
        "SIM_CONFIGURATION_DIGEST",
    )?;
    Ok(config)
}

fn select_target(
    ndjson: &str,
) -> Result<
    (
        TardisFundingObservation<'_>,
        usize,
        Vec<OriginalObservation>,
    ),
    Box<dyn Error>,
> {
    let mut primary = None::<(i128, usize, TardisFundingObservation<'_>)>;
    let mut observations = Vec::new();
    for (index, raw) in ndjson.lines().enumerate() {
        let observation = TardisFundingObservation::parse(raw)?;
        let captured = observation.captured_at_nanos();
        require(
            (i128::from(BOUNDARY + 300 * SECOND)..i128::from(BOUNDARY + 480 * SECOND))
                .contains(&captured)
                && observation.symbol() == "BTCUSDT"
                && observation.funding_time_ms() == BOUNDARY_MS,
            "TARDIS_SETTLEMENT_SCOPE",
        )?;
        require(
            observation.rate().parse::<OnlyDecimal>()? == RATE.parse::<OnlyDecimal>()?
                && observation.mark_price().parse::<OnlyDecimal>()?
                    == MARK_PRICE.parse::<OnlyDecimal>()?,
            "TARDIS_SETTLEMENT_ECONOMICS",
        )?;
        observations.push(OriginalObservation {
            line: index,
            captured_at: observation.captured_at().into(),
            raw: raw.into(),
            sha256: sha256_hex(raw.as_bytes()),
        });
        if primary
            .as_ref()
            .is_none_or(|(at, line, _)| (captured, index) < (*at, *line))
        {
            primary = Some((captured, index, observation));
        }
    }
    let (_, primary_line, primary) = primary.ok_or("TARDIS_SETTLEMENT_MISSING")?;
    Ok((primary, primary_line, observations))
}

fn verify_archive_grid(spot: &[u8], contract: &[u8]) -> Result<Vec<&'static str>, Box<dyn Error>> {
    let rows = std::str::from_utf8(contract)?.lines().collect::<Vec<_>>();
    let mut missing = rows.clone();
    missing.remove(479);
    let mut duplicate = rows;
    duplicate[480] = duplicate[479];
    for (name, changed) in [("missing_minute", missing), ("duplicate_minute", duplicate)] {
        let changed = changed.join("\n");
        require(
            UsdmMinuteArchive::open(
                changed.as_bytes(),
                &sha256_hex(changed.as_bytes()),
                DAY_MS,
                UsdmArchiveKind::Contract,
            )
            .is_err(),
            &format!("archive parser accepted {name} with a recomputed digest"),
        )?;
    }
    let original = std::str::from_utf8(spot)?;
    let changed = original.replacen(",1796111999999999,", ",1796111999999998,", 1);
    require(
        changed != original
            && SpotMinuteArchive::open_microseconds(
                changed.as_bytes(),
                &sha256_hex(changed.as_bytes()),
                DAY_MS,
                1440,
            )
            .is_err(),
        "spot parser accepted off-by-one microsecond close",
    )?;
    Ok(vec![
        "missing_minute",
        "duplicate_minute",
        "spot_close_off_by_one_microsecond",
    ])
}

impl Fixture {
    fn load(directory: &Path) -> Result<Self, Box<dyn Error>> {
        let input = funding_sim_evidence::verify(directory)?;
        let instrument = instrument()?;
        let read = |archive: &funding_sim_evidence::VerifiedArchive, kind| {
            UsdmMinuteArchive::open(&archive.csv[..], &archive.sha256, DAY_MS, kind)
        };
        let bars = read(&input.contract, UsdmArchiveKind::Contract)?.bars(
            &instrument,
            WINDOW_START_MS,
            BOUNDARY_MS,
        )?;
        let mark = read(&input.mark, UsdmArchiveKind::Mark)?;
        let index = read(&input.index, UsdmArchiveKind::Index)?;
        let instrument_id = instrument.specification().instrument_id().clone();
        let spot = SpotMinuteArchive::open_microseconds(
            &input.spot.csv[..],
            &input.spot.sha256,
            DAY_MS,
            1440,
        )?;
        // These Spot precisions scope the corroborating bars. They do not set perpetual rules.
        let spot_instrument = spot_normalize::instrument(&json!({
            "symbol": "BTCUSDT", "baseAsset": "BTC", "quoteAsset": "USDT", "status": "TRADING",
            "filters": [
                {"filterType": "PRICE_FILTER", "tickSize": "0.01000000"},
                {"filterType": "LOT_SIZE", "stepSize": "0.00001000", "minQty": "0.00001000"},
            ],
        }))?;
        let spot_window = spot.bars(&spot_instrument, WINDOW_START_MS, BOUNDARY_MS)?;
        require(
            bars.len() == 6
                && spot_window.bars().len() == 6
                && bars
                    .iter()
                    .zip(spot_window.bars())
                    .all(|(contract, spot)| contract.bar_end() == spot.bar_end()),
            "ARCHIVE_REPLAY_SLOTS",
        )?;
        require(
            mark.mark_open(&instrument, BOUNDARY_MS)? == MARK_PRICE.parse::<OnlyDecimal>()?,
            "ARCHIVE_MARK_OPEN_MISMATCH",
        )?;
        let dataset = json!({
            "scenario": SCENARIO, "instrument": instrument_id.to_string(), "spot_instrument": "BTCUSDT.BINANCE",
            "source_manifest_sha256": input.manifest_sha256, "rules_sha256": RULES_SHA256,
            "configuration_sha256": CONFIGURATION_SHA256, "provenance": input.provenance,
            "archive_grid_rejections": verify_archive_grid(&input.spot.csv, &input.contract.csv)?,
            "window_start_ms": WINDOW_START_MS, "window_end_ms": BOUNDARY_MS,
            "ordinary_delay_ns": MARK_DELAY, "open_at_ns": OPEN_AT, "quantity": QUANTITY, "tick": TICK,
        });
        Ok(Self {
            bars,
            contract_sha256: input.contract.sha256,
            dataset,
            spot_window: spot_window.dataset_binding().into(),
            mark,
            index,
            instrument: instrument_id,
            tardis_ndjson: input.tardis_ndjson,
        })
    }

    fn settlement_row(&self, raw: &str, version: &str, at: u64) -> Result<Value, Box<dyn Error>> {
        Ok(TardisFundingObservation::parse(raw)?.source_row(
            &self.instrument,
            version,
            OnlyTimestamp::from_unix_nanos(at.into()).to_datetime_exact()?,
        )?)
    }

    fn prepare(&self, visible_at: u64) -> Result<Prepared, Box<dyn Error>> {
        self.prepare_observations(&self.tardis_ndjson, visible_at)
    }

    fn prepare_observations(
        &self,
        ndjson: &str,
        visible_at: u64,
    ) -> Result<Prepared, Box<dyn Error>> {
        let (original, primary_line, observations) = select_target(ndjson)?;
        let evidence = observations
            .iter()
            .map(OriginalObservation::evidence)
            .collect::<Vec<_>>();
        let dataset_binding = onlyalpha_broker::digest(&json!([
            self.dataset,
            self.spot_window,
            visible_at,
            primary_line,
            evidence
        ]));
        let data_version = format!("{SCENARIO}.{dataset_binding}");
        let instrument = instrument()?;
        let mut rows = self.mark.funding_sim_reference_rows(
            &instrument,
            WINDOW_START_MS,
            BOUNDARY_MS,
            &data_version,
            MARK_DELAY,
        )?;
        require(rows.len() == 6, "ARCHIVE_MARK_SLOTS")?;
        let ordinary = rows.last().ok_or("ARCHIVE_MARK_SLOTS")?["facts"][0].clone();
        let index_rows = self.index.funding_sim_reference_rows(
            &instrument,
            WINDOW_START_MS,
            BOUNDARY_MS,
            &data_version,
            MARK_DELAY,
        )?;
        require(index_rows.len() == 6, "ARCHIVE_INDEX_SLOTS")?;
        rows.extend(index_rows);
        let settlement = original.source_row(
            &self.instrument,
            &data_version,
            OnlyTimestamp::from_unix_nanos(visible_at.into()).to_datetime_exact()?,
        )?;
        let (exact, rate) = pair(&settlement)?;
        require(
            settlement["raw"] == observations[primary_line].raw
                && settlement["raw_sha256"] == observations[primary_line].sha256
                && exact["source_record_hash"].as_str().is_some()
                && exact["source_record_hash"] == rate["source_record_hash"]
                && exact["provider_evidence_id"] == rate["provider_evidence_id"]
                && exact["fact_id"] != rate["fact_id"]
                && exact["fact_id"] != ordinary["fact_id"]
                && exact["ts_event"] == ordinary["ts_event"]
                && exact["ts_init"] == rate["ts_init"]
                && ordinary["source_sequence"].as_i64() == Some(BOUNDARY_MS / 60_000 - 1)
                && exact["source_sequence"].as_i64() == Some(BOUNDARY_MS / 60_000)
                && exact["source_sequence"] == rate["source_sequence"],
            "TARDIS_SETTLEMENT_PAIR",
        )?;
        rows.push(settlement);
        Ok(Prepared {
            dataset_binding,
            data_version,
            rows,
            observations,
            primary_line,
        })
    }

    fn run(
        &self,
        prepared: &Prepared,
        runner: &ReplayRunner,
        config: &Value,
        terminal: u64,
        clocks: Vec<u64>,
    ) -> Result<Replay, Box<dyn Error>> {
        let source = Source::new(
            &self.contract_sha256,
            &self.contract_sha256,
            &prepared.dataset_binding,
            &prepared.data_version,
            1,
            self.bars.len() as u64,
        )?;
        let sample = ReplaySample {
            replay: replay(source, self.bars.clone())?,
            terminal_at: terminal.try_into()?,
            clocks,
            rows: prepared.rows.clone(),
            reference_source: SOURCE,
            data_version: &prepared.data_version,
            strategy_entry: FundingLong::ENTRY_POINT,
        };
        run_configured_sample(sample, runner, config.clone(), |mut task| {
            let mut observations = Vec::new();
            let result = task.run(|event, outcome| {
                if let (TradingEvent::Market(bar), EventOutcome::Market(outcome)) = (event, outcome)
                {
                    observations.push(Observation {
                        time: bar.timestamp().clone(),
                        close: outcome
                            .values()
                            .first()
                            .and_then(|factor| factor.first())
                            .cloned()
                            .flatten(),
                        intents: outcome.intents().to_vec(),
                    });
                }
                Ok(())
            });
            let result = match result {
                Ok(TradingRunState::Drained) => {
                    let (session, venue) = task.finish()?;
                    let actions = venue
                        .source_trace()
                        .iter()
                        .map(|entry| entry.record()["action"].clone())
                        .collect();
                    Ok((session, actions))
                }
                Err(TradingRunError::Source(error)) => {
                    require(
                        task.session()
                            .retained_facts()
                            .iter()
                            .all(|entry| entry.input()["op"] != "FUNDING"),
                        "unexpected funding retained after failed replay",
                    )?;
                    Err((error.to_string(), task.session().account_snapshot()?))
                }
                other => return Err(format!("unexpected funding Runtime outcome {other:?}").into()),
            };
            Ok(Replay {
                observations,
                result,
            })
        })
    }
}

fn pair(row: &Value) -> Result<(&Value, &Value), Box<dyn Error>> {
    let facts = row["facts"].as_array().ok_or("TARDIS_SETTLEMENT_FACTS")?;
    let [mark, rate] = facts.as_slice() else {
        return Err("TARDIS_SETTLEMENT_FACTS".into());
    };
    require(
        mark["kind"] == "MARK" && rate.get("funding_time").is_some(),
        "TARDIS_SETTLEMENT_SHAPE",
    )?;
    Ok((mark, rate))
}

fn validate_cut(
    fixture: &Fixture,
    candidate: &Prepared,
    claimed: &str,
) -> Result<(), Box<dyn Error>> {
    let expected = fixture.prepare(VISIBLE_AT)?;
    let actual = onlyalpha_broker::digest(&json!(candidate.rows));
    require(
        actual == claimed
            && candidate.dataset_binding == expected.dataset_binding
            && candidate.data_version == expected.data_version
            && candidate.rows == expected.rows
            && candidate.primary_line == expected.primary_line
            && candidate.observations == expected.observations,
        "FUNDING_ORIGINAL_CUT_MISMATCH",
    )
}

fn verify_input_rejections(
    fixture: &Fixture,
    prepared: &Prepared,
) -> Result<(Vec<&'static str>, Value), Box<dyn Error>> {
    let primary = prepared
        .observations
        .get(prepared.primary_line)
        .ok_or("TARDIS_PRIMARY")?;
    require(
        primary.captured_at == "2026-12-01T08:05:00.0209327Z" && primary.sha256 == RAW_LINE_SHA256,
        "TARDIS_PRIMARY",
    )?;
    let first = primary.raw.as_str();
    let repeated = first.replacen("08:05:00.0209327Z", "08:05:00.0209328Z", 1);
    let repeated_ndjson = format!("{repeated}\n{first}\n");
    let duplicate = fixture.prepare_observations(&repeated_ndjson, VISIBLE_AT)?;
    let [later, earlier] = duplicate.observations.as_slice() else {
        return Err("expected both raw Tardis observations".into());
    };
    let duplicate_cut = json!(duplicate.rows);
    let market_source = OnlyMarketSourceCut::read_record(
        &duplicate_cut,
        &onlyalpha_broker::digest(&duplicate_cut),
    )?;
    let selected = duplicate.rows.last().ok_or("TARDIS_SETTLEMENT_MISSING")?;
    let (exact, funding) = pair(selected)?;
    require(
        duplicate.primary_line == 1
            && later.line == 0
            && earlier.line == 1
            && later.captured_at == "2026-12-01T08:05:00.0209328Z"
            && later.raw == repeated
            && later.sha256 == sha256_hex(repeated.as_bytes())
            && earlier.captured_at == primary.captured_at
            && earlier.raw == first
            && earlier.sha256 == RAW_LINE_SHA256
            && duplicate.dataset_binding != prepared.dataset_binding
            && duplicate.rows.len() == prepared.rows.len()
            && duplicate
                .rows
                .iter()
                .filter(|row| {
                    row["facts"]
                        .as_array()
                        .is_some_and(|facts| facts.len() == 2)
                })
                .count()
                == 1
            && selected["raw"] == earlier.raw
            && selected["raw_sha256"] == earlier.sha256
            && market_source.contains(exact)
            && market_source.contains(funding),
        "TARDIS_DUPLICATE_PROVENANCE",
    )?;

    for (name, ndjson) in [
        ("missing", String::new()),
        (
            "wrong_symbol",
            first
                .replace("BTCUSDT", "ETHUSDT")
                .replace("btcusdt@", "ethusdt@"),
        ),
        (
            "offset_millisecond",
            first.replace("1796112000000", "1796112000001"),
        ),
        (
            "missing_mark",
            first.replace("\"markPrice\":", "\"discardedPrice\":"),
        ),
        (
            "conflicting_rates",
            format!("{first}\n{}", repeated.replace(RATE, "0.00010000")),
        ),
    ] {
        require(
            select_target(&ndjson).is_err(),
            &format!("Tardis preflight accepted {name}"),
        )?;
    }

    let candidate = |row: Value| {
        let mut candidate = prepared.clone();
        candidate.rows.pop();
        candidate.rows.push(row);
        candidate
    };
    let original = prepared.rows.last().ok_or("TARDIS_SETTLEMENT_MISSING")?;
    let mut no_mark = original.clone();
    no_mark["facts"]
        .as_array_mut()
        .ok_or("TARDIS_SETTLEMENT_SHAPE")?
        .remove(0);
    let mut wrong_source = original.clone();
    wrong_source["facts"][0]["source"] = json!("BINANCE_USDM");
    let original_cut = json!(prepared.rows);
    let original_digest = onlyalpha_broker::digest(&original_cut);
    validate_cut(fixture, prepared, &original_digest)?;
    let mut audited = vec![
        "tardis_missing",
        "tardis_wrong_symbol",
        "tardis_offset_millisecond",
        "tardis_missing_mark",
        "tardis_conflict",
    ];

    // The candidate's genuine raw line and raw digest remain untouched. A valid
    // canonical cut can still carry facts derived from different bytes.
    for (name, substituted) in [
        ("funding_rate_rehashed", first.replace(RATE, "0.00010000")),
        (
            "mark_price_rehashed",
            first.replace(MARK_PRICE, "60669.80000000"),
        ),
    ] {
        let invented = fixture.settlement_row(&substituted, &prepared.data_version, VISIBLE_AT)?;
        let mut claimed_row = original.clone();
        claimed_row["facts"] = invented["facts"].clone();
        let (mark, funding) = pair(&claimed_row)?;
        let wrong = candidate(claimed_row.clone());
        let wrong_cut = json!(wrong.rows);
        let rehashed = onlyalpha_broker::digest(&wrong_cut);
        let canonical = OnlyMarketSourceCut::read_record(&wrong_cut, &rehashed)?;
        require(
            rehashed != original_digest
                && claimed_row["raw"] == original["raw"]
                && claimed_row["raw_sha256"] == original["raw_sha256"]
                && mark["provider_evidence_id"] == funding["provider_evidence_id"]
                && claimed_row["facts"] != original["facts"]
                && canonical.contains(mark)
                && canonical.contains(funding),
            &format!("tamper probe {name} did not preserve raw evidence in a canonical cut"),
        )?;
        require(
            validate_cut(fixture, &wrong, &rehashed)
                .is_err_and(|e| e.to_string() == "FUNDING_ORIGINAL_CUT_MISMATCH"),
            &format!("funding preflight accepted derived tamper {name}"),
        )?;
        audited.push(name);
    }

    let mutations = [
        (
            "visible_early",
            fixture.settlement_row(first, &prepared.data_version, VISIBLE_AT - 1_000)?,
        ),
        (
            "visible_after_terminal",
            fixture.settlement_row(first, &prepared.data_version, TERMINAL + SECOND)?,
        ),
        ("missing_exact_mark", no_mark),
        ("wrong_simulation_source", wrong_source),
    ];
    for (name, row) in mutations {
        let wrong = candidate(row);
        let rehashed = onlyalpha_broker::digest(&json!(wrong.rows));
        require(
            rehashed != original_digest && validate_cut(fixture, &wrong, &rehashed).is_err(),
            &format!("funding cut accepted {name}"),
        )?;
        audited.push(name);
    }
    // Supplying a numerically identical ordinary MARK must still fail the source-pair gate.
    let mut substitution = original.clone();
    substitution["facts"][0] = prepared.rows[5]["facts"][0].clone();
    let wrong = candidate(substitution);
    require(
        validate_cut(
            fixture,
            &wrong,
            &onlyalpha_broker::digest(&json!(wrong.rows)),
        )
        .is_err(),
        "ordinary MARK replaced the exact settlement MARK",
    )?;
    audited.push("ordinary_mark_substitution");
    let mut substitution = original.clone();
    substitution["facts"][0] = prepared.rows[11]["facts"][0].clone();
    let wrong = candidate(substitution);
    require(
        validate_cut(
            fixture,
            &wrong,
            &onlyalpha_broker::digest(&json!(wrong.rows)),
        )
        .is_err(),
        "INDEX replaced the exact settlement MARK",
    )?;
    audited.push("index_substitution");

    let frozen = std::str::from_utf8(CONFIGURATION)?;
    for (name, bytes) in [
        ("legacy_configuration", PREVIOUS_CONFIGURATION.to_vec()),
        (
            "wrong_schedule",
            frozen.replace("28800", "14400").into_bytes(),
        ),
        (
            "wrong_phase",
            frozen
                .replacen(
                    "boundary_offset_seconds\": 0",
                    "boundary_offset_seconds\": 1",
                    1,
                )
                .into_bytes(),
        ),
        (
            "insufficient_policy_coverage",
            frozen.replace("08:01:00Z", "08:00:20Z").into_bytes(),
        ),
        (
            "wrong_policy_digest",
            frozen
                .replace("d4d0dab5d4b772771", "a4d0dab5d4b772771")
                .into_bytes(),
        ),
    ] {
        require(
            bytes != CONFIGURATION && verify_configuration(&bytes).is_err(),
            &format!("scenario rules accepted {name}"),
        )?;
        audited.push(name);
    }
    Ok((audited, duplicate.capture_evidence()))
}

fn checked_result(
    session: &CompletedSession,
    actions: &[Value],
    settlement: &Value,
    clocks: &[u64],
) -> Result<Value, Box<dyn Error>> {
    let all_facts = session.facts();
    let events = |kind: &str| {
        all_facts
            .iter()
            .map(|entry| entry.input())
            .filter(|input| input["op"] == kind)
            .collect::<Vec<_>>()
    };
    let admissions = events("ADMIT");
    let fills = events("FILL");
    let funding = events("FUNDING");
    let ([admit], [fill], [funding]) =
        (admissions.as_slice(), fills.as_slice(), funding.as_slice())
    else {
        return Err("expected exactly one admission, one fill and one funding fact".into());
    };
    let request = &admit["payload"]["request"];
    let fill_payload = &fill["payload"]["broker"]["record"]["payload"]["fill"];
    let filled_at = fill_payload["ts_event"]["unix_nanos"]
        .as_u64()
        .ok_or("missing fill time")?;
    require(
        admit["time"] == OPEN_AT
            && request["side"] == "BUY"
            && request["time_in_force"] == "GTC"
            && request["execution_intent"]["position_side"] == "LONG"
            && request["execution_intent"]["position_mode"] == "NETTING"
            && request["execution_intent"]["position_effect"] == "OPEN"
            && request["price"]["precision"] == 2
            && request["price"]["value"]
                .as_str()
                .ok_or("missing limit price")?
                .parse::<OnlyDecimal>()?
                == "60593.30".parse::<OnlyDecimal>()?
            && request["quantity"]["value"] == QUANTITY
            && admit["payload"]["order"] == fill_payload["order_id"]["value"]
            && fill_payload["price"]["value"] == "60593.30"
            && fill_payload["quantity"]["value"] == QUANTITY
            && fill_payload["liquidity_side"] == "TAKER"
            && filled_at == FILL_AT
            && !(BOUNDARY - 15 * SECOND..=BOUNDARY + 15 * SECOND).contains(&filled_at),
        &format!("incorrect settlement position: {request}, {fill_payload}"),
    )?;
    let (exact, rate) = pair(settlement)?;
    let fact_id = rate["fact_id"]
        .as_str()
        .ok_or("missing funding fact identity")?;
    let marks = events("MARK");
    require(
        marks
            .iter()
            .any(|mark| mark["time"] == VISIBLE_AT && mark["payload"]["fact"] == *exact)
            && marks.iter().any(|mark| {
                mark["time"] == BOUNDARY + MARK_DELAY
                    && mark["payload"]["fact"]["ts_event"] == exact["ts_event"]
                    && mark["payload"]["fact"]["fact_id"] != exact["fact_id"]
            })
            && funding["payload"]["fact"] == *rate
            && funding["payload"]["mark_fact_id"] == exact["fact_id"]
            && funding["time"] == ECONOMIC_CLOCK,
        "funding provenance, exact MARK or processing time differs",
    )?;
    let expected_clocks = clocks
        .iter()
        .copied()
        .chain([TERMINAL])
        .map(|at| json!(at))
        .collect::<Vec<_>>();
    let after_boundary = actions
        .iter()
        .filter(|action| {
            action["kind"] == "CLOCK" && action["at"].as_u64().is_some_and(|at| at > BOUNDARY)
        })
        .map(|action| action["at"].clone())
        .collect::<Vec<_>>();
    require(
        after_boundary == expected_clocks,
        &format!("unexpected post-boundary clocks {after_boundary:?}"),
    )?;

    let result = session.economic_result();
    let final_account = &result["final_account"];
    let positions = result["final_positions"]
        .as_array()
        .ok_or("missing final positions")?;
    let [position] = positions.as_slice() else {
        return Err("expected one continuing position".into());
    };
    let economics = &session.state()["execution"]["perpetual"]["funding"];
    require(
        result["run"]["status"] == "COMPLETED"
            && result["execution"]["trade_count"] == 1
            && position["instrument"] == "BTCUSDT-PERP.BINANCE"
            && position["snapshot"]["quantity"] == QUANTITY
            && final_account["cash"] == CASH_AFTER_FUNDING
            && final_account["fees"] == "0.06059330"
            && final_account["occupied_margin"] == "12.11866000"
            && final_account["maintenance_required"] == "0.48535920"
            && final_account["unrealized_pnl"] == "0.15320000"
            && economics
                .as_object()
                .is_some_and(|postings| postings.len() == 1)
            && economics[fact_id]["mark_fact_id"] == exact["fact_id"]
            && economics[fact_id]["cashflow"]["amount"] == FUNDING_CASH
            && economics[fact_id]["cashflow"]["source_fact"] == rate["fact_id"],
        &format!(
            "single-funding reconciliation differs: account={final_account}, position={position}, funding={economics}"
        ),
    )?;
    let ledger = session.state()["ledger"]["ledgers"]["cluster"]["entries"]
        .as_array()
        .ok_or("missing strategy ledger entries")?;
    let entries = ledger
        .iter()
        .filter(|entry| entry["kind"] == "FUNDING")
        .collect::<Vec<_>>();
    let [posting] = entries.as_slice() else {
        return Err("expected one strategy funding posting".into());
    };
    require(
        posting["amount"] == FUNDING_CASH
            && posting["affects_cash"] == true
            && posting["source"]["cashflow"] == economics[fact_id]["cashflow"]["cashflow"]
            && posting["source"]["source_fact"] == rate["fact_id"],
        &format!("strategy funding ledger does not reconcile: {posting}"),
    )?;
    let equity = result["account_equity_timeline"]
        .as_array()
        .ok_or("missing account timeline")?;
    for (event, expected) in [(fill, CASH_AFTER_FILL), (funding, CASH_AFTER_FUNDING)] {
        let cause = onlyalpha_broker::digest(event);
        require(
            equity
                .iter()
                .rev()
                .find(|point| point["provenance"]["upstream_cause"] == cause)
                .is_some_and(|point| point["snapshot"]["cash"] == expected),
            &format!(
                "account timeline does not reconcile independently at {}: expected {expected}",
                event["op"]
            ),
        )?;
    }
    Ok(json!({
        "run_digest": session.binding().fingerprint(), "funding": economics[fact_id],
        "economic_boundary_ns": BOUNDARY, "visible_ns": VISIBLE_AT, "booked_ns": ECONOMIC_CLOCK,
        "terminal_ns": TERMINAL, "clock_trace_ns": after_boundary, "fill": fill_payload, "final_account": final_account,
    }))
}

fn succeeded(run: &Replay) -> Result<(&CompletedSession, &[Value]), Box<dyn Error>> {
    match &run.result {
        Ok((session, actions)) => Ok((session, actions)),
        Err((error, account)) => {
            Err(format!("unexpected replay rejection {error}: {account}").into())
        }
    }
}

fn blocked(run: &Replay, expected: &str) -> Result<Value, Box<dyn Error>> {
    let Err((error, snapshot)) = &run.result else {
        return Err(format!("expected Runtime rejection {expected}").into());
    };
    require(
        error.contains(expected) && snapshot["cash"] == CASH_AFTER_FILL,
        &format!("expected {expected} and unchanged funded cash, received {error}: {snapshot}"),
    )?;
    Ok(json!({"reason": error, "cash": snapshot["cash"]}))
}

pub(super) fn run(directory: &Path, runner: &ReplayRunner) -> Result<Value, Box<dyn Error>> {
    let config = verify_configuration(CONFIGURATION)?;
    let fixture = Fixture::load(directory)?;
    let prepared = fixture.prepare(VISIBLE_AT)?;
    let (preflight_rejections, duplicate_provenance) =
        verify_input_rejections(&fixture, &prepared)?;
    let settlement = prepared.rows.last().ok_or("TARDIS_SETTLEMENT_MISSING")?;
    let clocks = vec![ECONOMIC_CLOCK];
    let first = fixture.run(&prepared, runner, &config, TERMINAL, clocks.clone())?;
    let (session, actions) = succeeded(&first)?;
    let positive = checked_result(session, actions, settlement, &clocks)?;
    let repeated = fixture.run(&prepared, runner, &config, TERMINAL, clocks.clone())?;
    let (second, repeated_actions) = succeeded(&repeated)?;
    require(
        checked_result(second, repeated_actions, settlement, &clocks)? == positive
            && second.economic_result() == session.economic_result()
            && second.account_checkpoint() == session.account_checkpoint()
            && repeated.observations == first.observations,
        "identical replay changed the settlement result",
    )?;
    let extra_clocks = vec![ECONOMIC_CLOCK, ECONOMIC_CLOCK + SECOND / 2];
    let extra = fixture.run(&prepared, runner, &config, TERMINAL, extra_clocks.clone())?;
    let (extra_session, extra_actions) = succeeded(&extra)?;
    let after_extra_clock =
        checked_result(extra_session, extra_actions, settlement, &extra_clocks)?;
    // The second input has a different Run. Compare the actual settlement and
    // the accounting effect, whose uniqueness was already checked within each Run.
    let posted = &after_extra_clock["funding"];
    let original = &positive["funding"];
    require(
        posted["fact"] == original["fact"]
            && posted["mark_fact_id"] == original["mark_fact_id"]
            && posted["cashflow"]["source_fact"] == original["cashflow"]["source_fact"]
            && posted["cashflow"]["amount"] == original["cashflow"]["amount"],
        "extra clock changed the funding fact or money",
    )?;

    let cut_boundary = fixture.run(&prepared, runner, &config, BOUNDARY, vec![])?;
    let cut_invisible = fixture.run(&prepared, runner, &config, VISIBLE_AT - SECOND, vec![])?;
    let cut_no_economic_clock = fixture.run(&prepared, runner, &config, VISIBLE_AT, vec![])?;
    let hard_cut_rejections = [
        blocked(&cut_boundary, "VENUE_FUNDING_BOUNDARY_MISSING")?,
        blocked(&cut_invisible, "VENUE_FUNDING_BOUNDARY_MISSING")?,
        blocked(&cut_no_economic_clock, "BROKER_ECONOMIC_PREFIX_UNPROVEN")?,
    ];
    let delayed = fixture.prepare(VISIBLE_AT + SECOND / 2)?;
    let altered_future = fixture.run(&delayed, runner, &config, VISIBLE_AT - SECOND, vec![])?;
    require(
        delayed.dataset_binding != prepared.dataset_binding
            && altered_future.observations == cut_invisible.observations
            && altered_future.observations.len() == 6
            && altered_future
                .observations
                .iter()
                .map(|bar| bar.intents.len())
                .sum::<usize>()
                == 1,
        "a later visibility change affected earlier market observations or intents",
    )?;
    blocked(&altered_future, "VENUE_FUNDING_BOUNDARY_MISSING")?;

    let original = fixture
        .tardis_ndjson
        .lines()
        .next()
        .ok_or("TARDIS_SETTLEMENT_MISSING")?;
    let competing = original.replace(RATE, "0.00010000");
    let mut conflict = fixture.settlement_row(&competing, &prepared.data_version, VISIBLE_AT)?;
    // The Runtime counterexample is explicitly synthetic. The external-input gate rejects this
    // competing row, and here we further exercise the Runtime's independent settlement guard.
    for fact in conflict["facts"]
        .as_array_mut()
        .ok_or("TARDIS_SETTLEMENT_SHAPE")?
    {
        let previous_id = fact["fact_id"]
            .as_str()
            .ok_or("TARDIS_SETTLEMENT_FACT_ID")?;
        fact["fact_id"] = json!(format!("SIM-COMPETING-{previous_id}"));
        fact["source_sequence"] = json!(BOUNDARY_MS / 60_000 + 1);
    }
    let mut competing_sample = prepared.clone();
    competing_sample.rows.push(conflict);
    let competing_run = fixture.run(&competing_sample, runner, &config, TERMINAL, clocks)?;
    let competing_rejection = blocked(&competing_run, "EXECUTION_FUNDING_CONFLICT")?;
    Ok(json!({
        "mode": "REAL_DATA_SINGLE_FUNDING_SIMULATION", "dataset": fixture.dataset,
        "dataset_binding": prepared.dataset_binding, "data_version": prepared.data_version,
        "source_cut_sha256": onlyalpha_broker::digest(&json!(prepared.rows)),
        "settlement": positive, "repeat_reconciled": true,
        "tardis_capture": prepared.capture_evidence(), "duplicate_capture_control": duplicate_provenance,
        "after_additional_clock": after_extra_clock["clock_trace_ns"], "preflight_rejections": preflight_rejections,
        "hard_cut_rejections": hard_cut_rejections, "competing_rate_rejection": competing_rejection,
        "prefix_observations_unchanged": true,
    }))
}
