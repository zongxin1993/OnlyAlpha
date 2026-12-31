//! 回测客户端。写入只发送一次。得到原 Run 后只读轮询固定身份。
use super::{dto::*, *};
use reqwest::{Client, header::CONTENT_TYPE};
use serde::de::DeserializeOwned;
use std::{env, fs::File, io::Read, path::Path, time::Duration};
use tokio::time::Instant;

pub enum Request<'a> {
    Confirm(&'a Path, &'a str),
    Lookup(&'a str),
    Run(&'a str),
}

pub struct Diagnostic {
    pub status: String,
    pub run_id: Option<String>,
    pub usage: bool,
}
impl Diagnostic {
    fn error(status: &str) -> Self {
        Self {
            status: status.into(),
            run_id: None,
            usage: false,
        }
    }
    fn usage() -> Self {
        Self {
            usage: true,
            ..Self::error("INVALID")
        }
    }
}

struct Session {
    client: Client,
    base: String,
    bearer: String,
}

struct Resolved {
    run_id: String,
    specification: Option<String>,
    // 只有显式确认会等待发布，且必须核对确认时选择的撮合模型。
    confirmed_profile: Option<String>,
}

// 回测每次认领推进一次修订。只核对快照能证明的关系，不由最近尝试推断 Run 终态。
fn valid_backtest_snapshot(run: &Run) -> bool {
    use crate::storage::attempt::MAX_ATTEMPTS;

    let number = match (
        run.attempt_id.as_deref(),
        run.attempt_number.as_deref(),
        run.attempt_state.as_deref(),
    ) {
        (None, None, None) => 0,
        (Some(id), Some(raw), Some(_)) if validate_id(id).is_ok() => {
            let Ok(n) = raw.parse::<i32>() else {
                return false;
            };
            if !(1..=MAX_ATTEMPTS).contains(&n) || n.to_string() != raw {
                return false;
            }
            n
        }
        _ => return false,
    };
    let state = run.state.as_str();
    let revision = match (state, run.attempt_state.as_deref()) {
        ("QUEUED", None) => 0,
        ("CANCELLED", None) => 1,
        // 可重试失败或过期不等于 Run 失败，等待接管期间仍可请求取消。
        ("RUNNING", Some("ACTIVE" | "FAILED" | "EXPIRED")) => number,
        ("CANCEL_REQUESTED", Some("ACTIVE" | "FAILED" | "EXPIRED")) => number + 1,
        ("CANCELLED", Some("CANCELLED" | "FAILED" | "EXPIRED")) => number + 2,
        ("FAILED", Some("EXPIRED")) if number == MAX_ATTEMPTS => number + 1,
        ("FAILED", Some("FAILED")) | ("COMPLETED", Some("SUCCEEDED")) => number + 1,
        _ => return false,
    };
    let cancel_requested = state == "CANCEL_REQUESTED" || (state == "CANCELLED" && number > 0);
    run.kind == "BACKTEST"
        && run.revision == revision.to_string()
        && run.terminal == matches!(state, "COMPLETED" | "FAILED" | "CANCELLED")
        && run.cancel_requested == cancel_requested
        // 成功缺发布仍由查回路径报告 MISSING_EVIDENCE。
        && (state == "COMPLETED" || run.publication_fingerprint.is_none())
}

impl Session {
    fn open() -> Result<Self, Diagnostic> {
        let config = || Diagnostic::error("UNCONFIGURED");
        let base = env::var("ONLYALPHA_API_URL").map_err(|_| config())?;
        let address = base
            .strip_prefix("http://")
            .and_then(local)
            .filter(|v| v.port() != 0)
            .ok_or_else(config)?;
        let bearer = env::var("ONLYALPHA_API_TOKEN")
            .ok()
            .filter(|s| token(s))
            .ok_or_else(config)?;
        let client = Self::transport(Duration::from_secs(120)).map_err(|_| config())?;
        Ok(Self {
            client,
            base: format!("http://{address}/v1/backtests"),
            bearer,
        })
    }

    fn transport(timeout: Duration) -> Result<Client, reqwest::Error> {
        Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(timeout)
            .build()
    }

    async fn exchange<T: DeserializeOwned + serde::Serialize>(
        &self,
        path: &str,
        input: Option<Vec<u8>>,
    ) -> Result<T, Diagnostic> {
        let uncertain = if input.is_some() {
            "OUTCOME_UNKNOWN"
        } else {
            "UNAVAILABLE"
        };
        let failed = || Diagnostic::error(uncertain);
        let url = format!("{}{path}", self.base);
        let req = match input {
            Some(raw) => self
                .client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .body(raw),
            None => self.client.get(url),
        };
        let mut response = req
            .bearer_auth(&self.bearer)
            .send()
            .await
            .map_err(|_| failed())?;
        let status = response.status();
        if response.headers().get_all(CONTENT_TYPE).iter().count() != 1
            || response
                .headers()
                .get(CONTENT_TYPE)
                .is_none_or(|v| v != "application/json")
            || response
                .content_length()
                .is_some_and(|n| n > MAX_INPUT as u64)
        {
            return Err(failed());
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
            if chunk.len() > MAX_INPUT - raw.len() {
                return Err(failed());
            }
            raw.extend_from_slice(&chunk);
        }
        let v = parse_record(&raw, MAX_INPUT).map_err(|_| failed())?;
        if status != StatusCode::OK {
            let e = decode::<Failure>(&v).map_err(|_| failed())?;
            // 不回显服务器的任意文本、URL 或认证信息。
            return Err(match (status.as_u16(), e.code.as_str()) {
                (400, "INVALID")
                | (401, "UNAUTHENTICATED")
                | (403, "DENIED")
                | (408, "REQUEST_TIMEOUT")
                | (409, "CONFLICT" | "MISMATCH" | "INTEGRITY" | "MISSING_EVIDENCE")
                | (413, "INPUT_TOO_LARGE")
                | (415, "UNSUPPORTED_MEDIA_TYPE")
                | (422, "CAPABILITY_NOT_READY")
                | (503, "UNAVAILABLE" | "OUTCOME_UNKNOWN" | "BUDGET_EXCEEDED") => {
                    Diagnostic::error(&e.code)
                }
                _ => failed(),
            });
        }
        decode(&v).map_err(|_| failed())
    }

    async fn resolve(&self, call: Request<'_>) -> Result<Resolved, Diagnostic> {
        let (receipt, id, confirmed_profile) = match call {
            Request::Run(run) => {
                return Ok(Resolved {
                    run_id: run.to_owned(),
                    specification: None,
                    confirmed_profile: None,
                });
            }
            Request::Lookup(id) => {
                let observation: Observation =
                    self.exchange(&format!("/submissions/{id}"), None).await?;
                match observation {
                    Observation::Accepted { receipt } => (receipt, id, None),
                    Observation::NotAccepted {
                        observed_at_unix_ms: at,
                    } => {
                        let ms = at
                            .parse::<u64>()
                            .map_err(|_| Diagnostic::error("UNAVAILABLE"))?;
                        return Err(Diagnostic::error(&format!(
                            "NOT_ACCEPTED observed_at_unix_ms={ms}"
                        )));
                    }
                    Observation::Unresolved => return Err(Diagnostic::error("UNRESOLVED")),
                }
            }
            Request::Confirm(file, id) => {
                let (raw, profile) = confirmation(file, id)?;
                (self.exchange("", Some(raw)).await?, id, Some(profile))
            }
        };
        if receipt.command_id != id
            || CommandId::parse(id)
                .ok()
                .as_ref()
                .map(crate::storage::backtest_run_id)
                .as_deref()
                != Some(&receipt.run_id)
            || validate_pin(&receipt.specification_fingerprint).is_err()
        {
            return Err(Diagnostic::error(if confirmed_profile.is_some() {
                "OUTCOME_UNKNOWN"
            } else {
                "MISMATCH"
            }));
        }
        Ok(Resolved {
            run_id: receipt.run_id,
            specification: Some(receipt.specification_fingerprint),
            confirmed_profile,
        })
    }
    async fn result(&self, target: &Resolved) -> Result<Vec<u8>, Diagnostic> {
        let id = target.run_id.as_str();
        let mismatch = || Diagnostic::error("MISMATCH");
        loop {
            let status: Run = self.exchange(&format!("/{id}"), None).await?;
            if status.run_id != id || !valid_backtest_snapshot(&status) {
                return Err(mismatch());
            }
            match status.state.as_str() {
                "COMPLETED" => {
                    let pin = status
                        .publication_fingerprint
                        .ok_or_else(|| Diagnostic::error("MISSING_EVIDENCE"))?;
                    validate_pin(&pin).map_err(|_| mismatch())?;
                    let result: Statistics = self
                        .exchange(&format!("/{id}/publications/{pin}/statistics"), None)
                        .await?;
                    if result.run_id != id
                        || result.publication_fingerprint != pin
                        || Some(&result.attempt_id) != status.attempt_id.as_ref()
                        || target
                            .specification
                            .as_deref()
                            .is_some_and(|s| s != result.specification_fingerprint)
                        || target.confirmed_profile.as_deref().is_some_and(|profile| {
                            profile
                                != result
                                    .profile
                                    .as_deref()
                                    .unwrap_or("BTC_SPOT_NEXT_OPEN_BACKTEST_V1")
                        })
                        || !valid(&result)
                    {
                        return Err(mismatch());
                    }
                    return encode_record(&json!(result), MAX_INPUT).map_err(|_| mismatch());
                }
                "FAILED" | "CANCELLED" => {
                    return Err(Diagnostic::error(&status.state));
                }
                "QUEUED" | "RUNNING" | "CANCEL_REQUESTED" => {
                    if target.confirmed_profile.is_none() {
                        return Err(Diagnostic::error(&status.state));
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                _ => return Err(mismatch()),
            }
        }
    }
}

fn valid(s: &Statistics) -> bool {
    let fixed = |s: &str| {
        let Some((whole, fraction)) = s.strip_prefix('-').unwrap_or(s).split_once('.') else {
            return false;
        };
        !whole.is_empty()
            && (whole == "0" || !whole.starts_with('0'))
            && fraction.len() == 8
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
    };
    use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
    const MINUTE: i64 = 60_000_000_000;
    const DAY: i64 = 1440 * MINUTE;
    let (Ok(start), Ok(end), Ok(count)) = (
        canonical_i64(&s.start_ns),
        canonical_i64(&s.end_ns),
        canonical_i64(&s.bar_count),
    ) else {
        return false;
    };
    // 两端必须落在分钟边界。按分钟相减，避免极端纳秒差或根数乘法溢出。
    if count <= 0
        || start % MINUTE != 0
        || end % MINUTE != 0
        || end / MINUTE - start / MINUTE != count
    {
        return false;
    }
    s.schema_version == 1
        && s.currency == "USDT"
        && match (&s.market, s.profile.as_deref()) {
            (Market::BinanceSpot, None | Some(MINUTE_SPOT_PROFILE)) => {
                (if s.profile.is_some() {
                    start >= 0 && count >= 3 && crate::market_source::spot_pair(&s.instrument_id)
                } else {
                    count <= 1440 && s.instrument_id == "BTCUSDT.BINANCE"
                }) && s.funding == "NOT_APPLICABLE"
                    && s.margin == "NOT_APPLICABLE"
                    && s.peak_margin.is_none()
                    && s.maintenance_required.is_none()
            }
            (Market::BinanceUsdm, Some(MINUTE_USDM_PROFILE)) => {
                start >= 0
                    && start % DAY == 0
                    && end % DAY == 0
                    && s.instrument_id == "BTCUSDT-PERP.BINANCE"
                    && fixed(&s.funding)
                    && fixed(&s.margin)
                    && s.peak_margin.as_deref().is_some_and(fixed)
                    && s.maintenance_required.as_deref().is_some_and(fixed)
            }
            _ => false,
        }
        && match (&s.profile, &s.benchmark) {
            (None, None) => s.closed_cycles.is_none(),
            (Some(_), Some(v)) => {
                s.closed_cycles
                    .as_deref()
                    .is_some_and(|n| n.parse::<u64>().is_ok())
                    && v.get("kind").is_some_and(|k| k == "ANALYTICAL_ESTIMATE")
                    && ["final_cash", "final_equity", "opening_fee"]
                        .into_iter()
                        .all(|k| v.get(k).is_some_and(|x| fixed(x)))
            }
            _ => false,
        }
        && validate_id(&s.attempt_id).is_ok()
        && s.trade_count.parse::<u64>().is_ok()
        && [
            &s.specification_fingerprint,
            &s.strategy_revision_fingerprint,
            &s.market_data_revision_fingerprint,
            &s.release_manifest_fingerprint,
        ]
        .into_iter()
        .all(|k| validate_pin(k).is_ok())
        && s.fees.len() == 1
        && s.fees.get(&s.currency).is_some_and(|v| fixed(v))
        && [
            &s.initial_cash,
            &s.final_cash,
            &s.initial_equity,
            &s.final_equity,
            &s.net_pnl,
            &s.maximum_drawdown,
        ]
        .into_iter()
        .all(|v| fixed(v))
}

fn confirmation(path: &Path, id: &str) -> Result<(Vec<u8>, String), Diagnostic> {
    let file = File::open(path).map_err(|_| Diagnostic::usage())?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_INPUT as u64)
    {
        return Err(Diagnostic::usage());
    }
    let mut raw = Vec::new();
    file.take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| Diagnostic::usage())?;
    let mut body = parse_record(&raw, MAX_INPUT).map_err(|_| Diagnostic::usage())?;
    if !body.is_object() || body.get("command_id").is_some() {
        return Err(Diagnostic::usage());
    }
    if body
        .get("market")
        .and_then(Value::as_str)
        .is_some_and(|s| !matches!(s, "BINANCE_SPOT" | "BINANCE_USDM"))
    {
        return Err(Diagnostic::error("CAPABILITY_NOT_READY"));
    }
    body["command_id"] = id.into();
    let input = decode::<Confirmation>(&body)
        .map_err(|_| Diagnostic::usage())?
        .record()
        .map_err(|_| Diagnostic::usage())?;
    let profile = input["profile"].as_str().ok_or_else(Diagnostic::usage)?;
    let raw = encode_record(&body, MAX_INPUT).map_err(|_| Diagnostic::usage())?;
    Ok((raw, profile.to_owned()))
}

/// 只返回正式发布。提交超时只能凭原身份重查。
pub async fn backtest(call: Request<'_>) -> Result<Vec<u8>, Diagnostic> {
    let id = match &call {
        Request::Confirm(_, id) | Request::Lookup(id) | Request::Run(id) => id,
    };
    validate_id(id).map_err(|_| Diagnostic::usage())?;
    let session = Session::open()?;
    let target = session.resolve(call).await?;
    let deadline = Instant::now() + Duration::from_secs(300);
    tokio::time::timeout_at(deadline, session.result(&target))
        .await
        .unwrap_or_else(|_| Err(Diagnostic::error("TIMEOUT")))
        .map_err(|e| Diagnostic {
            run_id: Some(target.run_id),
            ..e
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};
    #[tokio::test]
    async fn submission_timeout_keeps_the_original_outcome_unknown() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Session {
            base: format!("http://{}/v1/backtests", socket.local_addr().unwrap()),
            client: Session::transport(Duration::from_secs(1)).unwrap(),
            bearer: "protocol-submission-timeout-credential".into(),
        };
        let body=br#"{"market":"BINANCE_SPOT","preparation_command_id":"ba486383-cf32-4c33-9829-37c78a03317a","command_id":"039535b5-110e-4d23-ad3c-7593c202f21c","preparation_fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        let waiting = async {
            let (mut peer, _) = socket.accept().await.unwrap();
            let mut raw = Vec::new();
            while !raw.ends_with(body) {
                assert!(raw.len() < 8192);
                raw.push(peer.read_u8().await.unwrap());
            }
            assert!(raw.starts_with(b"POST /v1/backtests HTTP/1.1\r\n"));
            // 对端保持首个请求不答复，直到客户端自行超时关闭。
            let mut extra = [0];
            assert_eq!(peer.read(&mut extra).await.unwrap(), 0);
        };
        let (result, ()) = timeout(Duration::from_secs(6), async {
            tokio::join!(client.exchange::<Receipt>("", Some(body.to_vec())), waiting)
        })
        .await
        .unwrap();
        assert!(matches!(result,Err(Diagnostic{status,..}) if status=="OUTCOME_UNKNOWN"));
        assert!(
            timeout(Duration::from_millis(100), socket.accept())
                .await
                .is_err()
        );
    }
}
