//! Operation-local evidence for volatile Spot history and stream output.
use super::{
    Bar, Configuration, OperationRequest, Result, StreamEvent, TransportResult,
    bar::{self, SpotKlines},
    event_nanos, guest_failure, market_facts, source_failure, wit,
};
use crate::io::{FrameKind, Response, StreamFrame, TransportRequest};
use crate::provider::broker::onlyalpha::provider::authority::TransportError;
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
};

const MAX_HISTORY_BARS: usize = 1000;
const MAX_RECOVERY_BARS: u16 = 120;
const MAX_RECOVERY_BYTES: usize = 8 * 1024 * 1024;

type Checked<T> = std::result::Result<T, wit::SourceError>;

fn gap() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::Gap,
        code: "MARKET_DATA_CONTINUITY_UNPROVEN".into(),
    }
}

fn conflict() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::Conflict,
        code: "MARKET_DATA_IDENTITY_CONFLICT".into(),
    }
}

fn refresh_required() -> wit::SourceError {
    wit::SourceError {
        kind: wit::ErrorKind::RefreshRequired,
        code: "HISTORY_REFRESH_REQUIRED".into(),
    }
}

fn request_error() -> crate::Error {
    source_failure("WASM_SOURCE_TEMPORARY_REQUEST")
}

fn evidence_error() -> crate::Error {
    source_failure("WASM_SOURCE_TEMPORARY_EVIDENCE")
}

pub(super) struct TemporaryBars {
    klines: SpotKlines,
    mode: Mode,
}

enum Mode {
    History {
        window: Range<i64>,
        limit: usize,
        observed: Option<Vec<Bar>>,
    },
    Stream(Box<Stream>),
}

struct Stream {
    /// Latest closed slot proved by this operation and admitted to its output queue.
    cursor: i64,
    known: BTreeMap<i64, Bar>,
    pending: VecDeque<wit::DeliveredBar>,
    connection: Option<Connection>,
    recovering_announced: bool,
    retry_at: Option<u64>,
    reconnect_initial_ns: u64,
    reconnect_max_ns: u64,
    reconnect_delay_ns: u64,
    resume_limit: i64,
    buffer_limit: usize,
    message_limit: usize,
}

struct Connection {
    handle: u64,
    ack: Option<u64>,
    recovery: Recovery,
}

struct Recovery {
    /// The last closed slot proved by the first valid K-line of this connection.
    frontier: Option<i64>,
    buffered: Vec<wit::DeliveredBar>,
    observed: usize,
    bytes: usize,
    page_verified: bool,
    draining: bool,
    ready: bool,
}

impl TemporaryBars {
    pub(super) fn open(
        request: &OperationRequest,
        configuration: &Configuration,
        now_ns: i64,
    ) -> Result<Option<Self>> {
        let (input, checkpoint) = match request {
            OperationRequest::TemporaryHistory(input) => (input, None),
            OperationRequest::TemporaryStream((input, checkpoint)) => (input, Some(checkpoint)),
            _ => return Ok(None),
        };
        let Configuration::Spot(config) = configuration else {
            return Err(request_error());
        };
        let klines = SpotKlines::new(input)?;
        let stride = klines.stride();
        let mode = if let Some(checkpoint) = checkpoint {
            if config.reconnect_initial_ns == 0
                || config.reconnect_max_ns < config.reconnect_initial_ns
            {
                return Err(guest_failure(bar::invalid()));
            }
            market_facts::validate_bar(checkpoint)?;
            let start = event_nanos(&checkpoint.start)?;
            let end = event_nanos(&checkpoint.end)?;
            let stride_ns = stride * 1_000_000;
            if !checkpoint.closed
                || checkpoint.instrument != input.instrument.id
                || checkpoint.semantic.formation != wit::Formation::Minutes(input.minutes)
                || checkpoint.semantic.price != wit::PriceKind::Trade
                || checkpoint.semantic.adjustment != wit::Adjustment::Raw
                || checkpoint.adjustment != wit::Adjustment::Raw
                || start < 0
                || start % stride_ns != 0
                || start.checked_add(stride_ns) != Some(end)
            {
                return Err(guest_failure(bar::invalid()));
            }
            let cursor = start / stride_ns;
            let resume_limit = i64::from(config.resume_max_bars.min(MAX_RECOVERY_BARS));
            check_distance(cursor, clock_frontier(now_ns, stride), resume_limit)
                .map_err(guest_failure)?;
            Mode::Stream(Box::new(Stream {
                cursor,
                known: [(cursor, checkpoint.clone())].into(),
                pending: VecDeque::new(),
                connection: None,
                recovering_announced: false,
                retry_at: None,
                reconnect_initial_ns: config.reconnect_initial_ns,
                reconnect_max_ns: config.reconnect_max_ns,
                reconnect_delay_ns: config.reconnect_initial_ns,
                resume_limit,
                buffer_limit: config.recovery_buffer_events as usize,
                message_limit: config.max_message_bytes as usize,
            }))
        } else {
            let count = (input.end_ms - input.start_ms) / stride;
            if input.start_ms % stride != 0
                || input.end_ms % stride != 0
                || !(1..=MAX_HISTORY_BARS as i64).contains(&count)
            {
                return Err(guest_failure(bar::invalid()));
            }
            Mode::History {
                window: input.start_ms..input.end_ms,
                limit: count as usize,
                observed: None,
            }
        };
        Ok(Some(Self { klines, mode }))
    }

    pub(super) fn verify_request(&self, effect: &TransportRequest, now_ns: i64) -> Result<()> {
        match (&self.mode, effect) {
            (
                Mode::History {
                    window,
                    limit,
                    observed: None,
                },
                TransportRequest::Http(request),
            ) => self.klines.verify_http(request, window.clone(), *limit),
            (Mode::Stream(stream), TransportRequest::Open { route, subscribe })
                if stream.connection.is_none()
                    && stream.retry_at.is_none()
                    && stream.recovering_announced =>
            {
                check_distance(
                    stream.cursor,
                    clock_frontier(now_ns, self.klines.stride()),
                    stream.resume_limit,
                )
                .map_err(guest_failure)?;
                self.klines
                    .verify_subscription(route, subscribe)
                    .map(|_| ())
            }
            (Mode::Stream(stream), TransportRequest::Receive { stream: handle })
                if stream.connection.as_ref().is_some_and(|connection| {
                    connection.handle == *handle
                        && if connection.recovery.ready {
                            stream.pending.is_empty()
                        } else {
                            !connection.recovery.draining
                        }
                }) =>
            {
                Ok(())
            }
            (Mode::Stream(stream), TransportRequest::Close { stream: handle })
                if stream
                    .connection
                    .as_ref()
                    .is_some_and(|connection| connection.handle == *handle) =>
            {
                Ok(())
            }
            (Mode::Stream(stream), TransportRequest::Http(request)) => {
                let (window, limit) = stream
                    .history_window(self.klines.stride())
                    .ok_or_else(request_error)?;
                self.klines.verify_http(request, window, limit)
            }
            _ => Err(request_error()),
        }
    }

    pub(super) fn completed(
        &mut self,
        request: &TransportRequest,
        outcome: &TransportResult,
        handle: Option<u64>,
        now_mono: u64,
    ) -> Result<Option<wit::SourceError>> {
        let verified = match &mut self.mode {
            Mode::History {
                window,
                limit,
                observed,
            } => {
                let TransportResult::Http(response) = outcome else {
                    return Err(guest_failure(transport_error(outcome)));
                };
                let bars = self
                    .klines
                    .decode_page_rows(response, MAX_HISTORY_BARS)
                    .and_then(|rows| rows.collect::<Checked<Vec<_>>>())
                    .map_err(guest_failure)?;
                if bars.len() > *limit
                    || bars.iter().any(|(open, _)| !window.contains(open))
                    || bars.windows(2).any(|pair| pair[0].0 >= pair[1].0)
                {
                    return Err(guest_failure(bar::invalid()));
                }
                let stride = self.klines.stride();
                *observed = Some(
                    bars.into_iter()
                        .filter(|(open, _)| closes_by(*open, stride, response.received_at_ns))
                        .map(|(_, bar)| bar)
                        .collect(),
                );
                return Ok(None);
            }
            Mode::Stream(stream) => match (request, outcome) {
                (TransportRequest::Open { route, subscribe }, TransportResult::Opened(_)) => {
                    let handle = handle.ok_or_else(request_error)?;
                    let ack = self.klines.verify_subscription(route, subscribe)?;
                    stream.connection = Some(Connection {
                        handle,
                        ack: Some(ack),
                        recovery: Recovery {
                            frontier: None,
                            buffered: Vec::new(),
                            observed: 0,
                            bytes: 0,
                            page_verified: false,
                            draining: false,
                            ready: false,
                        },
                    });
                    Ok(())
                }
                (TransportRequest::Receive { .. }, TransportResult::StreamMessage(frame)) => {
                    stream.frame(&self.klines, frame)
                }
                (TransportRequest::Http(_), TransportResult::Http(response)) => {
                    stream.history(&self.klines, response)
                }
                (
                    TransportRequest::Receive { .. },
                    TransportResult::StreamEnded | TransportResult::Failed(_),
                )
                | (TransportRequest::Close { .. }, TransportResult::Closed) => {
                    stream.disconnected(now_mono, outcome)
                }
                _ => Err(transport_error(outcome)),
            },
        };
        Ok(verified.err())
    }

    pub(super) fn retry_at(&self) -> Option<u64> {
        match &self.mode {
            Mode::History { .. } => None,
            Mode::Stream(stream) => stream.retry_at,
        }
    }

    pub(super) fn verify_event(&mut self, event: &mut StreamEvent, now_mono: u64) -> Result<()> {
        let Mode::Stream(stream) = &mut self.mode else {
            return Err(evidence_error());
        };
        match event {
            StreamEvent::Recovering
                if stream.connection.is_none()
                    && !stream.recovering_announced
                    && stream.retry_at.is_none_or(|retry_at| now_mono >= retry_at) =>
            {
                stream.retry_at = None;
                stream.recovering_announced = true;
                Ok(())
            }
            StreamEvent::Ready => {
                let connection = stream.connection.as_mut().ok_or_else(evidence_error)?;
                let recovery = &mut connection.recovery;
                if recovery.ready || !recovery.page_verified || !stream.pending.is_empty() {
                    return Err(evidence_error());
                }
                recovery.ready = true;
                stream.reconnect_delay_ns = stream.reconnect_initial_ns;
                Ok(())
            }
            StreamEvent::Closed(delivered) | StreamEvent::Preview(delivered) => {
                let connection = stream.connection.as_mut().ok_or_else(evidence_error)?;
                let expected = stream.pending.front().ok_or_else(evidence_error)?;
                if delivered.bar != expected.bar {
                    return Err(evidence_error());
                }
                connection.recovery.draining = true;
                *delivered = stream.pending.pop_front().expect("verified pending event");
                Ok(())
            }
            _ => Err(evidence_error()),
        }
    }

    pub(super) fn verify_history(&self, bars: &[Bar]) -> Result<()> {
        if matches!(&self.mode, Mode::History { observed: Some(observed), .. } if bars == observed)
        {
            Ok(())
        } else {
            Err(evidence_error())
        }
    }
}

fn clock_frontier(now_ns: i64, stride_ms: i64) -> i64 {
    now_ns.div_euclid(stride_ms * 1_000_000) - 1
}

fn closes_by(open_ms: i64, stride_ms: i64, received_at_ns: i64) -> bool {
    (i128::from(open_ms) + i128::from(stride_ms)) * 1_000_000 <= i128::from(received_at_ns)
}

fn check_distance(cursor: i64, frontier: i64, limit: i64) -> Checked<()> {
    if frontier < cursor {
        return Err(bar::invalid());
    }
    if frontier - cursor > limit {
        return Err(refresh_required());
    }
    Ok(())
}

impl Stream {
    fn history_window(&self, stride: i64) -> Option<(Range<i64>, usize)> {
        let recovery = &self.connection.as_ref()?.recovery;
        if recovery.page_verified {
            return None;
        }
        let frontier = recovery.frontier?;
        let start = self.cursor.checked_mul(stride)?;
        let end = frontier.checked_add(1)?.checked_mul(stride)?;
        Some((start..end, (frontier - self.cursor + 1) as usize))
    }

    fn frame(&mut self, klines: &SpotKlines, frame: &StreamFrame) -> Checked<()> {
        let connection = self.connection.as_mut().ok_or_else(gap)?;
        if frame.kind != FrameKind::Text || frame.bytes.len() > self.message_limit {
            return Err(bar::invalid());
        }
        let raw = bar::decode(&frame.bytes).map_err(|_| bar::unavailable())?;
        if SpotKlines::is_ack(&raw, connection.ack) {
            connection.ack = None;
            return Ok(());
        }
        connection.ack = None;
        let (bar, event_ns) = klines.decode_frame(&raw)?;
        let received = wit::DeliveredBar {
            bar,
            received_ns: frame.received_at_ns,
            timing: Some(wit::Timing {
                event_ns,
                ingest_ns: frame.received_at_ns,
            }),
        };
        let recovery = &mut connection.recovery;
        if !recovery.ready {
            recovery.observed = recovery.observed.checked_add(1).ok_or_else(gap)?;
            recovery.bytes = recovery
                .bytes
                .checked_add(frame.bytes.len())
                .ok_or_else(gap)?;
            if recovery.observed > self.buffer_limit || recovery.bytes > MAX_RECOVERY_BYTES {
                return Err(gap());
            }
            if recovery.frontier.is_none() {
                let slot = bar_slot(&received.bar, klines.stride())?;
                let frontier = if received.bar.closed { slot } else { slot - 1 };
                check_distance(self.cursor, frontier, self.resume_limit)?;
                recovery.frontier = Some(frontier);
            }
            if !recovery.page_verified {
                recovery.buffered.push(received);
                return Ok(());
            }
        }
        self.admit(received, klines.stride())
    }

    fn history(&mut self, klines: &SpotKlines, response: &Response) -> Checked<()> {
        let stride = klines.stride();
        let (window, limit) = self.history_window(stride).ok_or_else(gap)?;
        let start = window.start;
        let bars = klines
            .decode_page_rows(response, MAX_HISTORY_BARS)?
            .collect::<Checked<Vec<_>>>()?;
        if bars.len() != limit
            || bars.iter().enumerate().any(|(index, (open, _))| {
                *open != start + index as i64 * stride
                    || !closes_by(*open, stride, response.received_at_ns)
            })
        {
            return Err(gap());
        }
        for (_, bar) in bars {
            self.admit(
                wit::DeliveredBar {
                    bar,
                    received_ns: response.received_at_ns,
                    timing: None,
                },
                stride,
            )?;
        }
        let recovery = &mut self.connection.as_mut().ok_or_else(gap)?.recovery;
        recovery.page_verified = true;
        let buffered = std::mem::take(&mut recovery.buffered);
        for event in buffered {
            self.admit(event, stride)?;
        }
        Ok(())
    }

    fn admit(&mut self, event: wit::DeliveredBar, stride: i64) -> Checked<()> {
        let slot = bar_slot(&event.bar, stride)?;
        if event.bar.closed {
            if let Some(previous) = self.known.get(&slot) {
                return if previous == &event.bar {
                    Ok(())
                } else {
                    Err(conflict())
                };
            }
            if slot <= self.cursor {
                return Err(refresh_required());
            }
            if self.cursor.checked_add(1) != Some(slot) {
                return Err(gap());
            }
            self.cursor = slot;
            self.known.insert(slot, event.bar.clone());
            while self.known.len() > self.resume_limit as usize + 1 {
                self.known.pop_first();
            }
        } else {
            if slot <= self.cursor {
                return Ok(());
            }
            if self.cursor.checked_add(1) != Some(slot) {
                return Err(gap());
            }
            self.pending.retain(|queued| queued.bar.closed);
        }
        self.pending.push_back(event);
        Ok(())
    }

    fn disconnected(&mut self, now_mono: u64, outcome: &TransportResult) -> Checked<()> {
        let connection = self.connection.take().ok_or_else(gap)?;
        if !connection.recovery.ready || !self.pending.is_empty() {
            return Err(transport_error(outcome));
        }
        self.recovering_announced = false;
        self.retry_at = Some(now_mono.saturating_add(self.reconnect_delay_ns));
        self.reconnect_delay_ns = self
            .reconnect_delay_ns
            .saturating_mul(2)
            .min(self.reconnect_max_ns);
        Ok(())
    }
}

fn bar_slot(bar: &Bar, stride_ms: i64) -> Checked<i64> {
    event_nanos(&bar.start)
        .map(|ns| ns / (stride_ms * 1_000_000))
        .map_err(|_| bar::invalid())
}

fn transport_error(outcome: &TransportResult) -> wit::SourceError {
    match outcome {
        TransportResult::Failed(TransportError::TimedOut) => wit::SourceError {
            kind: wit::ErrorKind::Timeout,
            code: "MARKET_DATA_SOURCE_TIMEOUT".into(),
        },
        _ => bar::unavailable(),
    }
}
