//! Bounded passive storage records. An encoded request cannot act as a trading capability.
use crate::{
    Error, Result,
    io::{
        FrameKind, HttpRequest, Method, Response, Route, RouteUse, Routes, StreamFrame,
        TransportRequest,
    },
    provider::broker::onlyalpha::provider::authority,
    source_plugin::{
        OperationRequest, SourceObservation, SourceRaw, UsdmReferenceHistoryEvidence, types,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Write};

fn corrupt() -> Error {
    Error::InvalidHostInput("WASM_OBSERVATION_RECORD".into())
}

struct LimitedBytes {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("record limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_record(
    magic: &[u8],
    fields: &impl Serialize,
    raw: &[u8],
    limit: usize,
) -> Result<Vec<u8>> {
    let mut out = LimitedBytes {
        bytes: Vec::new(),
        limit: limit.checked_sub(raw.len()).ok_or_else(corrupt)?,
    };
    out.write_all(magic)
        .and_then(|_| out.write_all(&[0; 4]))
        .map_err(|_| corrupt())?;
    serde_json::to_writer(&mut out, fields).map_err(|_| corrupt())?;
    let len = u32::try_from(out.bytes.len() - magic.len() - 4).map_err(|_| corrupt())?;
    out.bytes[magic.len()..magic.len() + 4].copy_from_slice(&len.to_be_bytes());
    out.bytes.extend_from_slice(raw);
    Ok(out.bytes)
}

fn decode_record<'a, T: DeserializeOwned>(
    magic: &[u8],
    bytes: &'a [u8],
    limit: usize,
) -> Result<(T, &'a [u8])> {
    if bytes.len() > limit {
        return Err(corrupt());
    }
    let mut data = bytes.strip_prefix(magic).ok_or_else(corrupt)?;
    let len = u32::from_be_bytes(
        data.split_off(..4)
            .ok_or_else(corrupt)?
            .try_into()
            .map_err(|_| corrupt())?,
    );
    let header = data.split_off(..len as usize).ok_or_else(corrupt)?;
    Ok((serde_json::from_slice(header).map_err(|_| corrupt())?, data))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedHttp {
    route: Route,
    method: Method,
    parameters: Vec<(String, String)>,
    query: String,
    body: Vec<u8>,
}
impl From<&HttpRequest> for SavedHttp {
    fn from(req: &HttpRequest) -> Self {
        Self {
            route: req.route().clone(),
            method: req.method(),
            parameters: req.parameters().to_vec(),
            query: req.query().into(),
            body: req.body().to_vec(),
        }
    }
}
impl SavedHttp {
    fn restore(self, routes: &Routes, purpose: RouteUse, limit: usize) -> Result<HttpRequest> {
        let frozen = routes.route(&self.route.key, purpose)?;
        if frozen != &self.route {
            return Err(corrupt());
        }
        let req = HttpRequest::from_route(
            frozen,
            authority::HttpRequest {
                route: self.route.key,
                method: self.method,
                query: self.parameters,
                body: self.body,
            },
            limit,
        )?;
        if req.query() != self.query {
            return Err(corrupt());
        }
        Ok(req)
    }
}

#[derive(Serialize, Deserialize)]
enum RawMeta {
    Http {
        request: Box<SavedHttp>,
        status: u16,
        at: i64,
        retry: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usdm_reference_history: Option<UsdmReferenceHistoryEvidence>,
    },
    Frame {
        stream: u64,
        kind: FrameKind,
        at: i64,
    },
}

const SOURCE: &[u8] = b"OnlyAlpha.SourceObservation\0\x02";
impl SourceObservation {
    pub fn encode(&self, max_bytes: usize) -> Result<Vec<u8>> {
        let (transport, raw) = match (&self.request, &self.raw) {
            (TransportRequest::Http(req), SourceRaw::Http(r)) => (
                RawMeta::Http {
                    request: Box::new(req.into()),
                    status: r.status,
                    at: r.received_at_ns,
                    retry: r.retry_after_ms,
                    usdm_reference_history: self.usdm_reference_history.clone(),
                },
                &r.bytes,
            ),
            (TransportRequest::Receive { stream }, SourceRaw::Frame(f))
                if self.usdm_reference_history.is_none() =>
            {
                (
                    RawMeta::Frame {
                        stream: *stream,
                        kind: f.kind,
                        at: f.received_at_ns,
                    },
                    &f.bytes,
                )
            }
            _ => return Err(corrupt()),
        };
        encode_record(
            SOURCE,
            &(
                &self.capture,
                &self.artifact,
                &self.routes_sha256,
                &self.installation_sha256,
                &self.identity,
                &self.operation,
                &self.value,
                transport,
            ),
            raw,
            max_bytes,
        )
    }

    pub fn decode(bytes: &[u8], routes: &Routes, max_bytes: usize) -> Result<Self> {
        type Header = (
            String,
            String,
            String,
            Option<String>,
            types::Identity,
            OperationRequest,
            types::Observation,
            RawMeta,
        );
        let (
            (
                capture,
                artifact,
                routes_sha256,
                installation_sha256,
                identity,
                operation,
                value,
                meta,
            ),
            raw,
        ) = decode_record::<Header>(SOURCE, bytes, max_bytes)?;
        if capture.is_empty()
            || !crate::is_valid_sha256_hex(&artifact)
            || routes_sha256 != routes.fingerprint()
            || installation_sha256
                .as_ref()
                .is_some_and(|hash| !crate::is_valid_sha256_hex(hash))
        {
            return Err(corrupt());
        }
        let (request, raw, usdm_reference_history) = match meta {
            RawMeta::Http {
                request,
                status,
                at,
                retry,
                usdm_reference_history,
            } => (
                TransportRequest::Http(request.restore(routes, RouteUse::SourceRead, max_bytes)?),
                SourceRaw::Http(Response {
                    status,
                    received_at_ns: at,
                    retry_after_ms: retry,
                    bytes: raw.to_vec(),
                }),
                usdm_reference_history,
            ),
            RawMeta::Frame { stream, kind, at } => (
                TransportRequest::Receive { stream },
                SourceRaw::Frame(StreamFrame {
                    kind,
                    received_at_ns: at,
                    bytes: raw.to_vec(),
                }),
                None,
            ),
        };
        Ok(Self {
            capture,
            artifact,
            routes_sha256,
            installation_sha256,
            usdm_reference_history,
            identity,
            operation,
            value,
            request,
            raw,
        })
    }
}

use crate::{
    broker_plugin::{ActiveSubscription, BrokerObservation, BrokerObservationBody},
    io::{Receipt, RouteProtocol},
};
use onlyalpha_broker::{Broker, BrokerCommand, ExternalDispatchBinding, Journal};

/// A passive decoder bound to the original installation. Dispatch and journal positions are
/// reconstructed from the journal owner. Decoding never yields a CheckedTrade.
#[derive(Clone)]
pub struct BrokerObservationReader {
    pub(crate) routes: Routes,
    pub(crate) installation: String,
    pub(crate) dispatch: Option<ExternalDispatchBinding>,
}

#[derive(Serialize, Deserialize)]
enum BrokerBody {
    Http(Box<SavedHttp>, u16, i64, Option<u64>),
    Frame(ActiveSubscription, FrameKind, i64),
    Subscribe(String, String, FrameKind, i64),
}

const BROKER: &[u8] = b"OnlyAlpha.BrokerObservation\0\x01";
impl BrokerObservation {
    pub fn encode(&self, max_bytes: usize) -> Result<Vec<u8>> {
        if self.receipt.sha256 != self.hash() {
            return Err(corrupt());
        }
        let (body, raw) = match &self.body {
            BrokerObservationBody::Http { request, response } => (
                BrokerBody::Http(
                    Box::new(request.as_ref().into()),
                    response.status,
                    response.received_at_ns,
                    response.retry_after_ms,
                ),
                &response.bytes,
            ),
            BrokerObservationBody::Frame {
                subscription,
                frame,
            } => (
                BrokerBody::Frame(subscription.clone(), frame.kind, frame.received_at_ns),
                &frame.bytes,
            ),
            BrokerObservationBody::Subscription {
                route,
                request,
                frame,
            } => (
                BrokerBody::Subscribe(
                    route.clone(),
                    request.clone(),
                    frame.kind,
                    frame.received_at_ns,
                ),
                &frame.bytes,
            ),
        };
        let dispatch = self
            .operation
            .as_ref()
            .map(|op| (op.command().record(), op.sequence(), op.fingerprint()));
        encode_record(
            BROKER,
            &(
                &self.binding,
                &self.receipt,
                &self.previous,
                self.journal.sequence(),
                self.journal.fingerprint(),
                dispatch,
                self.id,
                body,
            ),
            raw,
            max_bytes,
        )
    }
}
impl BrokerObservationReader {
    pub fn decode(
        &self,
        bytes: &[u8],
        max_bytes: usize,
        broker: &mut Broker,
        journal: &impl Journal,
    ) -> Result<BrokerObservation> {
        type Header = (
            String,
            Receipt,
            String,
            u64,
            String,
            Option<(serde_json::Value, u64, String)>,
            u32,
            BrokerBody,
        );
        let ((binding, receipt, previous, seq, hash, dispatch, id, body), raw) =
            decode_record::<Header>(BROKER, bytes, max_bytes)?;
        if binding != self.installation
            || receipt.sequence == 0
            || !crate::is_valid_sha256_hex(&previous)
        {
            return Err(corrupt());
        }
        let prefix = broker
            .journal_prefix(journal, Some(seq))
            .map_err(|_| corrupt())?;
        if prefix.fingerprint() != hash {
            return Err(corrupt());
        }
        let operation = dispatch
            .map(|(cmd, position, sha)| {
                let command = BrokerCommand::decode(&cmd).map_err(|_| corrupt())?;
                let (actual, _) = broker
                    .recover_external_dispatch(
                        journal,
                        &command,
                        self.dispatch.as_ref().ok_or_else(corrupt)?,
                    )
                    .map_err(|_| corrupt())?;
                if position > seq || actual.sequence() != position || actual.fingerprint() != sha {
                    return Err(corrupt());
                }
                Ok(actual)
            })
            .transpose()?;
        let body = match body {
            BrokerBody::Http(request, status, at, retry) => {
                let purpose = request.route.purpose;
                if purpose == RouteUse::SourceRead
                    || matches!(purpose, RouteUse::BrokerSubmit | RouteUse::BrokerCancel)
                        && operation.is_none()
                {
                    return Err(corrupt());
                }
                BrokerObservationBody::Http {
                    request: Box::new(request.restore(&self.routes, purpose, max_bytes)?),
                    response: Response {
                        status,
                        received_at_ns: at,
                        retry_after_ms: retry,
                        bytes: raw.to_vec(),
                    },
                }
            }
            BrokerBody::Frame(subscription, kind, at) => {
                if operation.is_some()
                    || subscription.evidence.sequence == 0
                    || subscription.evidence.sequence >= receipt.sequence
                {
                    return Err(corrupt());
                }
                BrokerObservationBody::Frame {
                    subscription,
                    frame: StreamFrame {
                        kind,
                        received_at_ns: at,
                        bytes: raw.to_vec(),
                    },
                }
            }
            BrokerBody::Subscribe(route, request, kind, at) => {
                let frozen = self.routes.route(&route, RouteUse::BrokerRead)?;
                if operation.is_some() || !matches!(frozen.protocol, RouteProtocol::Wss { .. }) {
                    return Err(corrupt());
                }
                BrokerObservationBody::Subscription {
                    route,
                    request,
                    frame: StreamFrame {
                        kind,
                        received_at_ns: at,
                        bytes: raw.to_vec(),
                    },
                }
            }
        };
        let row = BrokerObservation {
            binding,
            receipt,
            previous,
            journal: prefix,
            operation,
            id,
            body,
        };
        if row.hash() != row.receipt.sha256 {
            return Err(corrupt());
        }
        Ok(row)
    }
}
