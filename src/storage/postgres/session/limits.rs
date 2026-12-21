//! 控制事务和续租取锁反例使用相同的本地时限。数据库现有设置更严格时保留原值。

use tokio_postgres::{Error, Transaction};

pub(super) async fn apply(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.batch_execute("SET LOCAL search_path = pg_catalog; SET LOCAL TIME ZONE 'UTC'")
        .await?;
    // pg_settings reports these two values in milliseconds. Keep stricter local settings.
    tx.query(
        "SELECT set_config(name, LEAST(COALESCE(NULLIF(setting::int, 0), limits.maximum), limits.maximum)::text, true) \
         FROM pg_settings JOIN (VALUES ('statement_timeout', 5000), ('lock_timeout', 2000)) limits(guc, maximum) \
         ON name = limits.guc",
        &[],
    ).await?;
    Ok(())
}
