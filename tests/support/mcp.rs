use onlyalpha_json::{Value, parse_record};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, ClientConfig, ProtocolVersion},
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use std::{net::SocketAddr, time::Duration};

pub struct Agent(pub RunningService<RoleClient, ClientConfig>);
impl Agent {
    pub async fn connect(address: SocketAddr, token: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(180))
            .build()
            .unwrap();
        let transport = StreamableHttpClientTransport::with_client(
            http,
            StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp"))
                .auth_header(token)
                .reinit_on_expired_session(false),
        );
        let version = ProtocolVersion::V_2025_06_18;
        let client = ClientConfig::default()
            .with_protocol_version(version.clone())
            .serve(transport)
            .await
            .unwrap();
        let server = client.peer_info().unwrap();
        assert_eq!(server.protocol_version, version);
        assert!(server.capabilities.tools.is_some());
        assert_eq!(server.server_info.as_ref().unwrap().name, "OnlyAlpha");
        Self(client)
    }
    pub async fn result(&self, name: &'static str, args: &Value, error: bool) -> Value {
        let result = self
            .0
            .call_tool(
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(error), "{name}");
        assert_eq!(result.content.len(), 1);
        let text = &result.content[0].as_text().unwrap().text;
        parse_record(text.as_bytes(), 16 << 20).unwrap()
    }
    pub async fn close(self) {
        self.0.cancel().await.unwrap();
    }
}
