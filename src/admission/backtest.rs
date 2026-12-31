//! Original Backtest preparation and independent observation.

use onlyalpha_domain::base::OnlyDomainModel;
use onlyalpha_json::{Value, json};

use super::{
    AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId, RunCommandKind,
    operator::exact_fields,
};
use super::{research::semantic_root, strategy};
use crate::{
    market_source::{
        authorize_backtest_source,
        references::check_run_source_access as check_backtest_source_access,
    },
    runtime_generation::{RuntimeGenerations, require_issued},
    storage::{
        AuthoritySession, AuthorityTransaction, backtest_run_id, canonical,
        preparation_identity_taken, prepare_original, read_backtest_preparation_by_id, stamp,
    },
};

mod confirm;
mod manual;
mod preparation;
use crate::research_novelty::NoveltyAuthority;
use crate::storage::{
    OriginalPreparation, admission_receipt, insert_command, insert_receipt, read_preparation_record,
};
use crate::worker::spot;
pub(super) use confirm::report_strategy;
pub(crate) use confirm::{backtest_receipt, verify_backtest_candidate};
pub(crate) use manual::verify_manual_decision;
pub(super) use preparation::Supervisors;
pub(crate) use preparation::check_selection;
use tokio_postgres::Transaction;
const KIND: RunCommandKind = RunCommandKind::Backtest;

fn digest(value: &Value) -> Result<String> {
    Ok(canonical(value)?.1)
}

pub(crate) fn execution_axis_rule() -> Result<String> {
    digest(&json!({
        "contract":"ONLYALPHA_EXECUTION_FACT_AXIS_V1","partition":"SINGLE_INSTRUMENT",
        "order":"CONTIGUOUS_FROM_ONE","identity":["sequence","family","body_sha256"],
    }))
}

/// 当前现货回放区间全部属于样本。因子算子预热期间仍有真实的收盘净值点。
/// 收盘轴与 Runtime 的十进制纳秒字符串逐点对应，成交及拒绝数量必须等执行后核对。
pub(crate) fn result_plan(source: &Value) -> Result<Value> {
    let (start, end) = preparation::sample_window(source)?;
    // 冻结的是有序区间的摘要，逐点填入规范数组，避免把整条轴当成准备报文。
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut pair = String::with_capacity(48);
    let mut axis = Sha256::new();
    axis.update(b"[");
    let mut rows = 0u64;
    let mut open = start;
    while open < end {
        let close = open
            .checked_add(preparation::MINUTE_NS)
            .ok_or(Error::Invalid)?;
        if rows > 0 {
            axis.update(b",");
        }
        // 只包含有符号十进制纳秒的规范字符串，无需逐行构造 JSON 树。
        pair.clear();
        write!(pair, r#"["{open}","{close}"]"#).map_err(|_| Error::Corrupt)?;
        axis.update(pair.as_bytes());
        rows += 1;
        open = close;
    }
    axis.update(b"]");
    let fingerprint: String = axis.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let mut members = Vec::with_capacity(4);
    for role in [
        "CAUSAL_EVIDENCE",
        "CLOSE_CURVE",
        "ECONOMIC_RESULT",
        "EXECUTION_FACTS",
    ] {
        let mut member = json!({
            "key":role.to_ascii_lowercase(),"kind":role,"schema":super::member_schema(role)?,
            "rows":1,"axis":null,
        });
        match role {
            "CLOSE_CURVE" => {
                member["rows"] = rows.into();
                member["axis"] = json!(fingerprint);
            }
            "EXECUTION_FACTS" => {
                member["rows"] = Value::Null;
                member["axis_rule"] = execution_axis_rule()?.into();
            }
            _ => {}
        }
        members.push(member);
    }
    Ok(json!({"kind":"BACKTEST","members":members}))
}

fn command(value: &Value) -> Result<CommandId> {
    CommandId::parse(text(value)?)
}
fn policy(namespace: &str) -> Result<Value> {
    Ok(NoveltyAuthority::manual_policy(
        &semantic_root()?,
        namespace,
    )?)
}
fn db(error: tokio_postgres::Error) -> Error {
    use tokio_postgres::error::SqlState;
    match error.code() {
        Some(&SqlState::UNIQUE_VIOLATION) => Error::Conflict,
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => Error::Denied,
        _ => Error::Unavailable,
    }
}
fn ensure(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Corrupt) }
}

type Result<T> = std::result::Result<T, Error>;

/// Preparation evidence scoped to the authenticated subject and exact input.
#[derive(Debug, Eq, PartialEq)]
pub enum BacktestPreparationObservation {
    Accepted { receipt: Value },
    NoPreparationForSubject { observed_at_unix_ms: i64 },
    Unresolved,
}

impl AdmissionService {
    pub(super) async fn preflight_backtest(
        &self,
        subject: &AuthenticatedSubject,
        body: &Value,
    ) -> Result<Value> {
        exact_fields(body, &["preparation_command_id", "input"])?;
        let input = &body["input"];
        validate_input(input, &command(&body["preparation_command_id"])?)?;
        if input["origin"]["kind"] != "MANUAL_STRATEGY" || input["schema_version"] == 2 {
            return Err(Error::Invalid);
        }
        let source = &input["source"];
        let (start, end) = preparation::sample_window(source)?;
        let bars = ((end - start) / preparation::MINUTE_NS) as u64;
        let discovered =
            crate::runtime_generation::discover(&self.settings, Some(text(&input["profile"])?))
                .await?;
        if discovered["runtime_generation_fingerprint"] != input["expected_active_generation"]
            || discovered["release_manifest_fingerprint"] != input["release_manifest_fingerprint"]
        {
            return Err(Error::Conflict);
        }
        let mut reader = AuthoritySession::connect(&self.settings).await?;
        reader
            .control_snapshot(async |authority| {
                crate::market_source::select_recorded_bars(authority, subject, source).await?;
                if input["market"] == "BINANCE_USDM" {
                    check_backtest_source_access(authority, subject, source).await?;
                }
                let revision =
                    strategy::strategy_revision(authority, subject, &input["origin"]).await?;
                strategy::verify_callback(authority.sql(), subject, &revision["callback"]).await?;
                let view = super::strategy_view::load_record(authority, subject, &revision).await?;
                view.preflight(input, start, end, bars)
            })
            .await
    }

    pub(crate) async fn prepare_backtest(
        &self,
        subject: &AuthenticatedSubject,
        preparation: CommandId,
        input: &Value,
    ) -> Result<Value> {
        let future = validate_input(input, &preparation)?;
        crate::runtime_generation::diagnostic::request(
            self.settings.semantic_store(),
            subject.id(),
            RunCommandKind::Backtest,
            preparation.as_str(),
            &future,
        )?;
        let namespace = self.settings.semantic_store();
        self.with_writer(async |session| {
            session.durable(async |authority| {
                authority.lock_commands([&preparation, &future]).await?;
                if crate::runtime_generation::diagnostic::ENABLED {
                    let generation = input["expected_active_generation"].as_str().ok_or(Error::Conflict)?;
                    crate::storage::attempt::check_scope(authority, generation).await?;
                }
                if !lock_subject_preparation(authority, subject, &preparation, &future, true).await? {
                    return Err(Error::Unavailable);
                }
                match Self::original_backtest_receipt(authority, subject, &preparation, input).await {
                    Ok(receipt) => return Ok((receipt, None)),
                    Err(Error::Denied) => {}
                    Err(error) => return Err(error),
                }
                if input["origin"]["kind"] != "MANUAL_STRATEGY" {
                    return Err(Error::MissingEvidence);
                }
                let callback = strategy::verify_strategy_origin(authority, subject, &input["origin"], true).await?;
                strategy::verify_blend_instrument(authority.sql(),subject,&callback,&input["source"]["instrument_id"]).await?;
                authorize_backtest_source(authority, subject, &input["source"]).await?;
                let version = input["schema_version"].as_u64().ok_or(Error::Invalid)?;
                if version == 4 {
                    check_backtest_source_access(authority, subject, &input["source"]).await?;
                }
                if preparation_identity_taken(authority.sql(), RunCommandKind::Backtest, &preparation, &future).await? {
                    return Err(Error::Denied);
                }
                let runtime = RuntimeGenerations::open(&semantic_root()?, namespace)?;
                let hold = runtime.hold_backtest_release_for_profile(pin(&input["release_manifest_fingerprint"])?,
                    input["expected_active_generation"].as_str().ok_or(Error::Conflict)?, text(&input["profile"])?)?;
                require_issued(authority, hold.manifest()).await?;
                if version == 4 {
                    let release = hold.manifest();
                    if release["market"] != input["market"]
                        || !crate::runtime_generation::permits_minute_callback(release,&callback["entry_point"])
                        || (callback["entry_point"]==strategy::MOVING_AVERAGE_ENTRY &&
                            callback["definition"]["params"].as_object().is_none_or(|p|p.len()!=3))
                        || release["artifact_sha256"] != callback["executable_sha256"]
                    {
                        return Err(Error::Conflict);
                    }
                }
                if version != 4 && (callback["entry_point"] != strategy::MOVING_AVERAGE_ENTRY ||
                    callback["definition"]["params"].as_object().is_none_or(|p|p.len()!=1)) {
                    return Err(Error::Conflict);
                }
                if version == 3 && hold.manifest()["market_rule"]["instrument"] != input["source"]["instrument_id"] {
                    return Err(Error::Conflict);
                }
                let accepted = json!({
                    "schema_version":version,
                    "contract":format!("ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V{version}"),
                    "semantic_store_id":namespace, "command_id":preparation.as_str(),
                    "owner":subject.id(), "input":input, "runtime_work_id":backtest_run_id(&future),
                    "accepted_at":stamp(authority.sql()).await?.0,
                });
                prepare_original(authority.sql(), subject, &preparation, RunCommandKind::Backtest,
                    &accepted).await?;
                let receipt = Self::original_backtest_receipt(authority, subject, &preparation, input).await?;
                hold.verify()?;
                Ok((receipt, Some(hold)))
            }).await.map(|(receipt, _hold)| receipt)
        }).await
    }

    pub(crate) async fn read_accepted_backtest_input(
        authority: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<()> {
        Self::original_backtest_receipt(authority, subject, preparation, input)
            .await
            .map(|_| ())
    }

    async fn original_backtest_receipt(
        authority: &AuthorityTransaction<'_, '_>,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<Value> {
        let row = read_backtest_preparation_by_id(
            authority.sql(),
            subject,
            authority.semantic_store(),
            preparation,
            input,
        )
        .await?;
        if row.accepted["input"] != *input {
            return Err(Error::Conflict);
        }
        preparation_receipt(preparation, &row.accepted)
    }

    /// Observe the original preparation command on an independent connection.
    /// The future command's Run observation cannot establish this receipt.
    pub async fn observe_backtest_preparation(
        &self,
        subject: &AuthenticatedSubject,
        preparation: &CommandId,
        input: &Value,
    ) -> Result<BacktestPreparationObservation> {
        use BacktestPreparationObservation as Observation;

        let future = validate_input(input, preparation)?;
        let mut session = AuthoritySession::connect(&self.settings).await?;
        session
            .observe(async |authority| {
                let locked =
                    lock_subject_preparation(authority, subject, preparation, &future, false)
                        .await?;
                match Self::original_backtest_receipt(authority, subject, preparation, input).await
                {
                    Ok(receipt) if locked => return Ok(Observation::Accepted { receipt }),
                    Ok(_) => return Ok(Observation::Unresolved),
                    Err(Error::Denied) if input["origin"]["kind"] == "MANUAL_STRATEGY" => {}
                    Err(error) => return Err(error),
                }
                // Only an authenticated owner with the exact source grant may use
                // an empty preparation lookup, including observations of a busy ID.
                strategy::verify_strategy_origin(authority, subject, &input["origin"], false)
                    .await?;
                check_backtest_source_access(authority, subject, &input["source"]).await?;
                if !locked {
                    return Ok(Observation::Unresolved);
                }
                require_available_for_subject(authority, subject, preparation, &future).await?;
                Ok(Observation::NoPreparationForSubject {
                    observed_at_unix_ms: stamp(authority.sql()).await?.1,
                })
            })
            .await
    }
}

async fn lock_subject_preparation(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    future: &CommandId,
    wait: bool,
) -> Result<bool> {
    let mut commands = [preparation.as_str(), future.as_str()];
    commands.sort_unstable();
    for command in commands {
        let locked: bool = authority.sql().query_one(
            "SELECT CASE WHEN $4::boolean THEN (SELECT true FROM pg_advisory_xact_lock(lock_key))
                         ELSE pg_try_advisory_xact_lock(lock_key) END
             FROM (SELECT hashtextextended(jsonb_build_array('onlyalpha.backtest-preparation-observation',
                       $1::text, $2::text, $3::text)::text, 0) AS lock_key) key",
            &[&authority.semantic_store(), &subject.id(), &command, &wait],
        ).await.map_err(|_| Error::Unavailable)?.get(0);
        if !locked {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn require_available_for_subject(
    authority: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    preparation: &CommandId,
    future: &CommandId,
) -> Result<()> {
    let reserved: bool = authority
        .sql()
        .query_one(
            "SELECT EXISTS (SELECT FROM public.research_preparation
         WHERE owner=$1 AND (command_id IN ($2::text::uuid, $3::text::uuid)
             OR COALESCE(accepted_payload::jsonb->'input'->>'research_command_id',
                         accepted_payload::jsonb->'input'->>'backtest_command_id') IN ($2, $3)))",
            &[&subject.id(), &preparation.as_str(), &future.as_str()],
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .get(0);
    if reserved {
        return Err(Error::Denied);
    }
    Ok(())
}

fn preparation_receipt(preparation: &CommandId, accepted: &Value) -> Result<Value> {
    let future = validate_input(&accepted["input"], preparation).map_err(|_| Error::Corrupt)?;
    let run = backtest_run_id(&future);
    if accepted["runtime_work_id"] != run {
        return Err(Error::Corrupt);
    }
    let (_, fingerprint) = canonical(accepted)?;
    Ok(json!({
        "command_id": preparation.as_str(),
        "accepted_fingerprint": fingerprint,
        "runtime_work_id": run,
        "accepted_at": accepted["accepted_at"],
    }))
}

pub(crate) fn validate_input(input: &Value, preparation: &CommandId) -> Result<CommandId> {
    let mut fields = vec![
        "schema_version",
        "profile",
        "origin",
        "source",
        "release_manifest_fingerprint",
        "expected_active_generation",
        "initialize_fresh_runtime",
        "backtest_command_id",
    ];
    if input["schema_version"] == 4 {
        fields.push("market");
        if input.get("initial_cash").is_some() {
            fields.push("initial_cash");
        }
    }
    exact_fields(input, &fields)?;
    let command = CommandId::parse(text(&input["backtest_command_id"])?)?;
    let version = input["schema_version"].as_u64().ok_or(Error::Invalid)?;
    if !matches!(version, 2..=4)
        || (version != 4 && input["profile"] != "BTC_SPOT_NEXT_OPEN_BACKTEST_V1")
        || input["initialize_fresh_runtime"] != false
        || &command == preparation
    {
        return Err(Error::Invalid);
    }
    pin(&input["release_manifest_fingerprint"])?;
    if !input["expected_active_generation"].is_null() {
        pin(&input["expected_active_generation"])?;
    }
    let origin = &input["origin"];
    match origin["kind"].as_str() {
        Some("MANUAL_STRATEGY") => {
            exact_fields(
                origin,
                &["kind", "strategy_id", "strategy_revision_fingerprint"],
            )?;
            strategy::strategy_id(&origin["strategy_id"])?;
            pin(&origin["strategy_revision_fingerprint"])?;
        }
        Some("FROZEN_STRATEGY") => {
            let fields = [
                "strategy_fingerprint",
                "freeze_relation_fingerprint",
                "qualification_decision_fingerprint",
                "promotion_fingerprint",
            ];
            exact_fields(
                origin,
                &["kind", fields[0], fields[1], fields[2], fields[3]],
            )?;
            for field in fields {
                pin(&origin[field])?;
            }
            pin(&input["expected_active_generation"])?;
        }
        _ => return Err(Error::Invalid),
    }
    let source = &input["source"];
    if version == 2 {
        exact_fields(
            source,
            &[
                "integration_id",
                "integration_revision_fingerprint",
                "expected_type_id",
                "source_id",
                "environment",
                "instrument_id",
            ],
        )?;
        CommandId::parse(text(&source["integration_id"])?)?;
        pin(&source["integration_revision_fingerprint"])?;
    } else {
        crate::market_source::recorded_parts(source)?;
        let (start, end) = preparation::sample_window(source)?;
        if version == 3
            && (source["kind"] != "RECORDED_REVISION"
                || end - start > 1440 * preparation::MINUTE_NS)
        {
            return Err(Error::Invalid);
        }
    }
    if version == 4 {
        use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
        let (kind, source_id) = match (input["market"].as_str(), input["profile"].as_str()) {
            (Some("BINANCE_SPOT"), Some(MINUTE_SPOT_PROFILE)) => (
                crate::integration::SPOT_TYPE,
                "binance.spot.market_data.live",
            ),
            (Some("BINANCE_USDM"), Some(MINUTE_USDM_PROFILE)) => (
                crate::integration::USDM_CONTRACT_TYPE,
                crate::integration::USDM_CONTRACT_TYPE,
            ),
            _ => return Err(Error::Invalid),
        };
        let (start, end) = preparation::sample_window(source)?;
        let day = 1440 * preparation::MINUTE_NS;
        let spot = input["market"] == "BINANCE_SPOT";
        if let Some(cash) = input.get("initial_cash") {
            crate::worker::minute::calculation::cash_text(cash).map_err(|_| Error::Invalid)?;
        }
        if (spot && !crate::market_source::spot_pair(text(&source["instrument_id"])?))
            || (!spot
                && (source["instrument_id"] != crate::integration::USDM_INSTRUMENT
                    || crate::market_source::recorded_parts(source)?
                        .iter()
                        .any(|p| {
                            let Some(t) = p["start_ns"].as_i64() else {
                                return true;
                            };
                            t % day != 0 || t.checked_add(day) != p["end_ns"].as_i64()
                        })))
            || source["expected_type_id"] != kind
            || source["source_id"] != source_id
            || source["environment"] != "GLOBAL"
            || start < 0
            || end - start < 3 * preparation::MINUTE_NS
            || origin["kind"] != "MANUAL_STRATEGY"
        {
            return Err(Error::Invalid);
        }
        pin(&input["expected_active_generation"])?;
    } else if source["instrument_id"] != "BTCUSDT.BINANCE"
        || crate::integration::is_usdm_archive(text(&source["expected_type_id"])?)
        || crate::integration::is_usdm_archive(text(&source["source_id"])?)
    {
        return Err(Error::Invalid);
    }
    text(&source["environment"])?;
    Ok(command)
}

pub(super) fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 512)
        .ok_or(Error::Invalid)
}

pub(super) fn pin(value: &Value) -> Result<&str> {
    let pin = text(value)?;
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::Invalid);
    }
    Ok(pin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_open_cannot_borrow_a_perpetual_revision() {
        let preparation = CommandId::parse("c14cc270-d1a5-4b87-8c42-3bc0c44437ac").unwrap();
        let mut input = json!({
            "schema_version":2, "profile":"BTC_SPOT_NEXT_OPEN_BACKTEST_V1",
            "backtest_command_id":"36b89a0d-7d17-4255-8b20-a314b41a3db4",
            "origin":{"kind":"MANUAL_STRATEGY","strategy_id":"private.strategy.round_trip",
                "strategy_revision_fingerprint":"a".repeat(64)},
            "initialize_fresh_runtime":false, "expected_active_generation":null,
            "release_manifest_fingerprint":"b".repeat(64),
            "source":{"integration_id":"f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68",
                "integration_revision_fingerprint":"c".repeat(64),
                "expected_type_id":"binance.spot.market_data","source_id":"binance.spot.market_data.live",
                "instrument_id":"BTCUSDT.BINANCE","environment":"GLOBAL"}
        });
        for version in [2, 3] {
            if version == 3 {
                input["schema_version"] = json!(3);
                input["source"]["kind"] = json!("RECORDED_REVISION");
                input["source"]["market_data_revision_fingerprint"] = json!("d".repeat(64));
                input["source"]["start_ns"] = json!(1_796_083_200_000_000_000_i64);
                input["source"]["end_ns"] = json!(1_796_169_600_000_000_000_i64);
                input["source"]["bar_semantic"] =
                    onlyalpha_domain::market::OnlyBarSemantic::fixed_duration(1.into(), None)
                        .unwrap()
                        .to_record();
            }
            validate_input(&input, &preparation).unwrap();
            for (key, value) in [
                ("instrument_id", "ETHUSDT.BINANCE"),
                ("instrument_id", "BTCUSDT-PERP.BINANCE"),
                ("source_id", "binance.usdm.contract.archive"),
                ("expected_type_id", "binance.usdm.contract.archive"),
            ] {
                let mut mixed = input.clone();
                mixed["source"][key] = json!(value);
                assert!(matches!(
                    validate_input(&mixed, &preparation),
                    Err(Error::Invalid)
                ));
            }
        }

        input["schema_version"] = 4.into();
        input["market"] = json!("BINANCE_SPOT");
        input["profile"] = json!("BTC_SPOT_MINUTE_BACKTEST_V1");
        input["expected_active_generation"] = json!("e".repeat(64));
        validate_input(&input, &preparation).unwrap();
        let mut other = input.clone();
        other["source"]["instrument_id"] = json!("ETHUSDT.BINANCE");
        other["source"]["start_ns"] = json!(60_000_000_000_i64);
        other["source"]["end_ns"] = json!(172_800_000_000_000_i64);
        other["initial_cash"] = json!("2500.25");
        validate_input(&other, &preparation).unwrap();
        for v in ["0", "-1", "0.000000001", "1e5"] {
            other["initial_cash"] = json!(v);
            assert!(validate_input(&other, &preparation).is_err());
        }
        let mut mixed = input.clone();
        mixed["market"] = json!("BINANCE_USDM");
        mixed["profile"] = json!("BTC_USDM_MINUTE_BACKTEST_V1");
        assert!(validate_input(&mixed, &preparation).is_err());
        for key in ["source_id", "expected_type_id"] {
            mixed["source"][key] = json!("binance.usdm.contract.archive");
        }
        mixed["source"]["instrument_id"] = json!("BTCUSDT-PERP.BINANCE");
        validate_input(&mixed, &preparation).unwrap();
        for (key, value) in [
            ("market", json!("BINANCE_SPOT")),
            ("profile", input["profile"].clone()),
            ("schema_version", json!(3)),
        ] {
            let mut altered = mixed.clone();
            altered[key] = value;
            assert!(validate_input(&altered, &preparation).is_err());
        }
        mixed["source"]["source_id"] = json!("binance.usdm.mark.archive");
        assert!(validate_input(&mixed, &preparation).is_err());
    }
}
