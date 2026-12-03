use onlyalpha_data_source_binance::reference_capture::original_sha256;
use onlyalpha_wasm_host::{
    io::{IoBudget, Routes, TransportQueue},
    source_plugin::{SourceInstallation, types::*},
};
use std::{fs, path::Path};
use wit_component::ComponentEncoder;
pub(super) fn bytes(dir: &Path, name: &str) -> Vec<u8> {
    let core = fs::read(dir.join(format!("onlyalpha_data_source_binance_{name}.wasm"))).unwrap();
    let bytes = ComponentEncoder::default()
        .module(&core)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    eprintln!("{name} {}", original_sha256(&bytes));
    bytes
}
pub(super) fn declaration() -> Declaration {
    Declaration {
        plugin_id: "onlyalpha-data-source-binance".into(),
        implementation: "rust-component".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: vec![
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
            Capability::ReferenceCapture,
            Capability::UsdmReference,
            Capability::UsdmHistory,
        ],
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
    }
}
pub(super) fn spot_installation(hash: &str) -> SourceInstallation {
    SourceInstallation {
        artifact_sha256: hash.into(),
        declaration: declaration(),
        configuration: Configuration::Spot(BinanceSpotConfig {
            environment: "SPOT_TESTNET".into(),
            endpoint_profile: "DEFAULT".into(),
            timeout_ns: 1_000_000_000,
            max_response_bytes: 65536,
            max_message_bytes: 4096,
            rest_page_size: 20,
            resume_max_bars: 5,
            reconnect_initial_ns: 1_000_000,
            reconnect_max_ns: 10_000_000,
            recovery_buffer_events: 16,
        }),
        profile: SourceProfile {
            identity: Identity {
                provider: "binance".into(),
                venue: "BINANCE".into(),
                market: "SPOT".into(),
                environment: "SPOT_TESTNET".into(),
                source_id: "binance.spot.market_data.spot_testnet".into(),
            },
            normalizer: "binance.spot.native".into(),
            capabilities: vec![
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
                Capability::ReferenceCapture,
            ],
            resume_max_bars: 5,
            constructions: [1, 3, 5, 15, 30, 60, 120, 240]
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
        },
        routes: Routes::new([]).unwrap(),
        queue: TransportQueue::new(1, 1).unwrap(),
        io_budget: IoBudget {
            timeout_ns: 1_000_000_000,
            requests: 4,
            request_bytes: 4096,
            response_bytes: 65536,
            output_bytes: 1_048_576,
            streams: 0,
        },
        component_handles: 16,
        reference_routes: vec![],
    }
}
