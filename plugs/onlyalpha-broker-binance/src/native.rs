#[cfg(not(target_arch = "wasm32"))]
pub mod component;
pub mod component_transport;
#[cfg(not(target_arch = "wasm32"))]
pub mod prepared_transport;
mod private_http;
pub mod storage;
mod stream;
#[cfg(test)]
use normalize::*;
pub use private_http::Credentials;
#[cfg(test)]
use private_http::*;
#[cfg(test)]
use stream::subscribe_frame;

#[cfg(test)]
#[path = "tests/protocol_cases.rs"]
mod protocol_cases;
use onlyalpha_broker::Scope;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Environment {
    SpotTestnet,
    Live,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    ReadOnly,
    Trading,
}
/// 两个 Secret Slot 引用由宿主按当前 Generation 解密；引用必须精确到版本。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Binding {
    pub access: Access,
    pub artifact_sha256: String,
    pub scope: Scope,
    pub environment: Environment,
    pub uid: u64,
    pub key_slot: String,
    pub secret_slot: String,
}
impl Binding {
    fn validate(&self) -> Result<()> {
        let kind = self.scope.record()["runtime_kind"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if self.artifact_sha256.len() != 64
            || !self
                .artifact_sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || self.uid == 0
            || self.key_slot == self.secret_slot
            || [&self.key_slot, &self.secret_slot].iter().any(|s| {
                s.is_empty()
                    || s.len() > 256
                    || s.chars().any(|c| c.is_whitespace() || c.is_control())
            })
            || !matches!(
                (self.environment, kind.as_str()),
                (Environment::Live, "LIVE") | (Environment::SpotTestnet, "LIVE" | "SIM")
            )
        {
            return Err(err("BINANCE_BINDING"));
        }
        Ok(())
    }
}
pub struct BoundCredentials {
    binding: Binding,
    keys: Credentials,
}
impl BoundCredentials {
    pub fn new(binding: Binding, api_key: String, secret: String) -> Result<Self> {
        let keys = Credentials::new(api_key, secret)?;
        binding.validate()?;
        Ok(Self { binding, keys })
    }
}
