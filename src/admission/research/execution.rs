//! 在只读快照内按原 Command 重开，定位信息不能替代受理证据。
use super::{
    AdmissionService, AuthenticatedSubject, AuthoritySession, Error, OnlyDomainModel,
    ResearchRequest, Result, RunCommandKind, Value, admission_receipt, digest, frozen_binding,
    json, read_preparation, semantic_root,
};
use crate::storage::attempt::Candidate;

pub(crate) struct Execution {
    pub(crate) publication: Option<crate::publication::Inputs>,
    pub(crate) input: Value,
    pub(crate) objects: Option<[Vec<u8>; 4]>,
    pub(crate) specification: String,
    pub(crate) admission: String,
    pub(crate) binding: String,
}

pub(super) fn expression_input(
    plan: &super::PreparedBuild,
    published: &super::PublishedFactor,
    parameters: &Value,
) -> Value {
    let expr = plan.expression();
    if !plan.bound_asset {
        return json!(expr.source());
    }
    json!({
        "asset":crate::admission::frozen_asset(published, parameters),
        "source_sha256":published.source_sha256(),
        "parameters_fingerprint":plan.binding().parameters_fingerprint(),
        "canonical":expr.canonical(),
    })
}

#[test]
fn parameterized_sma_keeps_its_certified_graph_in_research() {
    use crate::{
        factor_build::PreparedBuild, factor_confirmation::PublishedFactor, worker::research,
    };
    let source = include_str!("../../../examples/tb-lib/indicator/sma.json");
    let published = PublishedFactor::test_publication("sma", source);
    let parameters = json!({"period":3});
    let plan = PreparedBuild::new(
        &"a".repeat(64),
        &published,
        source,
        &crate::admission::operator::parse_parameters(&parameters).unwrap(),
    )
    .unwrap();
    plan.certify().unwrap();
    let mut input = research::probe_input().unwrap();
    input["revision"] = json!(published.revision_fingerprint());
    input["expression"] = expression_input(&plan, &published, &parameters);
    input["graph"] = json!(plan.expression().fingerprint());
    let result = research::compute(&input).unwrap().into_members();
    assert_eq!(
        result["CAUSAL_EVIDENCE"]["feature_expression"],
        input["graph"]
    );
    assert_eq!(result["CALCULATION_VALUES"][2]["feature"], "8");
    assert_eq!(
        result["CALCULATION_VALUES"][5]["feature"],
        "21.333333333333"
    );
    research::compute(&input)
        .unwrap()
        .verify_members(&result)
        .unwrap();
    let expression = &input["expression"];
    let mut changed = expression.clone();
    changed["asset"]["parameters"]["period"] = json!(4);
    let mut replaced = expression.clone();
    replaced["asset"]["source"] = json!(format!("{source}\n"));
    for invalid in [
        changed,
        replaced,
        json!(plan.expression().source()),
        Value::Null,
    ] {
        let mut other = input.clone();
        other["expression"] = invalid;
        assert!(research::compute(&other).is_err());
    }
    for key in ["canonical", "parameters_fingerprint", "source_sha256"] {
        let mut other = input.clone();
        other["expression"][key] = json!("0".repeat(64));
        assert!(research::compute(&other).is_err());
    }
    input["graph"] = json!("f".repeat(64));
    assert!(research::compute(&input).is_err());
}

#[test]
fn default_and_explicit_sma_periods_share_the_same_effective_research_graph() {
    use crate::{
        factor_build::PreparedBuild, factor_confirmation::PublishedFactor, worker::research,
    };
    let source = include_str!("../../../examples/tb-lib/indicator/sma.json");
    let published = PublishedFactor::test_publication("sma", source);
    // 模拟时钟。在探针的 2 根预热柱前加 27 根，保留相同的十根观察柱。
    let mut defaults = research::probe_input().unwrap();
    defaults["revision"] = json!(published.revision_fingerprint());
    let minute = 60_000_000_000_i64;
    let mut rows = (1..=27)
        .map(|i| json!([i * minute, "8"]))
        .collect::<Vec<_>>();
    for row in defaults["rows"].as_array().unwrap() {
        rows.push(json!([row[0].as_i64().unwrap() + 27 * minute, row[1]]));
    }
    defaults["rows"] = Value::Array(rows);
    defaults["snapshot"] = json!(digest(&defaults["rows"]).unwrap());
    defaults["warmup"] = json!(29);
    defaults["observations_start_ns"] = json!(30 * minute);
    defaults["observations_end_ns"] = json!(40 * minute);
    defaults["study"] = super::study_for(&defaults).unwrap().to_record();
    let mut run = |params: Value| {
        let plan = PreparedBuild::new(
            &"a".repeat(64),
            &published,
            source,
            &crate::admission::operator::parse_parameters(&params).unwrap(),
        )
        .unwrap();
        defaults["expression"] = expression_input(&plan, &published, &params);
        defaults["graph"] = json!(plan.expression().fingerprint());
        let result = research::compute(&defaults).unwrap().into_members();
        assert_eq!(result["CALCULATION_VALUES"][29]["feature"], "8");
        result
    };
    assert_eq!(run(json!({})), run(json!({"period":30})));
}

impl AdmissionService {
    pub(crate) async fn reopen_research(&self, locator: &Candidate) -> Result<Execution> {
        let root = semantic_root()?;
        let owner = AuthenticatedSubject::from_authenticated_identity(&locator.owner)?;
        let namespace = self.settings.semantic_store();
        let command = &locator.command_id;
        let kind = RunCommandKind::Research;
        let mut session = AuthoritySession::connect(&self.settings).await?;
        let (request, frozen, binding, binding_fp, specification, admission) = session.control_snapshot(async |authority| {
            let (id, document, frozen) = read_preparation(
                authority.sql(), &owner, namespace, command, kind,
            ).await?;
            let request = ResearchRequest::from_accepted(&id, &document)?;
            if &request.command != command || request.generation()? != locator.generation
                || frozen["runtime_work_binding"] != locator.original_binding {
                return Err(Error::Conflict);
            }
            request.check_frozen(&owner, &document, &frozen)?;
            let receipt = admission_receipt(authority, &owner, command, kind,
                &document, &frozen, Some(&request.fingerprint(&owner)?))
                .await?.ok_or(Error::MissingEvidence)?;
            let run = locator.run_id.as_str();
            let binding = frozen_binding(&owner, namespace, run, &frozen)?;
            let (_, binding_fp) = super::encode_binding(&binding)?;
            let specification = digest(&frozen["specification"])?;
            if receipt["binding_fingerprint"] != binding_fp
                || receipt["run_id"] != run || receipt["specification_fingerprint"] != specification
                || specification != locator.specification_fingerprint {
                return Err(Error::Corrupt);
            }
            // admission_receipt 已复核同一快照中的完整 Novelty 授权。
            let row = authority.sql().query_one(
                "SELECT admission_resolution_fingerprint FROM public.research_run WHERE run_id=$1::text::uuid",
                &[&run],
            ).await.map_err(|_|Error::Unavailable)?;
            let admission: String = row.try_get(0).map_err(|_|Error::Corrupt)?;
            if admission != locator.admission_fingerprint { return Err(Error::Conflict); }
            Ok((request, frozen, binding, binding_fp, specification, admission))
        }).await?;
        let reopened = self
            .verify_frozen(&mut session, &owner, &request, &root, &frozen, true)
            .await?
            .ok_or(Error::MissingEvidence)?;
        reopened.hold.require_execution()?;
        reopened.hold.verify()?;
        drop(reopened.hold);
        let (instrument, rows) = panel_rows(&reopened.dataset, reopened.ohlc)?;
        let spec = &frozen["specification"];
        let original = &request.input;
        let input = json!({
            "instrument":instrument, "rows":rows, "warmup":frozen["warmup_rows"],
            "snapshot":reopened.dataset.snapshot_fingerprint(),
            "revision":spec["revision"]["revision_fingerprint"],
            "expression":reopened.expression, "graph":spec["candidate"]["graph_fingerprint"],
            "observations_start_ns":original["observations_start_ns"],
            "observations_end_ns":original["observations_end_ns"],
            "forecast_bars":original["forecast_bars"], "sampling":original["sampling"],
            "study":spec["study"],
        });
        let axis = super::market_axis(&reopened.dataset)?;
        if digest(&axis)? != binding["market"]["axis"] {
            return Err(Error::Corrupt);
        }
        Ok(Execution {
            objects: None,
            input,
            specification,
            admission,
            binding: binding_fp,
            publication: Some(crate::publication::Inputs { binding, axis }),
        })
    }
}

pub(super) fn panel_rows(
    dataset: &super::MaterializedDataset,
    ohlc: bool,
) -> Result<(String, Vec<Value>)> {
    let bars = dataset.bars();
    let instrument = bars.first().ok_or(Error::Corrupt)?.instrument_id();
    let rows = bars
        .iter()
        .map(|bar| {
            if bar.instrument_id() != instrument {
                return Err(Error::Corrupt);
            }
            let end = i64::try_from(bar.bar_end().timestamp().total_nanoseconds())
                .map_err(|_| Error::Corrupt)?;
            let prices = bar.to_record();
            if ohlc {
                Ok(json!([
                    end,
                    prices["open"]["value"],
                    prices["high"]["value"],
                    prices["low"]["value"],
                    prices["close"]["value"]
                ]))
            } else {
                Ok(json!([end, prices["close"]["value"]]))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((instrument.to_string(), rows))
}
