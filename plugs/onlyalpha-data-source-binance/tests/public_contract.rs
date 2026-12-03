//! 手动授权的真实公开行情专项。核对三个正式环境的冻结目的地址和已收盘分钟线。
#[path = "support/installation.rs"]
mod installation;
use onlyalpha_data_source_binance::{
    component_installation::{
        Artifact, FileHistoryRecorder, PublicHttpDriver, TransportClock, install,
    },
    reference_capture::original_sha256,
    spot_rest::PublicRest,
};
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_integration_contract::source::Trust;
use onlyalpha_wasm_host::{
    ResourceBudget, WasmPluginManager,
    io::{AuthenticationFields, Method, Route, RouteProtocol, RouteUse, Routes},
    source_plugin::{SourceOutput, types::*},
};
use serde_json::value::RawValue;
use std::{
    env, fs,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MINUTE_MS: i64 = 60_000;
fn routes(host: &str) -> Routes {
    let route = |key: &str, path: &str, keys: &[&str]| Route {
        key: key.into(),
        host: host.into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: keys.iter().map(|s| s.to_string()).collect(),
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    };
    Routes::new([
        route(
            "exchange-info",
            "/api/v3/exchangeInfo",
            &["symbols", "showPermissionSets"],
        ),
        route(
            "klines",
            "/api/v3/klines",
            &["symbol", "interval", "startTime", "endTime", "limit"],
        ),
    ])
    .unwrap()
}
#[tokio::test]
#[ignore = "真实 Binance 公共行情专项，需显式授权并提供信任根和编译工件"]
async fn authorized_public_spot_reference_and_closed_minutes_on_three_environments() {
    assert_eq!(
        env::var("ONLYALPHA_BINANCE_PUBLIC_TEST_AUTHORIZED").as_deref(),
        Ok("1")
    );
    let path = env::var_os("ONLYALPHA_BINANCE_PUBLIC_TEST_CA_PEM").expect("需要专项信任根路径");
    let trust = Trust::explicit_roots(vec![fs::read(path).unwrap()]).unwrap();
    let dir =
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("需要编译的 Binance Source 及两个核验器");
    let components = ["component", "lookup_verifier", "reference_verifier"]
        .map(|name| installation::bytes(Path::new(&dir), name));
    let hashes = components.each_ref().map(|bytes| original_sha256(bytes));
    let artifact = |i: usize| Artifact {
        bytes: &components[i],
        sha256: &hashes[i],
    };
    let root = env::temp_dir().join(format!(
        "onlyalpha-public-bars-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    for (environment, profile, host, source) in [
        (
            "GLOBAL",
            "PUBLIC_MARKET_DATA",
            "data-api.binance.vision",
            "binance.spot.market_data.live",
        ),
        (
            "US",
            "DEFAULT",
            "api.binance.us",
            "binance.spot.market_data.us",
        ),
        (
            "SPOT_TESTNET",
            "DEFAULT",
            "testnet.binance.vision",
            "binance.spot.market_data.spot_testnet",
        ),
    ] {
        let deadline = Instant::now() + Duration::from_secs(30);
        tokio::time::timeout_at(deadline.into(), async {
            let raw = RawValue::from_string(
                serde_json::json!({"environment":environment,"endpoint_profile":profile})
                    .to_string(),
            )
            .unwrap();
            let rest = PublicRest::from_configuration(&raw, 65536, &trust).unwrap();
            assert_eq!(rest.rest_base(), format!("https://{host}"));
            rest.ping(deadline).await.unwrap();
            let server = rest.server_time(deadline).await.unwrap();
            let mut spec = installation::spot_installation(&hashes[0]);
            let Configuration::Spot(config) = &mut spec.configuration else {
                unreachable!()
            };
            config.environment = environment.into();
            config.endpoint_profile = profile.into();
            config.timeout_ns = 30_000_000_000;
            let clock = TransportClock::default();
            let mut transport = PublicHttpDriver::spot(config, &trust, clock, None).unwrap();
            spec.profile.identity.environment = environment.into();
            spec.profile.identity.source_id = source.into();
            if environment != "SPOT_TESTNET" {
                spec.profile
                    .capabilities
                    .retain(|c| *c != Capability::ReferenceCapture)
            }
            let identity = spec.profile.identity.clone();
            let routes = routes(host);
            spec.io_budget.timeout_ns = config.timeout_ns;
            spec.routes = routes.clone();
            let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
            let mut session =
                install(&manager, artifact(0), artifact(1), artifact(2), spec, None).unwrap();
            let assets = session
                .start(
                    OperationRequest::Instruments(vec!["BTCUSDT".into()]),
                    &mut transport,
                    &clock,
                    None,
                )
                .unwrap()
                .next()
                .await
                .unwrap();
            let SourceOutput::Finished(OperationResult::Instruments(assets)) = assets else {
                panic!("缺少标的")
            };
            let [asset] = assets.as_slice() else {
                panic!("预期仅返回 BTCUSDT")
            };
            assert_eq!(asset.raw_symbol, "BTCUSDT");
            let end_ms = server.div_euclid(MINUTE_MS) * MINUTE_MS;
            let start_ms = end_ms - 2 * MINUTE_MS;
            let request = OperationRequest::History(MarketHistory {
                instrument: asset.clone(),
                minutes: 1,
                start_ms,
                end_ms,
            });
            let mut recorder = FileHistoryRecorder::open(
                &root,
                environment,
                &hashes[0],
                identity,
                request.clone(),
                routes,
                1_048_576,
                8,
            )
            .unwrap();
            let result = session
                .start(request, &mut transport, &clock, Some(&mut recorder))
                .unwrap()
                .next()
                .await
                .unwrap();
            let SourceOutput::Finished(OperationResult::Bars(bars)) = result else {
                panic!("缺少已确认分钟线")
            };
            assert_eq!(bars.len(), 2, "{environment}");
            for (i, bar) in bars.iter().enumerate() {
                let open = start_ms + i as i64 * MINUTE_MS;
                assert_eq!(
                    bar.start
                        .parse::<OnlyUtcDateTime>()
                        .unwrap()
                        .timestamp()
                        .total_nanoseconds(),
                    i128::from(open) * 1_000_000
                );
                assert_eq!(
                    bar.end
                        .parse::<OnlyUtcDateTime>()
                        .unwrap()
                        .timestamp()
                        .total_nanoseconds(),
                    i128::from(open + MINUTE_MS) * 1_000_000
                );
                assert!(bar.closed);
            }
        })
        .await
        .expect("整次行情查询超时")
    }
    fs::remove_dir_all(root).unwrap();
}
