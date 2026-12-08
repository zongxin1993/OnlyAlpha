//! Evidence for finite, independently verified historical securities and calendar reads.
use super::*;
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTradingDay};

fn invalid() -> Error {
    source_failure("WASM_SOURCE_LOOKUP_EVIDENCE")
}

fn route(routes: &Routes) -> Result<&crate::io::Route> {
    let key = routes
        .unique_http_route(RouteUse::SourceRead, crate::io::Method::Post)
        .ok_or_else(invalid)?;
    routes.route(key, RouteUse::SourceRead)
}

pub(super) fn endpoint(routes: &Routes) -> Result<LookupEndpoint> {
    route(routes).map(LookupEndpoint::from)
}

pub(super) fn binding(definition: &SourceDefinition) -> Result<String> {
    let install = &definition.installation;
    let verifier = definition
        .verifiers
        .get(&SourceVerifierWorld::Lookup)
        .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?;
    let identity = serde_json::to_vec(&(
        "OnlyAlpha.HistoricalLookup.v1",
        crate::HOST_RUNTIME_VERSION,
        &install.artifact_sha256,
        verifier.artifact(),
        &install.declaration,
        &install.configuration,
        &install.profile,
        install.routes.fingerprint(),
        install.io_budget,
        definition.budget,
        install.component_handles,
    ))
    .map_err(|_| invalid())?;
    Ok(sha256_hex(&identity))
}

fn day(value: &str) -> Result<OnlyTradingDay> {
    let parsed =
        OnlyTradingDay::new(value.parse().map_err(|_| invalid())?).map_err(|_| invalid())?;
    if parsed.value().to_string() != value {
        return Err(invalid());
    }
    Ok(parsed)
}

pub(super) fn check_calendar_request(
    config: &wit::TushareDayConfig,
    request: &wit::HistoricalCalendarRequest,
) -> Result<()> {
    if request.template.venue != config.venue
        || request.template.timezone != "Asia/Shanghai"
        || day(&request.start)? > day(&request.end)?
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn check_calendar_result(
    request: &wit::HistoricalCalendarRequest,
    result: &Calendar,
) -> Result<()> {
    let last = day(&request.end)?
        .value()
        .tomorrow()
        .map_err(|_| invalid())?;
    let template = &request.template;
    if result.id != template.id
        || result.venue != template.venue
        || result.timezone != template.timezone
        || result.profile != template.profile
        || result.version != template.version
        || result.sessions != template.sessions
        || result.effective_from.as_ref() != Some(&request.start)
        || result.effective_to.as_deref() != Some(last.to_string().as_str())
        || !result.weekend.is_empty()
        || result
            .special
            .iter()
            .ne(template.special.iter().filter(|schedule| {
                (request.start.as_str()..=request.end.as_str()).contains(&schedule.day.as_str())
            }))
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn check_securities(
    config: &wit::TushareDayConfig,
    rows: &[wit::HistoricalSecurity],
) -> Result<()> {
    let mut previous = None;
    for row in rows {
        let instrument: OnlyInstrumentId = row.instrument.parse().map_err(|_| invalid())?;
        let listed = day(&row.listed_on)?;
        let delisted = row.delisted_on.as_deref().map(day).transpose()?;
        if instrument.venue().value() != config.venue
            || instrument.to_string() != row.instrument
            || previous.is_some_and(|last: &str| last >= row.instrument.as_str())
            || delisted.is_some_and(|end| end < listed)
        {
            return Err(invalid());
        }
        previous = Some(row.instrument.as_str());
    }
    Ok(())
}

impl<D: TransportDriver, C: IoClock> SourceOperation<'_, D, C> {
    pub(super) fn confirm_historical_lookup(&mut self) -> Result<Receipt> {
        let Some((id, request, raw @ SourceRaw::Http(_))) = self.latest.take() else {
            return Err(invalid());
        };
        if self.lookup_reads.len() != 1 {
            return Err(invalid());
        }
        let capture = self.capture.clone().ok_or_else(invalid)?;
        let value = observation_value(&self.input, id, &capture)?;
        let observation = SourceObservation {
            routes_sha256: self.routes_sha256.clone(),
            installation_sha256: self.lookup_binding.clone(),
            usdm_reference_history: None,
            capture,
            artifact: self.artifact.into(),
            identity: self.profile.identity.clone(),
            operation: self.input.clone(),
            request,
            raw,
            value,
        };
        let recorder = self.recorder.as_deref_mut().ok_or_else(invalid)?;
        self.io.with_current(|| {
            let receipt = append_confirmed(recorder, &observation, None)?;
            recorder.finish(&self.input, std::slice::from_ref(&receipt))?;
            Ok(receipt)
        })
    }
}

fn observation_value(input: &OperationRequest, id: u32, capture: &str) -> Result<wit::Observation> {
    let event_type = match input {
        OperationRequest::HistoricalSecurities(_) => "historical-securities",
        OperationRequest::HistoricalCalendar(_) => "historical-calendar",
        _ => return Err(invalid()),
    };
    Ok(wit::Observation {
        request_id: id,
        stream_id: capture.into(),
        event_type: event_type.into(),
        provider_event_id: None,
        provider_sequence: None,
        event_ns: None,
        facts: Vec::new(),
    })
}

impl WasmSourceSession {
    /// Re-derive a historical lookup from its original confirmation, without a transport.
    pub fn replay_historical_lookup(
        &mut self,
        input: &OperationRequest,
        receipt: &Receipt,
        recorder: &mut dyn SourceRecorder,
    ) -> Result<OperationResult> {
        let installation = &self.definition.installation;
        if !SourceKind::from(input).historical_lookup()
            || !installation
                .profile
                .capabilities
                .contains(&wit::Capability::HistoricalDay)
            || receipt.sequence == 0
            || !crate::is_valid_sha256_hex(&receipt.sha256)
        {
            return Err(invalid());
        }
        check_lookup_scope(&installation.configuration, input)?;
        self.definition.lease.with_current(|| {
            let capture = recorder.capture_id().to_owned();
            let row = recorder.read_confirmed(receipt)?;
            let (TransportRequest::Http(http), SourceRaw::Http(response)) = (row.request, row.raw)
            else {
                return Err(invalid());
            };
            let installed_route = route(&installation.routes)?;
            let actual_binding = binding(&self.definition)?;
            if row.operation != *input
                || row.artifact != installation.artifact_sha256
                || row.routes_sha256 != installation.routes.fingerprint()
                || row.installation_sha256.as_deref() != Some(actual_binding.as_str())
                || row.identity != installation.profile.identity
                || row.capture != capture
                || row.value.request_id == 0
                || row.value != observation_value(input, row.value.request_id, &capture)?
                || http.route() != installed_route
                || response.status != 200
                || response.bytes.len() > installation.io_budget.response_bytes
                || response.bytes.len() > installation.io_budget.output_bytes
            {
                return Err(invalid());
            }
            let verifier = self
                .verifiers
                .get_mut(&SourceVerifierWorld::Lookup)
                .ok_or_else(|| source_failure("WASM_SOURCE_VERIFIER_REQUIRED"))?;
            let endpoint = LookupEndpoint::from(installed_route);
            let configuration = &installation.configuration;
            let expected = verifier.lookup_next(configuration, Some(&endpoint), input, &[])?;
            if expected.as_ref() != Some(&crate::io::WireRequest::from(&http)) {
                return Err(invalid());
            }
            let observed = [ReadObservation::new(&http, response)];
            if verifier
                .lookup_next(configuration, Some(&endpoint), input, &observed)?
                .is_some()
            {
                return Err(invalid());
            }
            let result =
                verifier.lookup_result(configuration, Some(&endpoint), input, &observed)?;
            check_lookup_output(configuration, input, &result)?;
            Ok(result)
        })
    }
}
