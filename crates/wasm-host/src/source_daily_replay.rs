//! Frozen input ownership and independent verification for historical daily replay.
use super::{
    Configuration, DailyObservation, DailyQuery, DailyResult, DayHistory, Declaration, IoBudget,
    Receipt, Result, SourceInstallation, SourceProfile, WasmSourceSession, guest_failure, instant,
    market_facts, sha256_hex, source_failure, wit,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTradingDay};
use std::{collections::BTreeSet, sync::Arc};

/// Obtained by the caller from the original capture, independently of the replay reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DailyEvidenceBinding {
    pub declaration: Declaration,
    pub configuration: Configuration,
    pub profile: SourceProfile,
    pub artifact_sha256: String,
    pub verifier_sha256: Option<String>,
    /// Fingerprint of the loaded route table, including endpoints and versioned credential slots.
    pub routes_sha256: String,
    pub host_version: String,
    pub io_budget: IoBudget,
    pub resource_budget: crate::ResourceBudget,
    pub component_handles: usize,
    pub request: DayHistory,
    pub data_version: String,
    pub batch_id: String,
    pub confirmation: Receipt,
}

/// The owner obtains each row's binding from its confirmed record in the same snapshot.
pub struct ConfirmedDailyObservation {
    pub binding: Arc<DailyEvidenceBinding>,
    pub observation: DailyObservation,
}

pub struct ConfirmedDailyBatch {
    pub binding: Arc<DailyEvidenceBinding>,
    pub observations: Vec<ConfirmedDailyObservation>,
}

pub trait DailyEvidence {
    /// Read the complete ordered set at the original immutable confirmation in one snapshot.
    /// Verify each receipt and batch membership at the store. Propagate pending, unavailable,
    /// changed or incomplete evidence, and bound the read before allocating its response.
    fn read_confirmed_batch(
        &mut self,
        binding: &DailyEvidenceBinding,
        queries: &[DailyQuery],
        budget: IoBudget,
    ) -> Result<ConfirmedDailyBatch>;
}

fn invalid() -> crate::Error {
    source_failure("WASM_SOURCE_DAY_EVIDENCE")
}

impl ConfirmedDailyBatch {
    fn originals(
        self,
        binding: &DailyEvidenceBinding,
        queries: &[DailyQuery],
        budget: IoBudget,
    ) -> Result<Vec<DailyObservation>> {
        if self.binding.as_ref() != binding || self.observations.len() != queries.len() {
            return Err(invalid());
        }
        let mut total = 0usize;
        self.observations
            .into_iter()
            .zip(queries)
            .map(|(row, query)| {
                let original = row.observation;
                total = total
                    .checked_add(original.bytes.len())
                    .filter(|size| {
                        original.bytes.len() <= budget.response_bytes
                            && *size <= budget.output_bytes
                    })
                    .ok_or_else(|| source_failure("WASM_SOURCE_OUTPUT_LIMIT"))?;
                if row.binding.as_ref() != binding
                    || original.query != *query
                    || instant(&original.producer_started)? > instant(&original.received_at)?
                    || original.original_sha256 != sha256_hex(&original.bytes)
                {
                    return Err(invalid());
                }
                Ok(original)
            })
            .collect()
    }
}

fn check_request(installation: &SourceInstallation, request: &DayHistory) -> Result<()> {
    if !installation
        .profile
        .capabilities
        .contains(&wit::Capability::HistoricalDay)
    {
        return Err(source_failure("WASM_SOURCE_CAPABILITY"));
    }
    let Configuration::HistoricalDay(config) = &installation.configuration else {
        return Err(source_failure("WASM_SOURCE_DAY_CONFIGURATION"));
    };
    let instrument: OnlyInstrumentId = request.instrument.parse().map_err(|_| invalid())?;
    if instrument.venue().value() != config.venue
        || !matches!(&request.semantic.formation, wit::Formation::Day(day) if !day.trim().is_empty())
        || request.semantic.price != wit::PriceKind::Trade
        || request.semantic.adjustment != config.adjustment
        || request.anchor.is_some() != (config.adjustment == wit::Adjustment::Forward)
        || instant(&request.start)? >= instant(&request.end)?
    {
        return Err(invalid());
    }
    if let Some(anchor) = &request.anchor {
        OnlyTradingDay::new(anchor.parse().map_err(|_| invalid())?).map_err(|_| invalid())?;
    }
    Ok(())
}

impl WasmSourceSession {
    /// At capture time, the owner persists this binding with the confirmed batch and each original.
    /// Replay requires the owner's original binding for this request and confirmation.
    pub fn bind_daily_evidence(
        &self,
        request: &DayHistory,
        data_version: &str,
        batch_id: &str,
        confirmation: &Receipt,
    ) -> Result<DailyEvidenceBinding> {
        self.definition.lease.with_current(|| {
            let installation = &self.definition.installation;
            check_request(installation, request)?;
            if data_version.trim().is_empty()
                || batch_id.trim().is_empty()
                || confirmation.sequence == 0
                || !crate::is_valid_sha256_hex(&confirmation.sha256)
            {
                return Err(invalid());
            }
            Ok(DailyEvidenceBinding {
                declaration: installation.declaration.clone(),
                configuration: installation.configuration.clone(),
                profile: installation.profile.clone(),
                artifact_sha256: installation.artifact_sha256.clone(),
                verifier_sha256: installation.verifier_sha256.clone(),
                routes_sha256: installation.routes.fingerprint(),
                host_version: crate::HOST_RUNTIME_VERSION.into(),
                resource_budget: self.definition.budget,
                io_budget: installation.io_budget,
                component_handles: installation.component_handles,
                request: request.clone(),
                data_version: data_version.into(),
                batch_id: batch_id.into(),
                confirmation: confirmation.clone(),
            })
        })
    }

    /// Compare the execution component's proposed read plan with the frozen verifier before
    /// consulting evidence. Callers may also use this exact list when collecting the originals.
    pub fn day_queries(&mut self, request: &DayHistory) -> Result<Vec<DailyQuery>> {
        let installation = &self.definition.installation;
        check_request(installation, request)?;
        self.definition.lease.with_current(|| {
            let verifier = self
                .verifier
                .as_mut()
                .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?;
            let expected = verifier.day_queries(&installation.configuration, request)?;
            let budget = installation.io_budget;
            if expected.is_empty() || expected.len() > budget.requests as usize {
                return Err(invalid());
            }
            let mut distinct = BTreeSet::new();
            for query in &expected {
                let mut keys = BTreeSet::new();
                if !distinct.insert((&query.api, &query.parameters, &query.fields))
                    || query.parameters.iter().any(|(key, _)| !keys.insert(key))
                {
                    return Err(invalid());
                }
                // The same public query goes through FetchDay when the capture is collected.
                let bytes = query.parameters.iter().fold(
                    query.api.len().saturating_add(query.fields.len()),
                    |size, (key, value)| size.saturating_add(key.len()).saturating_add(value.len()),
                );
                if bytes > budget.request_bytes {
                    return Err(source_failure("WASM_SOURCE_OUTPUT_LIMIT"));
                }
            }
            let interface = self.world.onlyalpha_provider_source().source_session();
            let candidate = self
                .instance
                .call(|store| interface.call_day_queries(store, self.resource, request))?
                .map_err(guest_failure)?;
            if candidate != expected {
                return Err(invalid());
            }
            Ok(expected)
        })
    }

    /// Replay a single confirmed capture. The execution component and verifier receive exactly
    /// the same bytes and producer timestamps. The evidence owner is never consulted twice.
    pub fn replay_day(
        &mut self,
        request: &DayHistory,
        at: &str,
        binding: &DailyEvidenceBinding,
        evidence: &mut impl DailyEvidence,
    ) -> Result<DailyResult> {
        instant(at)?;
        let current = self.bind_daily_evidence(
            request,
            &binding.data_version,
            &binding.batch_id,
            &binding.confirmation,
        )?;
        if *binding != current {
            return Err(invalid());
        }
        let queries = self.day_queries(request)?;
        let installation = &self.definition.installation;
        let budget = installation.io_budget;
        let originals = evidence
            .read_confirmed_batch(binding, &queries, budget)?
            .originals(binding, &queries, budget)?;
        let at = at.to_owned();
        self.definition.lease.with_current(|| {
            let verifier = self
                .verifier
                .as_mut()
                .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?;
            let expected =
                verifier.replay_day(&installation.configuration, request, &originals, &at)?;
            let interface = self.world.onlyalpha_provider_source().source_session();
            let candidate = self
                .instance
                .call(|store| {
                    interface.call_replay_day(store, self.resource, request, &originals, &at)
                })?
                .map_err(guest_failure)?;
            if candidate != expected
                || !queries.contains(&expected.bar_query)
                || !crate::is_valid_sha256_hex(&expected.normalized_fingerprint)
                || expected.security.display.instrument != request.instrument
            {
                return Err(invalid());
            }
            let start = instant(&request.start)?;
            let end = instant(&request.end)?;
            let mut previous = None;
            for bar in &expected.bars {
                market_facts::validate_bar(bar)?;
                let position = instant(&bar.start)?;
                if bar.instrument != request.instrument
                    || bar.semantic != request.semantic
                    || !bar.closed
                    || position < start
                    || instant(&bar.end)? > end
                    || previous.is_some_and(|last| last >= position)
                {
                    return Err(invalid());
                }
                previous = Some(position);
            }
            Ok(expected)
        })
    }
}
