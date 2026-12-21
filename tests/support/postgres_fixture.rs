use std::{env, net::IpAddr};

use tokio_postgres::{
    Config,
    config::{Host, SslMode},
};

pub fn fixture_config(database: &str, key: &str) -> Config {
    assert!(
        (6..=63).contains(&database.len())
            && database.ends_with("_test")
            && database
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    );
    let config: Config = env::var(key)
        .unwrap_or_else(|_| panic!("缺少测试配置 {key}"))
        .parse()
        .unwrap_or_else(|_| panic!("PostgreSQL 夹具连接配置无效 {key}"));
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("夹具需要 PostgreSQL 本机回环连接");
    };
    assert!(host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()));
    assert!(config.get_hostaddrs().is_empty());
    assert!(config.get_ports().len() <= 1);
    assert_eq!(config.get_dbname(), Some(database));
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
