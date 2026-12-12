use onlyalpha_json::{JsonError, JsonLimits, Value};
use std::fmt;
pub(crate) const MINUTE_MS: i64 = 60_000;
pub const NATIVE_MINUTES: [u16; 8] = [1, 3, 5, 15, 30, 60, 120, 240];
pub fn native_interval(minutes: u16) -> Result<(&'static str, i64)> {
    let interval = match minutes {
        1 => "1m",
        3 => "3m",
        5 => "5m",
        15 => "15m",
        30 => "30m",
        60 => "1h",
        120 => "2h",
        240 => "4h",
        _ => return Err(Error::Range),
    };
    Ok((interval, i64::from(minutes) * MINUTE_MS))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Unsupported,
    Request,
    Deadline,
    Status,
    MediaType,
    Encoding,
    TooLarge,
    Json,
    Shape,
    Range,
    Order,
    Evidence,
}
impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Configuration => "BINANCE_PLUGIN_CONFIG_INVALID",
            Self::Unsupported => "BINANCE_PUBLIC_ENDPOINT_UNSUPPORTED",
            Self::Request => "BINANCE_PUBLIC_REQUEST_FAILED",
            Self::Deadline => "BINANCE_PUBLIC_REQUEST_DEADLINE_EXCEEDED",
            Self::Status => "BINANCE_HTTP_STATUS",
            Self::MediaType => "BINANCE_PUBLIC_RESPONSE_MEDIA_TYPE_INVALID",
            Self::Encoding => "BINANCE_PUBLIC_RESPONSE_ENCODING_UNSUPPORTED",
            Self::TooLarge => "BINANCE_PUBLIC_RESPONSE_TOO_LARGE",
            Self::Json => "BINANCE_PUBLIC_RESPONSE_NOT_JSON",
            Self::Shape => "BINANCE_PUBLIC_RESPONSE_SHAPE_INVALID",
            Self::Range => "BINANCE_KLINE_RANGE_INVALID",
            Self::Order => "BINANCE_KLINE_PAGE_ORDER_INVALID",
            Self::Evidence => "BINANCE_RAW_EVIDENCE_UNAVAILABLE",
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

pub fn symbol(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_alphanumeric() && !c.is_lowercase())
}

pub fn spot_host(environment: &str, profile: &str) -> Option<&'static str> {
    Some(match (environment, profile) {
        ("GLOBAL", "PUBLIC_MARKET_DATA") => "data-api.binance.vision",
        ("GLOBAL", "STANDARD") => "api.binance.com",
        ("GLOBAL", "GCP") => "api-gcp.binance.com",
        ("GLOBAL", "API1") => "api1.binance.com",
        ("GLOBAL", "API2") => "api2.binance.com",
        ("GLOBAL", "API3") => "api3.binance.com",
        ("GLOBAL", "API4") => "api4.binance.com",
        ("US", "DEFAULT") => "api.binance.us",
        ("SPOT_TESTNET", "DEFAULT") => "testnet.binance.vision",
        ("SPOT_TESTNET", "GCP") => "api1.testnet.binance.vision",
        _ => return None,
    })
}

/// The USD-M transport can join routes only against a supported HTTPS root.
pub fn valid_usdm_base(base: &str) -> bool {
    let Ok(uri) = base.parse::<http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    let host = authority.host();
    if uri.scheme_str() != Some("https")
        || uri.path() != "/"
        || uri.query().is_some()
        || base.contains('#')
        || authority.as_str().contains(['@', '%'])
        || (authority.as_str() != host
            && !authority.port().is_some_and(|port| {
                port.as_u16() > 0 && port.as_str().bytes().all(|byte| byte.is_ascii_digit())
            }))
    {
        return false;
    }
    if let Ok(address) = host.parse::<std::net::Ipv4Addr>() {
        return address.to_string() == host;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    // URL parsers interpret a final numeric label as IPv4, including shorthand.
    let last = name.rsplit('.').next().unwrap_or_default();
    name.len() <= 253
        && !last.bytes().all(|byte| byte.is_ascii_digit())
        && !last
            .to_ascii_lowercase()
            .strip_prefix("0x")
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                // IDNA labels require conversion beyond this literal DNS contract.
                && !label.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("xn--"))
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub fn lookup_parameters(instruments: bool, symbols: &[String]) -> Option<Vec<(String, String)>> {
    if symbols.len() > 25
        || symbols.iter().any(|s| !symbol(s))
        || symbols
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != symbols.len()
    {
        return None;
    }
    let mut params = Vec::new();
    if instruments {
        params.push(("showPermissionSets".into(), "false".into()));
    }
    if symbols.is_empty() {
        if !instruments {
            return None;
        }
        params.push(("permissions".into(), "SPOT".into()));
    } else {
        params.push(("symbols".into(), serde_json::to_string(symbols).ok()?));
    }
    Some(params)
}
pub fn encoded_query(params: &[(String, String)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for (i, (key, value)) in params.iter().enumerate() {
        if i != 0 {
            s.push('&');
        }
        for (n, part) in [key, value].into_iter().enumerate() {
            if n == 1 {
                s.push('=');
            }
            for b in part.bytes() {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    s.push(char::from(b));
                } else {
                    let _ = write!(s, "%{b:02X}");
                }
            }
        }
    }
    s
}

pub(crate) const RESPONSE_JSON_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: (8 * 1024 * 1024),
    max_output_bytes: (8 * 1024 * 1024),
    max_depth: 64,
    max_nodes: (8 * 1024 * 1024),
    max_object_members: (8 * 1024 * 1024),
    max_errors: 1,
    max_number_bytes: (8 * 1024 * 1024),
    max_abs_exponent: Some(4096),
};

pub(crate) fn response_json_error(error: JsonError) -> Error {
    match error {
        JsonError::ResourceLimit | JsonError::Unavailable => Error::TooLarge,
        _ => Error::Json,
    }
}

pub(crate) fn decode_json(bytes: &[u8]) -> Result<Value> {
    let limits = JsonLimits {
        max_nodes: bytes.len(),
        max_object_members: bytes.len(),
        max_number_bytes: bytes.len(),
        ..RESPONSE_JSON_LIMITS
    };
    let value = onlyalpha_json::parse_value(bytes, &limits).map_err(response_json_error)?;
    if !value.is_array() && !value.is_object() {
        return Err(Error::Shape);
    }
    Ok(value)
}
