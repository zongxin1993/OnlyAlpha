use std::{env, net::IpAddr};

use tokio_postgres::{
    Config,
    config::{Host, SslMode},
};

/// 测试只接收入口已投递的字段，禁止通过业务配置文件补入其他身份。
pub fn check_test_databases() -> Result<(), onlyalpha::storage::PreflightError> {
    use onlyalpha::storage::PreflightError;
    if env::var_os("ONLYALPHA_ENV_FILE").is_some() {
        return Err(PreflightError::InvalidSetting("ONLYALPHA_ENV_FILE"));
    }
    for key in [
        "ONLYALPHA_POSTGRES_DATABASE",
        "ONLYALPHA_CLICKHOUSE_DATABASE",
    ] {
        if let Some(value) = env::var_os(key)
            && !value.to_str().is_some_and(|name| {
                name.len() > 5
                    && name.ends_with("_test")
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
            return Err(PreflightError::InvalidSetting(key));
        }
    }
    Ok(())
}

pub fn fixture_config(database: &str, key: &str) -> Config {
    check_test_databases().expect("测试登录未隔离");
    fixture_dsn(
        database,
        &env::var(key).unwrap_or_else(|_| panic!("缺少测试配置 {key}")),
    )
}

/// 经环境或独立签发原件交付的连接均须在首次连接前通过同一隔离检查。
pub fn fixture_dsn(database: &str, dsn: &str) -> Config {
    assert!(
        (6..=63).contains(&database.len())
            && database.ends_with("_test")
            && database
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    );
    let config: Config = dsn
        .parse()
        .unwrap_or_else(|_| panic!("PostgreSQL 夹具连接配置无效"));
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("夹具需要 PostgreSQL 本机回环连接");
    };
    assert!(host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()));
    assert!(config.get_hostaddrs().is_empty());
    assert!(config.get_ports().len() <= 1);
    assert!(config.get_dbname() == Some(database));
    assert!(
        config
            .get_user()
            .is_some_and(|user| !user.trim().is_empty())
    );
    assert_eq!(config.get_ssl_mode(), SslMode::Disable);
    assert!(config.get_options().is_none());
    config
}

pub fn verify_logins(configs: &[Config]) {
    let port = |config: &Config| config.get_ports().first().copied().unwrap_or(5432);
    for (index, config) in configs.iter().enumerate() {
        assert_eq!(config.get_hosts(), configs[0].get_hosts());
        assert_eq!(port(config), port(&configs[0]));
        assert!(
            configs[..index]
                .iter()
                .all(|other| other.get_user() != config.get_user())
        );
    }
}
