//! 在只读快照内按原 Command 重开，定位信息不能替代受理证据。
use super::{
    AdmissionService, AuthenticatedSubject, AuthoritySession, Error, OnlyDomainModel,
    ResearchRequest, Result, RunCommandKind, Value, admission_receipt, canonical, digest,
    frozen_binding, json, read_preparation, request_matches, semantic_root,
};
use crate::storage::attempt::{BINDING_LIMIT, Candidate};

pub(crate) struct Execution {
    pub(crate) publication: Option<crate::publication::Inputs>,
    pub(crate) input: Value,
    pub(crate) objects: Option<[Vec<u8>; 4]>,
    pub(crate) specification: String,
    pub(crate) admission: String,
    pub(crate) binding: String,
}

impl AdmissionService {
    pub(crate) async fn reopen_research(&self, locator: &Candidate) -> Result<Execution> {
        let root = semantic_root()?;
        let owner = AuthenticatedSubject::from_authenticated_identity(&locator.owner)?;
        let namespace = self.settings.semantic_store();
        let command = &locator.command_id;
        let kind = RunCommandKind::Research;
        let mut session = AuthoritySession::connect(&self.settings).await?;
        session.control_snapshot(async |authority| {
            let (id, document, frozen) = read_preparation(
                authority.sql(), &owner, namespace, command, kind,
            ).await?;
            let mut original = document["input"].clone();
            let fields = original.as_object_mut().ok_or(Error::Corrupt)?;
            let key = fields.remove("research_command_id").ok_or(Error::Corrupt)?;
            if fields.insert("command_id".into(), key).is_some() {
                return Err(Error::Corrupt);
            }
            let request = ResearchRequest::from_record(&original)?;
            request_matches(&request, &id, &document)?;
            if &request.command != command || request.generation()? != locator.generation
                || frozen["runtime_work_binding"] != locator.original_binding {
                return Err(Error::Conflict);
            }
            let receipt = admission_receipt(authority, &owner, command, kind,
                &document, &frozen, Some(&request.fingerprint(&owner)?))
                .await?.ok_or(Error::MissingEvidence)?;
            let run = locator.run_id.as_str();
            let binding = frozen_binding(&owner, namespace, run, &frozen)?;
            let (body, binding_fp) = canonical(&binding)?;
            let specification = digest(&frozen["specification"])?;
            if body.len() > BINDING_LIMIT {
                return Err(Error::InputBudgetExceeded);
            }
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
            let reopened = self.verify_frozen(authority, &owner, &request, &root, &frozen, true)
                .await?.ok_or(Error::MissingEvidence)?;
            reopened.hold.require_execution()?;
            reopened.hold.verify()?;
            drop(reopened.hold);
            let bars = reopened.dataset.bars();
            let instrument = bars.first().ok_or(Error::Corrupt)?.instrument_id();
            let rows = bars.iter().map(|bar| {
                if bar.instrument_id() != instrument { return Err(Error::Corrupt); }
                let end = i64::try_from(bar.bar_end().timestamp().total_nanoseconds())
                    .map_err(|_|Error::Corrupt)?;
                Ok(json!([end,bar.to_record()["close"]["value"]]))
            }).collect::<Result<Vec<_>>>()?;
            let spec = &frozen["specification"];
            let input = json!({
                "instrument":instrument.to_string(), "rows":rows, "warmup":frozen["warmup_rows"],
                "snapshot":reopened.dataset.snapshot_fingerprint(),
                "revision":spec["revision"]["revision_fingerprint"],
                "expression":reopened.expression.source(), "graph":reopened.expression.fingerprint(),
                "observations_start_ns":original["observations_start_ns"],
                "observations_end_ns":original["observations_end_ns"],
                "forecast_bars":original["forecast_bars"], "sampling":original["sampling"],
                "study":spec["study"],
            });
            let axis = super::market_axis(&reopened.dataset)?;
            if digest(&axis)? != binding["market"]["axis"] { return Err(Error::Corrupt); }
            Ok(Execution {objects:None,input, specification, admission, binding:binding_fp,
                publication:Some(crate::publication::Inputs { binding, axis })})
        }).await
    }
}
