//! Published GLOBAL public Spot History profile, without credentials or trading capabilities.
use onlyalpha_wasm_host::{
    io::{IoBudget, Method, Route, RouteProtocol, RouteUse},
    source_plugin::{HistoryDeployment, types::*},
};

fn spot_capabilities() -> Vec<Capability> {
    vec![
        Capability::Instruments,
        Capability::Quotes,
        Capability::Probe,
        Capability::Calendars,
        Capability::History,
        Capability::TemporaryHistory,
        Capability::TemporaryStream,
        Capability::StreamBars,
        Capability::LiveReconnect,
        Capability::SpotTrades,
        Capability::SpotReferencePrice,
    ]
}

/// Serialisable protected deployment for GLOBAL public instrument and minute-history reads.
pub fn global_spot_history_deployment(timeout_ns: u64) -> HistoryDeployment {
    let mut capabilities = spot_capabilities();
    capabilities.extend([
        Capability::ReferenceCapture,
        Capability::UsdmReference,
        Capability::UsdmHistory,
    ]);
    let declaration = Declaration {
        plugin_id: "onlyalpha-data-source-binance".into(),
        implementation: "rust-component".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities,
        probe: Some(ProbeDeclaration {
            version: 1,
            defaults: ProbeDefault::Fixed(ProbeTarget::SpotSymbol("BTCUSDT".into())),
            user_selectable: true,
            required_checks: vec![
                ProbeCheckKind::Connectivity,
                ProbeCheckKind::HistoricalData,
                ProbeCheckKind::RealtimeData,
                ProbeCheckKind::ReferenceData,
            ],
        }),
    };
    let config = BinanceSpotConfig {
        environment: "GLOBAL".into(),
        endpoint_profile: "PUBLIC_MARKET_DATA".into(),
        timeout_ns,
        max_response_bytes: 65_536,
        max_message_bytes: 4_096,
        rest_page_size: 20,
        resume_max_bars: 5,
        reconnect_initial_ns: 1_000_000,
        reconnect_max_ns: 10_000_000,
        recovery_buffer_events: 16,
    };
    let profile = SourceProfile {
        identity: Identity {
            provider: "binance".into(),
            venue: "BINANCE".into(),
            market: "SPOT".into(),
            environment: config.environment.clone(),
            source_id: "binance.spot.market_data.live".into(),
        },
        normalizer: "binance.spot.native".into(),
        capabilities: spot_capabilities(),
        resume_max_bars: config.resume_max_bars,
        constructions: crate::wire::NATIVE_MINUTES
            .into_iter()
            .map(|n| Construction {
                semantic: BarSemantic {
                    formation: Formation::Minutes(n),
                    price: PriceKind::Trade,
                    adjustment: Adjustment::Raw,
                },
                historical: true,
                realtime: true,
                calendar_id: "BINANCE-SPOT-24X7".into(),
                origin_ns: Some("0".into()),
            })
            .collect(),
    };
    let read_route = |key: &str, path: &str, keys: &[&str]| Route {
        key: key.into(),
        host: "data-api.binance.vision".into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: keys.iter().copied().map(str::to_owned).collect(),
        },
        credential: None,
        authentication: Default::default(),
    };
    HistoryDeployment {
        declaration,
        profile,
        io_budget: IoBudget {
            timeout_ns,
            requests: 256,
            request_bytes: 4096,
            response_bytes: config.max_response_bytes as usize,
            output_bytes: 1_048_576,
            streams: 0,
        },
        configuration: Configuration::Spot(config),
        routes: vec![
            read_route(
                "exchange-info",
                "/api/v3/exchangeInfo",
                &["showPermissionSets", "symbols", "permissions"],
            ),
            read_route(
                "klines",
                "/api/v3/klines",
                &["symbol", "interval", "startTime", "endTime", "limit"],
            ),
        ],
        component_handles: 16,
        reference_routes: vec![],
    }
}
