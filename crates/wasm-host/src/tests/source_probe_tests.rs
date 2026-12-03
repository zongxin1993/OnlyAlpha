//! Probe evidence through an actual data-source component and the host's transport boundary.
use super::*;
use crate::io::IoClock;
use std::future::{Future, pending};

#[path = "source_spot_probe_history_tests.rs"]
mod spot_history;

pub(super) fn host_declaration(kind: FixtureKind) -> Option<wit::ProbeDeclaration> {
    use wit::ProbeCheckKind::*;
    let required_checks = match kind {
        FixtureKind::SpotProbe => vec![Connectivity, RealtimeData],
        FixtureKind::SpotHistoryProbe => vec![Connectivity, ReferenceData, HistoricalData],
        FixtureKind::DayProbe => vec![Authentication, Connectivity, HistoricalData],
        _ => return None,
    };
    let defaults = if kind == FixtureKind::DayProbe {
        wit::ProbeDefault::ByVenue(wit::DefaultsByVenue {
            default: "000001.XSHE".into(),
            instruments: vec![
                ("XSHE".into(), "000001.XSHE".into()),
                ("XSHG".into(), "600000.XSHG".into()),
            ],
        })
    } else {
        wit::ProbeDefault::Fixed(wit::ProbeTarget::SpotSymbol("600000".into()))
    };
    Some(wit::ProbeDeclaration {
        version: 1,
        defaults,
        user_selectable: true,
        required_checks,
    })
}

pub(super) fn guest_declaration(kind: FixtureKind) -> Option<Value> {
    let checks = match kind {
        FixtureKind::SpotProbe => &["connectivity", "realtime-data"][..],
        FixtureKind::SpotHistoryProbe => &["connectivity", "reference-data", "historical-data"],
        FixtureKind::DayProbe => &["authentication", "connectivity", "historical-data"],
        _ => return None,
    };
    let defaults = if kind == FixtureKind::DayProbe {
        json!({"by-venue":{"default":"000001.XSHE","instruments":[["XSHE","000001.XSHE"],["XSHG","600000.XSHG"]]}})
    } else {
        json!({"fixed":{"spot-symbol":"600000"}})
    };
    Some(json!({"version":1,"defaults":defaults,"user-selectable":true,"required-checks":checks}))
}

struct ProbeClock(i64);

impl IoClock for ProbeClock {
    fn monotonic_ns(&self) -> u64 {
        1
    }
    fn received_at_ns(&self) -> i64 {
        self.0
    }
    fn until(&self, _: u64) -> impl Future<Output = ()> {
        pending()
    }
}

fn run_probe(
    kind: FixtureKind,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    now: i64,
    expected_driver_calls: usize,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture(kind, steps, None);
    let target = session.probe_target(None)?;
    let expected = if kind == FixtureKind::DayProbe {
        wit::ProbeTarget::Instrument("600000.XSHG".into())
    } else {
        wit::ProbeTarget::SpotSymbol("600000".into())
    };
    assert_eq!(target, expected);
    let requests = replies.len();
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let clock = ProbeClock(now);
    let result = {
        let mut operation = session.start(
            wit::OperationRequest::Probe(target),
            &mut driver,
            &clock,
            None,
        )?;
        super::super::super::immediately(operation.next())
    };
    assert_eq!(driver.calls, expected_driver_calls, "{result:?}");
    assert_eq!(driver.replies.len(), requests - expected_driver_calls);
    result
}

fn ready_report(target: Value, checks: &[&str], now: i64, overall: Option<&str>) -> Value {
    let checks = checks
        .iter()
        .map(|kind| {
            json!({
                "check":kind,"started-ns":now,"completed-ns":now,"status":"ready","code":null
            })
        })
        .collect::<Vec<_>>();
    json!({"done":{"probe":{
        "target":target,"started-ns":now,"completed-ns":now,"status":overall,"checks":checks
    }}})
}

fn http_reply(at: i64, status: u16, body: &Value) -> TransportResponse {
    TransportResponse::Http(Response {
        status,
        received_at_ns: at,
        retry_after_ms: None,
        bytes: serde_json::to_vec(body).unwrap(),
    })
}

#[test]
fn spot_probe_binds_connectivity_and_realtime_to_their_own_transports() {
    let now = 30;
    let ready = ready_report(
        json!({"spot-symbol":"600000"}),
        &["connectivity", "realtime-data"],
        now,
        Some("ready"),
    );
    let depth = json!({"lastUpdateId":12,"bids":[["10.00","2"]],"asks":[["11.00","1"]]});
    for (status, read_depth, claim_failure, expected_driver_calls) in [
        (200, true, false, 4),
        (503, true, false, 3),
        (503, true, true, 3),
        (200, false, false, 1),
    ] {
        let mut steps = vec![rest_read(1, "ping", &[])];
        let mut replies = vec![http_reply(now, status, &json!({}))];
        if read_depth {
            if status == 200 {
                steps.push(rest_read(2, "time", &[]));
                replies.push(http_reply(now, 200, &json!({"serverTime":120000})));
            }
            steps.extend([
                json!({"transport":{"id":3,"effect":{"open-stream":["depth",DEPTH_TOPIC]}}}),
                json!({"transport":{"id":4,"effect":{"receive-stream":0}}}),
            ]);
            replies.extend([
                TransportResponse::Opened(42),
                TransportResponse::Message(crate::io::StreamFrame {
                    kind: crate::io::FrameKind::Text,
                    received_at_ns: now,
                    bytes: serde_json::to_vec(&depth).unwrap(),
                }),
            ]);
        }
        let mut report = ready.clone();
        if claim_failure {
            report["done"]["probe"]["status"] = json!("unavailable");
            report["done"]["probe"]["checks"][0]["status"] = json!("unavailable");
            report["done"]["probe"]["checks"][0]["code"] = json!("MARKET_DATA_SOURCE_UNAVAILABLE");
        }
        steps.push(report);
        let result = run_probe(
            FixtureKind::SpotProbe,
            &steps,
            replies,
            now,
            expected_driver_calls,
        );
        if status == 200 && read_depth || claim_failure {
            let SourceOutput::Finished(wit::OperationResult::Probe(report)) = result.unwrap()
            else {
                panic!("expected Spot probe report")
            };
            let expected = if claim_failure {
                wit::ProbeStatus::Unavailable
            } else {
                wit::ProbeStatus::Ready
            };
            assert_eq!(report.status, Some(expected));
            assert_eq!(report.checks[0].status, expected);
            assert_eq!(report.checks[1].status, wit::ProbeStatus::Ready);
        } else {
            let err = result.unwrap_err();
            assert!(
                err.to_string().contains("WASM_SOURCE_PROBE_RELATION"),
                "{err}"
            );
        }
    }
}

#[test]
fn spot_probe_does_not_send_a_time_query_after_an_unsuccessful_ping() {
    let steps = [rest_read(1, "ping", &[]), rest_read(2, "time", &[])];
    let replies = vec![
        http_reply(30, 503, &json!({})),
        http_reply(30, 200, &json!({"serverTime":120000})),
    ];
    let error = run_probe(FixtureKind::SpotProbe, &steps, replies, 30, 1).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("WASM_SOURCE_PROBE_REQUEST_SCOPE"),
        "{error}"
    );
}

// In Shanghai this is 00:30 on December 3.
const DAY_NOW: i64 = 1_796_229_000_000_000_000;
const DAY_FIELDS: [&str; 8] = [
    "ts_code",
    "trade_date",
    "open",
    "high",
    "low",
    "close",
    "vol",
    "amount",
];

fn day_query(end_date: &str) -> Value {
    json!({"api_name":"daily","fields":DAY_FIELDS.join(","),"params":{"ts_code":"600000.SH","start_date":"20261118","end_date":end_date}})
}

fn daily_post(query: &Value) -> Value {
    json!({"transport":{"id":1,"effect":{"http":{
        "route":"daily","method":"post","query":[],"body":serde_json::to_vec(query).unwrap()
    }}}})
}

fn day_report() -> Value {
    ready_report(
        json!({"instrument":"600000.XSHG"}),
        &["authentication", "connectivity", "historical-data"],
        DAY_NOW,
        None,
    )
}

#[test]
fn day_probe_checks_one_frozen_daily_request_for_three_declared_checks() {
    let now = DAY_NOW;
    for (code, end_date, claim_permission) in [
        (0, "20261202", false),
        (0, "20261201", false),
        (2002, "20261202", false),
        (2002, "20261202", true),
    ] {
        let mut report = day_report();
        if claim_permission {
            for index in [0, 2] {
                report["done"]["probe"]["checks"][index]["status"] = json!("failed");
                report["done"]["probe"]["checks"][index]["code"] =
                    json!("TUSHARE_PERMISSION_DENIED");
            }
        }
        let steps = [daily_post(&day_query(end_date)), report];
        let payload = match code {
            0 => {
                json!({"code":0,"data":{"fields":DAY_FIELDS,"items":[["600000.SH","20261202",10,"12.00","8.50",11,0,null]]}})
            }
            _ => json!({"code":2002}),
        };
        let result = run_probe(
            FixtureKind::DayProbe,
            &steps,
            vec![http_reply(now, 200, &payload)],
            now,
            usize::from(end_date == "20261202"),
        );
        if code == 0 && end_date == "20261202" || claim_permission {
            let SourceOutput::Finished(wit::OperationResult::Probe(report)) = result.unwrap()
            else {
                panic!("expected Tushare probe report")
            };
            assert_eq!(report.status, None);
            assert_eq!(report.checks.len(), 3);
            assert_eq!(report.checks[1].status, wit::ProbeStatus::Ready);
            for index in [0, 2] {
                let expected = if claim_permission {
                    wit::ProbeStatus::Failed
                } else {
                    wit::ProbeStatus::Ready
                };
                assert_eq!(report.checks[index].status, expected);
            }
        } else {
            let err = result.unwrap_err();
            assert!(
                err.to_string().contains(if end_date == "20261202" {
                    "WASM_SOURCE_PROBE_RELATION"
                } else {
                    "WASM_SOURCE_PROBE_REQUEST_SCOPE"
                }),
                "{err}"
            );
        }
    }
}

#[test]
fn day_probe_delivers_only_the_failure_proved_by_its_actual_post() {
    for (response, claim, proven) in [
        (
            TransportResponse::Unavailable,
            Some("TUSHARE_REQUEST_FAILED"),
            true,
        ),
        (
            TransportResponse::TimedOut,
            Some("TUSHARE_DEADLINE_EXCEEDED"),
            true,
        ),
        (
            http_reply(DAY_NOW, 503, &json!({"code":2002})),
            Some("TUSHARE_HTTP_STATUS"),
            true,
        ),
        (
            TransportResponse::Unavailable,
            Some("TUSHARE_RESPONSE_UNAVAILABLE"),
            false,
        ),
        (
            TransportResponse::TimedOut,
            Some("TUSHARE_REQUEST_FAILED"),
            false,
        ),
        (TransportResponse::Unavailable, None, false),
        (
            TransportResponse::OutcomeUnknown,
            Some("TUSHARE_REQUEST_FAILED"),
            false,
        ),
    ] {
        let mut report = day_report();
        if let Some(code) = claim {
            for check in report["done"]["probe"]["checks"].as_array_mut().unwrap() {
                check["status"] = json!("failed");
                check["code"] = json!(code);
            }
        }
        let steps = [daily_post(&day_query("20261202")), report];
        let result = run_probe(FixtureKind::DayProbe, &steps, vec![response], DAY_NOW, 1);
        if proven {
            let SourceOutput::Finished(wit::OperationResult::Probe(report)) = result.unwrap()
            else {
                panic!("expected the proven Tushare failure report")
            };
            assert_eq!(report.status, None);
            assert_eq!(report.checks.len(), 3);
            assert!(
                report
                    .checks
                    .iter()
                    .all(|check| check.status == wit::ProbeStatus::Failed
                        && check.code.as_deref() == claim)
            );
        } else {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains("WASM_SOURCE_PROBE_RELATION"),
                "{error}"
            );
        }
    }
}

#[test]
fn a_daily_probe_cannot_send_another_query_or_use_another_declared_route() {
    let mut foreign = day_query("20261202");
    foreign["params"]["ts_code"] = json!("000001.SZ");
    let mut other_api = day_query("20261202");
    other_api["api_name"] = json!("adj_factor");
    let mut other_fields = day_query("20261202");
    other_fields["fields"] = json!("ts_code,close");
    for request in [
        daily_post(&foreign),
        daily_post(&other_api),
        daily_post(&other_fields),
        rest_read(1, "ping", &[]),
    ] {
        let error = run_probe(
            FixtureKind::DayProbe,
            &[request, day_report()],
            vec![TransportResponse::Unavailable],
            DAY_NOW,
            0,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("WASM_SOURCE_PROBE_REQUEST_SCOPE"),
            "{error}"
        );
    }
}

#[test]
fn an_explicit_probe_target_is_bound_before_the_driver_receives_the_request() {
    let target = wit::ProbeTarget::SpotSymbol("ETHUSDT".into());
    let steps = [rest_read(
        1,
        "exchange-info",
        &[("symbols", "[\"600000\"]"), ("showPermissionSets", "false")],
    )];
    let mut session = load_source_fixture(FixtureKind::SpotHistoryProbe, &steps, None);
    assert_eq!(session.probe_target(Some(&target)).unwrap(), target);
    let mut driver = Driver {
        calls: 0,
        replies: VecDeque::new(),
    };
    let clock = ProbeClock(30);
    let error = {
        let mut operation = session
            .start(
                wit::OperationRequest::Probe(target),
                &mut driver,
                &clock,
                None,
            )
            .unwrap();
        super::super::super::immediately(operation.next()).unwrap_err()
    };
    assert!(
        error
            .to_string()
            .contains("WASM_SOURCE_PROBE_REQUEST_SCOPE")
    );
    assert_eq!(driver.calls, 0);

    let session = load_source_fixture(FixtureKind::DayProbe, &[], None);
    assert!(
        session
            .probe_target(Some(&wit::ProbeTarget::Instrument("000001.XSHE".into())))
            .is_err()
    );
}
