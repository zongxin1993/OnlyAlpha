//! Binance Spot 执行组件与核验器的安装配置。调用方拥有凭证的版本、当前权限和持久化端口。
use onlyalpha_wasm_host::{
    ResourceBudget, Result, WasmPluginManager,
    broker_plugin::{
        BrokerAccess, BrokerInstallation, Capability, Configuration, Declaration, Environment,
        WasmBrokerSession,
    },
    io::{
        AuthenticationFields, IoBudget, Method, Route, RouteProtocol, RouteUse, Routes,
        TransportQueue,
    },
};

pub(crate) const SUBSCRIBE: &[u8] =
    br#"{"id":"spot-user-stream","method":"userDataStream.subscribe.signature"}"#;
pub(crate) fn hosts(env: Environment) -> (&'static str, &'static str) {
    match env {
        Environment::SpotTestnet => ("testnet.binance.vision", "ws-api.testnet.binance.vision"),
        Environment::Live => ("api.binance.com", "ws-api.binance.com"),
    }
}
pub(crate) fn routes(
    env: Environment,
    credential: &str,
    access: BrokerAccess,
) -> Result<Vec<Route>> {
    use RouteUse::*;
    let (rest, ws) = hosts(env);
    let mut result = Vec::new();
    let mut http = |key: &str, path: &str, purpose: RouteUse, method: Method, keys: &[&str]| {
        let signed = key != "spot-ping";
        result.push(Route {
            key: key.into(),
            host: rest.into(),
            port: 443,
            path: path.into(),
            purpose,
            protocol: RouteProtocol::Https {
                method,
                query_keys: keys.iter().map(|s| s.to_string()).collect(),
            },
            credential: signed.then(|| credential.to_string()),
            authentication: if signed {
                AuthenticationFields {
                    query: vec!["timestamp".into(), "recvWindow".into(), "signature".into()],
                    headers: vec!["X-MBX-APIKEY".into()],
                }
            } else {
                Default::default()
            },
        });
    };
    http("spot-ping", "/api/v3/ping", BrokerRead, Method::Get, &[]);
    for (prefix, purpose) in [("spot", BrokerRead), ("recovery", BrokerReconcile)] {
        for (role, path, keys) in [
            ("account", "/api/v3/account", &["omitZeroBalances"][..]),
            ("open-orders", "/api/v3/openOrders", &[][..]),
            (
                "order",
                "/api/v3/order",
                &["symbol", "orderId", "origClientOrderId"][..],
            ),
            (
                "trades",
                "/api/v3/myTrades",
                &["symbol", "orderId", "fromId", "limit"][..],
            ),
        ] {
            http(
                &format!("{prefix}-{role}"),
                path,
                purpose,
                Method::Get,
                keys,
            );
        }
    }
    if access == BrokerAccess::Trading {
        http(
            "spot-submit",
            "/api/v3/order",
            BrokerSubmit,
            Method::Post,
            &[
                "symbol",
                "side",
                "type",
                "quantity",
                "newClientOrderId",
                "newOrderRespType",
                "price",
                "timeInForce",
            ],
        );
        http(
            "spot-cancel",
            "/api/v3/order",
            BrokerCancel,
            Method::Delete,
            &["symbol", "orderId", "origClientOrderId", "newClientOrderId"],
        );
    }
    result.push(Route {
        key: "spot-user-stream".into(),
        host: ws.into(),
        port: 443,
        path: "/ws-api/v3".into(),
        purpose: BrokerRead,
        protocol: RouteProtocol::Wss {
            subscribe: SUBSCRIBE.to_vec(),
            control: None,
        },
        credential: Some(credential.into()),
        authentication: Default::default(),
    });
    Ok(result)
}

/// 安装和运输共用的现货接入配置。仅携带凭据版本，不持有凭据正文。
pub struct SpotBinding<'a> {
    pub config: Configuration,
    pub access: BrokerAccess,
    pub credential_version: &'a str,
}

pub fn install(
    manager: &WasmPluginManager,
    provider: (&[u8], &str),
    verifier: (&[u8], &str),
    SpotBinding {
        config,
        access,
        credential_version,
    }: SpotBinding<'_>,
    limits: IoBudget,
    queue: TransportQueue,
    budget: ResourceBudget,
) -> Result<WasmBrokerSession> {
    if credential_version.is_empty() {
        return Err(onlyalpha_wasm_host::Error::InvalidHostInput(
            "BINANCE_CREDENTIAL_VERSION".into(),
        ));
    }
    let routes = Routes::new(routes(config.environment, credential_version, access)?)?;
    use Capability::*;
    manager.load_broker(
        provider.0,
        Some(verifier.0),
        BrokerInstallation {
            artifact_sha256: provider.1.into(),
            verifier_sha256: Some(verifier.1.into()),
            declaration: Declaration {
                plugin_id: "onlyalpha-broker-binance".into(),
                implementation: "binance.spot.broker".into(),
                version: super::VERSION.into(),
                capabilities: vec![
                    Connect,
                    Authenticate,
                    QueryBalances,
                    QueryPositions,
                    QueryOpenOrders,
                    QueryOrders,
                    QueryTrades,
                    QueryFeeEvidence,
                    SubmitOrder,
                    CancelOrder,
                    MarketOrder,
                    LimitOrder,
                    PartialFill,
                    PushOrderUpdates,
                    PushTradeUpdates,
                ],
            },
            configuration: config,
            access,
            credential_version: Some(credential_version.into()),
            routes,
            queue,
            io_budget: limits,
            component_handles: 16,
        },
        Some(budget),
    )
}
