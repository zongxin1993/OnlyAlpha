use std::{collections::BTreeSet, time::Duration};

use onlyalpha_json::{JsonLimits, Value, encode_record, parse_value};
use reqwest::{Client, StatusCode, header::CACHE_CONTROL, redirect::Policy};
use sha2::{Digest, Sha256};

use crate::market_source::{PhysicalPartition, SourceProofError};

use super::{
    ClickHouseSettings,
    PreflightError::{self, *},
    migrations::{CLICKHOUSE, verify_ledger},
};

struct TableLayout {
    name: &'static str,
    order_by: &'static str,
    partition_time_column: Option<&'static str>,
}

enum ReadFailure {
    Transport,
    Server,
    Budget,
}

const TABLES: &[TableLayout] = &[
    TableLayout {
        name: "market_raw_event",
        order_by: "source_id, segment_id, record_ordinal, raw_event_id",
        partition_time_column: Some("ts_receive_ns"),
    },
    TableLayout {
        name: "market_trade",
        order_by: "source_id, instrument_id, ts_event_ns, canonical_fact_id, raw_event_id",
        partition_time_column: Some("ts_event_ns"),
    },
    TableLayout {
        name: "market_bar",
        order_by: "source_id, instrument_id, bar_start_ns, canonical_fact_id, raw_event_id",
        partition_time_column: Some("ts_event_ns"),
    },
    TableLayout {
        name: "market_reference_price",
        order_by: "source_id, instrument_id, ts_event_ns, canonical_fact_id, raw_event_id",
        partition_time_column: Some("ts_event_ns"),
    },
    TableLayout {
        name: "onlyalpha_schema_migration",
        order_by: "migration_id",
        partition_time_column: None,
    },
];
const METADATA_TABLES: &[&str] = &["enabled_roles", "tables", "columns"];
const IDENTITY_QUERY: &str = "SELECT currentDatabase(), currentUser(), toString(serverUUID()), \
    getSetting('result_overflow_mode'), getSetting('timeout_overflow_mode'), \
    toString(toUInt8(empty(getSetting('additional_table_filters')) \
    AND empty(getSetting('additional_result_filter'))))";
const RESPONSE_LIMIT: usize = 64 * 1024;
const JSON_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: RESPONSE_LIMIT,
    max_output_bytes: RESPONSE_LIMIT,
    max_depth: 6,
    max_nodes: 4_096,
    max_object_members: 32,
    max_errors: 1,
    max_number_bytes: 32,
    max_abs_exponent: None,
};

const COMMON_CANONICAL_COLUMNS: &[(&str, &str)] = &[
    ("canonical_fact_id", "String"),
    ("source_id", "String"),
    ("instrument_id", "String"),
    ("segment_id", "String"),
    ("segment_content_hash", "FixedString(64)"),
    ("capture_session_id", "String"),
    ("raw_event_id", "String"),
    ("ts_event_ns", "Int64"),
    ("ts_receive_ns", "Int64"),
    ("ts_ingest_ns", "Int64"),
    ("provenance", "LowCardinality(String)"),
    ("quality_state", "LowCardinality(String)"),
    ("canonical_payload_json", "String"),
    ("canonical_payload_hash", "FixedString(64)"),
    ("normalizer_id", "String"),
    ("normalizer_version", "String"),
    ("record_hash", "FixedString(64)"),
];

const TABLE_COLUMNS: &[(&str, &[(&str, &str)])] = &[
    (
        "market_raw_event",
        &[
            ("raw_event_id", "String"),
            ("source_id", "String"),
            ("provider", "LowCardinality(String)"),
            ("venue", "LowCardinality(String)"),
            ("market", "LowCardinality(String)"),
            ("stream", "LowCardinality(String)"),
            ("capture_session_id", "String"),
            ("segment_id", "String"),
            ("segment_content_hash", "FixedString(64)"),
            ("record_ordinal", "UInt64"),
            ("provider_event_type", "LowCardinality(String)"),
            ("provider_event_id", "Nullable(String)"),
            ("provider_sequence", "Nullable(Int64)"),
            ("ts_event_ns", "Nullable(Int64)"),
            ("ts_receive_ns", "Int64"),
            ("ts_ingest_ns", "Int64"),
            ("payload_codec", "LowCardinality(String)"),
            ("provider_schema", "String"),
            ("integration_binding_fingerprint", "Nullable(String)"),
            ("provenance", "LowCardinality(String)"),
            ("raw_payload_base64", "String"),
            ("raw_sha256", "FixedString(64)"),
            ("record_hash", "FixedString(64)"),
        ],
    ),
    (
        "market_trade",
        &[
            ("provider_event_id", "Nullable(String)"),
            ("provider_sequence", "Nullable(Int64)"),
            ("price", "Decimal(76, 18)"),
            ("price_precision", "UInt8"),
            ("quantity", "Decimal(76, 18)"),
            ("quantity_precision", "UInt8"),
            ("aggressor_side", "Nullable(String)"),
        ],
    ),
    (
        "market_bar",
        &[
            ("bar_start_ns", "Int64"),
            ("bar_end_ns", "Int64"),
            ("bar_type_json", "String"),
            ("open", "Decimal(76, 18)"),
            ("high", "Decimal(76, 18)"),
            ("low", "Decimal(76, 18)"),
            ("close", "Decimal(76, 18)"),
            ("price_precision", "UInt8"),
            ("volume", "Decimal(76, 18)"),
            ("quantity_precision", "UInt8"),
            ("quote_volume", "Nullable(Decimal(76, 18))"),
            ("trade_count", "Nullable(UInt64)"),
        ],
    ),
    (
        "market_reference_price",
        &[
            ("reference_kind", "LowCardinality(String)"),
            ("price", "Nullable(Decimal(76, 18))"),
            ("price_precision", "Nullable(UInt8)"),
        ],
    ),
    (
        "onlyalpha_schema_migration",
        &[
            ("migration_id", "String"),
            ("checksum_sha256", "FixedString(64)"),
            ("applied_at", "DateTime64(9, 'UTC')"),
        ],
    ),
];

pub(super) async fn verify(settings: &ClickHouseSettings) -> Result<(), PreflightError> {
    Connection::verified(settings).await.map(|_| ())
}

pub(crate) struct Connection<'a> {
    client: Client,
    settings: &'a ClickHouseSettings,
    server: String,
}

impl Connection<'_> {
    pub(crate) async fn verified(
        settings: &ClickHouseSettings,
    ) -> Result<Connection<'_>, PreflightError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| ClickHouseConnection)?;
        let mut connection = Connection {
            client,
            settings,
            server: String::new(),
        };
        let server = connection.verify_identity().await?;
        connection.verify_permissions().await?;
        connection.verify_row_policies(&server).await?;
        connection.verify_schema().await?;

        let query = format!(
            "SELECT migration_id, checksum_sha256 FROM onlyalpha_schema_migration \
             ORDER BY migration_id LIMIT {}",
            CLICKHOUSE.len() + 1
        );
        let rows = connection.read_rows(&query, ClickHouseMigrations).await?;
        let ledger = rows
            .iter()
            .map(|row| string_fields(row).map(|[id, digest]| (id, digest)))
            .collect::<Option<Vec<_>>>()
            .ok_or(ClickHouseMigrations)?;
        if !verify_ledger(CLICKHOUSE, ledger) {
            return Err(ClickHouseMigrations);
        }
        connection.server = server;
        Ok(connection)
    }

    pub(crate) async fn market_is_empty(&self) -> Result<bool, PreflightError> {
        let rows = self
            .read_rows(
                "SELECT toUInt8(NOT EXISTS(SELECT 1 FROM market_raw_event LIMIT 1)
                    AND NOT EXISTS(SELECT 1 FROM market_trade LIMIT 1)
                    AND NOT EXISTS(SELECT 1 FROM market_bar LIMIT 1)
                    AND NOT EXISTS(SELECT 1 FROM market_reference_price LIMIT 1))",
                ClickHouseSchema,
            )
            .await?;
        match rows.as_slice() {
            [row] => match row.as_array().map(Vec::as_slice) {
                Some([value]) if value.as_u64() == Some(1) => Ok(true),
                Some([value]) if value.as_u64() == Some(0) => Ok(false),
                _ => Err(ClickHouseSchema),
            },
            _ => Err(ClickHouseSchema),
        }
    }

    /// Publish a sealed segment through a separate, INSERT-only login. The
    /// independently verified reader classifies the complete physical state.
    pub(crate) async fn publish_market_segment(
        &self,
        segment: &str,
        raw: &[Value],
        bars: &[Value],
        partitions: &[PhysicalPartition; 4],
        budget: usize,
        authorize_submission: impl FnOnce() -> Result<bool, SourceProofError>,
    ) -> Result<(), SourceProofError> {
        if self
            .verify_market_segment(segment, partitions, budget)
            .await
            .is_ok()
        {
            return Ok(());
        }
        let empty = partitions.each_ref().map(|part| PhysicalPartition {
            table: part.table.clone(),
            rows: 0,
            digest: super::sha256_hex(b""),
        });
        self.verify_market_segment(segment, &empty, budget).await?;
        let user = std::env::var("ONLYALPHA_CLICKHOUSE_INGEST_USER")
            .map_err(|_| SourceProofError::Unavailable)?;
        let secret = std::env::var("ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD")
            .map_err(|_| SourceProofError::Unavailable)?;
        if !super::identifier(&user)
            || secret.is_empty()
            || user == self.settings.user
            || user == self.settings.policy_reader_user
        {
            return Err(SourceProofError::Unavailable);
        }
        let login = (user.as_str(), secret.as_str());
        let identity = self
            .read_rows_as(login, IDENTITY_QUERY, ClickHouseIdentity)
            .await
            .map_err(|_| SourceProofError::Unavailable)?;
        if verify_identity_rows(&identity, &self.settings.database, &user).ok()
            != Some(&self.server)
        {
            return Err(SourceProofError::Mismatch);
        }
        let roles = self
            .read_rows_as(
                login,
                "SELECT arrayJoin(currentRoles())",
                ClickHousePermissions,
            )
            .await
            .map_err(|_| SourceProofError::Unavailable)?;
        if !roles.is_empty() {
            return Err(SourceProofError::Mismatch);
        }
        let grants = self
            .read_rows_as(login, "SHOW GRANTS", ClickHousePermissions)
            .await
            .map_err(|_| SourceProofError::Unavailable)?;
        let mut remaining = BTreeSet::from(["market_raw_event", "market_bar"]);
        for grant in &grants {
            let [value] = string_fields(grant).ok_or(SourceProofError::Mismatch)?;
            let (scope, grantee) = value
                .strip_prefix("GRANT INSERT ON ")
                .and_then(|value| value.split_once(" TO "))
                .ok_or(SourceProofError::Mismatch)?;
            let (db, table) = scope.split_once('.').ok_or(SourceProofError::Mismatch)?;
            let table = remaining
                .iter()
                .copied()
                .find(|name| identifier_matches(table, name))
                .ok_or(SourceProofError::Mismatch)?;
            if !identifier_matches(db, &self.settings.database)
                || !identifier_matches(grantee, &user)
            {
                return Err(SourceProofError::Mismatch);
            }
            remaining.remove(table);
        }
        if !remaining.is_empty() {
            return Err(SourceProofError::Mismatch);
        }
        let raw = insert_body(raw, budget)?;
        let bars = insert_body(bars, budget)?;
        if !authorize_submission()? {
            return Err(SourceProofError::Unavailable);
        }
        for (table, body) in [("market_raw_event", raw), ("market_bar", bars)] {
            if self.insert_market_rows(login, table, body).await.is_err() {
                // A dropped reply can follow a successful INSERT. Only an
                // exact full readback can turn it into a known publication.
                return self
                    .verify_market_segment(segment, partitions, budget)
                    .await
                    .map(|_| ())
                    .map_err(|_| SourceProofError::Unavailable);
            }
        }
        self.verify_market_segment(segment, partitions, budget)
            .await
            .map(|_| ())
    }

    async fn insert_market_rows(
        &self,
        (user, secret): (&str, &str),
        table: &'static str,
        body: Vec<u8>,
    ) -> Result<(), SourceProofError> {
        let sql = format!("INSERT INTO {table} FORMAT JSONEachRow");
        let mut url = self.settings.url.clone();
        url.query_pairs_mut().extend_pairs([
            ("database", self.settings.database.as_str()),
            ("async_insert", "0"),
            ("wait_end_of_query", "1"),
            ("input_format_defaults_for_omitted_fields", "0"),
            ("query", sql.as_str()),
        ]);
        let mut response = self
            .client
            .post(url)
            .header(CACHE_CONTROL, "no-store")
            .basic_auth(user, Some(secret))
            .body(body)
            .send()
            .await
            .map_err(|_| SourceProofError::Unavailable)?;
        if response.status() != StatusCode::OK
            || response
                .headers()
                .contains_key("x-clickhouse-exception-code")
            || response
                .chunk()
                .await
                .map_err(|_| SourceProofError::Unavailable)?
                .is_some()
        {
            return Err(SourceProofError::Unavailable);
        }
        Ok(())
    }

    async fn verify_identity(&self) -> Result<String, PreflightError> {
        let rows = self.read_rows(IDENTITY_QUERY, ClickHouseIdentity).await?;
        let server = verify_identity_rows(&rows, &self.settings.database, &self.settings.user)?;
        let rows = self
            .read_rows(
                "SELECT role_name, with_admin_option FROM system.enabled_roles",
                ClickHouseIdentity,
            )
            .await?;
        let actual_roles = rows
            .iter()
            .map(|row| match row.as_array()?.as_slice() {
                [name, admin] if admin.as_u64() == Some(0) => name.as_str(),
                _ => None,
            })
            .collect::<Option<BTreeSet<_>>>()
            .ok_or(ClickHousePermissions)?;
        if rows.len() != actual_roles.len()
            || actual_roles
                .into_iter()
                .ne(self.settings.roles.iter().map(String::as_str))
        {
            return Err(ClickHouseIdentity);
        }
        Ok(server.to_owned())
    }

    async fn verify_permissions(&self) -> Result<(), PreflightError> {
        self.verify_grants("SHOW GRANTS", &self.settings.user)
            .await?;
        // Direct grants also expose dormant roles and delegation options. Every
        // permitted role must already be in the verified enabled-role closure.
        for role in &self.settings.roles {
            // Settings has already validated these names as ASCII identifiers.
            self.verify_grants(&format!("SHOW GRANTS FOR `{role}`"), role)
                .await?;
        }
        for table in TABLES {
            let rows = self
                .read_rows(
                    &format!(
                        "CHECK GRANT SELECT ON `{}`.`{}`",
                        self.settings.database, table.name
                    ),
                    ClickHousePermissions,
                )
                .await?;
            let [row] = rows.as_slice() else {
                return Err(ClickHousePermissions);
            };
            if !matches!(row.as_array().map(Vec::as_slice), Some([allowed]) if allowed.as_u64() == Some(1))
            {
                return Err(ClickHousePermissions);
            }
        }
        Ok(())
    }

    async fn verify_grants(&self, query: &str, grantee: &str) -> Result<(), PreflightError> {
        let grants = self.read_rows(query, ClickHousePermissions).await?;
        if !grants.iter().all(|row| {
            string_fields(row).is_some_and(|[grant]| permitted_grant(grant, grantee, self.settings))
        }) {
            return Err(ClickHousePermissions);
        }
        Ok(())
    }

    async fn verify_row_policies(&self, server: &str) -> Result<(), PreflightError> {
        let database = &self.settings.database;
        let user = &self.settings.policy_reader_user;
        let credentials = (user.as_str(), self.settings.policy_reader_password.as_str());
        let rows = self
            .read_rows_as(credentials, IDENTITY_QUERY, ClickHouseIdentity)
            .await?;
        if verify_identity_rows(&rows, database, user)? != server {
            return Err(ClickHouseIdentity);
        }
        let grants = self
            .read_rows_as(credentials, "SHOW GRANTS", ClickHousePermissions)
            .await?;
        if !matches!(grants.as_slice(), [row] if string_fields(row).is_some_and(|[grant]|
            policy_reader_grant(grant, database, user)))
        {
            return Err(ClickHousePermissions);
        }
        // SHOW CREATE reads the native access catalog. SHOW ROW POLICIES reads
        // system.row_policies, whose query result may itself be filtered.
        let rows = self
            .read_rows_as(
                credentials,
                &format!("SHOW CREATE ROW POLICIES ON `{database}`.*"),
                ClickHousePermissions,
            )
            .await?;
        verify_policy_catalog(&rows, database)
    }

    async fn verify_schema(&self) -> Result<(), PreflightError> {
        let table_filter = TABLES
            .iter()
            .map(|table| format!("'{}'", table.name))
            .collect::<Vec<_>>()
            .join(", ");
        let partition_cases = TABLES
            .iter()
            .filter_map(|table| {
                let column = table.partition_time_column?;
                Some(format!("name = '{}', '{column}', ", table.name))
            })
            .collect::<String>();
        // The server serializes the actual key AST. Compare its partition
        // expression through the same formatter as the expected expression.
        let rows = self
            .read_rows(
                &format!(
                    "SELECT name, engine, storage_policy, sorting_key, primary_key, partition_key, \
                     toString(toUInt8(formatQuerySingleLine(concat('SELECT ', if(empty(partition_key), 'NULL', partition_key))) = \
                         formatQuerySingleLine(concat('SELECT toYYYYMM(toDateTime64(', \
                             multiIf({partition_cases} 'ts_event_ns'), ' / 1000000000, 9, ''UTC''))')))), \
                     formatQuerySingleLine(create_table_query) FROM system.tables \
                     WHERE database = currentDatabase() AND name IN ({table_filter})"
                ),
                ClickHouseSchema,
            )
            .await?;
        verify_table_layouts(&rows, &self.settings.storage_policy)?;

        let rows = self
            .read_rows(
                &format!(
                    "SELECT table, name, type, default_kind FROM system.columns \
                         WHERE database = currentDatabase() AND table IN ({table_filter})"
                ),
                ClickHouseSchema,
            )
            .await?;
        let mut expected = BTreeSet::new();
        for &(table, columns) in TABLE_COLUMNS {
            expected.extend(columns.iter().map(|&(name, kind)| [table, name, kind]));
        }
        for table in ["market_trade", "market_bar", "market_reference_price"] {
            expected.extend(
                COMMON_CANONICAL_COLUMNS
                    .iter()
                    .map(|&(name, kind)| [table, name, kind]),
            );
        }
        for row in &rows {
            let Some([table, name, kind, ""]) = string_fields(row) else {
                return Err(ClickHouseSchema);
            };
            let kind = match kind {
                "Decimal256(18)" => "Decimal(76, 18)",
                "Nullable(Decimal256(18))" => "Nullable(Decimal(76, 18))",
                kind => kind,
            };
            if !expected.remove(&[table, name, kind]) {
                return Err(ClickHouseSchema);
            }
        }
        if !expected.is_empty() {
            return Err(ClickHouseSchema);
        }
        Ok(())
    }

    async fn read_rows(
        &self,
        sql: &str,
        error: PreflightError,
    ) -> Result<Vec<Value>, PreflightError> {
        self.read_rows_as((&self.settings.user, &self.settings.password), sql, error)
            .await
    }

    async fn read_rows_as(
        &self,
        (user, password): (&str, &str),
        sql: &str,
        error: PreflightError,
    ) -> Result<Vec<Value>, PreflightError> {
        let bytes = self
            .read_json((user, password), sql, &[], RESPONSE_LIMIT)
            .await
            .map_err(|failure| match failure {
                ReadFailure::Transport => ClickHouseConnection,
                ReadFailure::Server | ReadFailure::Budget => error,
            })?;
        parse_rows(&bytes, &JSON_LIMITS).ok_or(error)
    }

    async fn read_json(
        &self,
        (user, password): (&str, &str),
        sql: &str,
        parameters: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Vec<u8>, ReadFailure> {
        let mut url = self.settings.url.clone();
        url.query_pairs_mut()
            .extend_pairs([
                ("database", self.settings.database.as_str()),
                ("default_format", "JSONCompact"),
                ("wait_end_of_query", "1"),
                ("query", sql),
            ])
            .extend_pairs(parameters.iter().copied());
        // ClickHouse executes GET in read-only mode. Credentials stay in the
        // authorization header and transport and server errors stay redacted.
        let mut response = self
            .client
            .get(url)
            .header(CACHE_CONTROL, "no-store")
            .basic_auth(user, Some(password))
            .send()
            .await
            .map_err(|_| ReadFailure::Transport)?;
        if response.status() != StatusCode::OK
            || response
                .headers()
                .contains_key("x-clickhouse-exception-code")
        {
            return Err(ReadFailure::Server);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ReadFailure::Transport)? {
            if chunk.len() > max_bytes - body.len() {
                return Err(ReadFailure::Budget);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    pub(crate) async fn verify_market_segment(
        &self,
        segment_id: &str,
        expected: &[PhysicalPartition; 4],
        remaining_bytes: usize,
    ) -> Result<(usize, Vec<Value>), SourceProofError> {
        let mut used_bytes = 0;
        let mut bars = Vec::new();
        for part in expected {
            let fields = physical_fields(&part.table).ok_or(SourceProofError::Mismatch)?;
            let selection = fields
                .iter()
                .map(|name| format!("toString({name}) AS {name}"))
                .collect::<Vec<_>>()
                .join(",");
            let table = &part.table;
            let limit = part
                .rows
                .checked_add(1)
                .ok_or(SourceProofError::BudgetExceeded)?;
            let query = format!(
                "SELECT {selection} FROM {table} WHERE segment_id={{segment:String}} LIMIT {limit}",
            );
            let available = remaining_bytes - used_bytes;
            // A raw row carries the original file as Base64. Its wire representation
            // can exceed 8 MiB even when the original fits the WAL input limit.
            let response_limit = if table == "market_raw_event" {
                available
            } else {
                available.min(8 * 1024 * 1024)
            };
            let body = self
                .read_json(
                    (&self.settings.user, &self.settings.password),
                    &query,
                    &[("param_segment", segment_id)],
                    response_limit,
                )
                .await
                .map_err(|failure| match failure {
                    ReadFailure::Transport | ReadFailure::Server => SourceProofError::Unavailable,
                    ReadFailure::Budget => SourceProofError::BudgetExceeded,
                })?;
            used_bytes += body.len();
            let limits = JsonLimits {
                max_input_bytes: response_limit,
                max_output_bytes: response_limit,
                max_nodes: limit.saturating_mul(fields.len() + 1).saturating_add(256),
                ..JSON_LIMITS
            };
            let rows = parse_rows(&body, &limits).ok_or(SourceProofError::Unavailable)?;
            if rows.len() != part.rows {
                return Err(SourceProofError::Mismatch);
            }
            if physical_rows_digest(&fields, &rows)? != part.digest {
                return Err(SourceProofError::Mismatch);
            }
            if table == "market_bar" {
                bars = rows;
            }
        }
        Ok((used_bytes, bars))
    }
}

fn insert_body(rows: &[Value], budget: usize) -> Result<Vec<u8>, SourceProofError> {
    let mut body = Vec::new();
    for row in rows {
        let record = encode_record(row, budget - body.len())
            .map_err(|_| SourceProofError::BudgetExceeded)?;
        if record.len() >= budget - body.len() {
            return Err(SourceProofError::BudgetExceeded);
        }
        body.extend_from_slice(&record);
        body.push(b'\n');
    }
    Ok(body)
}

pub(crate) fn expected_partition(
    table: &str,
    rows: &[Value],
) -> Result<PhysicalPartition, SourceProofError> {
    let fields = physical_fields(table).ok_or(SourceProofError::Mismatch)?;
    let ordered = rows
        .iter()
        .map(|row| {
            let values = fields
                .iter()
                .map(|field| match row.get(*field) {
                    Some(Value::Number(number)) => Ok(Value::String(number.to_string())),
                    Some(value @ (Value::Null | Value::String(_))) => Ok(value.clone()),
                    _ => Err(SourceProofError::Mismatch),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(values))
        })
        .collect::<Result<Vec<_>, SourceProofError>>()?;
    Ok(PhysicalPartition {
        table: table.to_owned(),
        rows: rows.len(),
        digest: physical_rows_digest(&fields, &ordered)?,
    })
}

fn physical_rows_digest(fields: &[&str], rows: &[Value]) -> Result<String, SourceProofError> {
    let mut frames = rows
        .iter()
        .map(|row| frame_physical_row(row, fields))
        .collect::<Option<Vec<_>>>()
        .ok_or(SourceProofError::Mismatch)?;
    frames.sort_unstable();
    if frames.windows(2).any(|rows| rows[0] == rows[1]) {
        return Err(SourceProofError::Mismatch);
    }
    let mut digest = Sha256::new();
    for frame in frames {
        digest.update(frame.as_bytes());
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn parse_rows(body: &[u8], limits: &JsonLimits) -> Option<Vec<Value>> {
    let Value::Object(mut document) = parse_value(body, limits).ok()? else {
        return None;
    };
    let Value::Array(rows) = document.remove("data")? else {
        return None;
    };
    (!document.contains_key("exception")
        && document.get("rows").and_then(Value::as_u64) == Some(rows.len() as u64))
    .then_some(rows)
}

// The order is the retained market_segment_physical_proof identity, independent
// of SQL column ordering and the preflight column-layout declarations.
pub(crate) fn physical_fields(table: &str) -> Option<Vec<&'static str>> {
    Some(match table {
        "market_raw_event" => "raw_event_id source_id provider venue market stream capture_session_id segment_id segment_content_hash record_ordinal provider_event_type provider_event_id provider_sequence ts_event_ns ts_receive_ns ts_ingest_ns payload_codec provider_schema integration_binding_fingerprint provenance raw_payload_base64 raw_sha256 record_hash",
        "market_trade" => "canonical_fact_id source_id instrument_id segment_id segment_content_hash capture_session_id raw_event_id provider_event_id provider_sequence ts_event_ns ts_receive_ns ts_ingest_ns price price_precision quantity quantity_precision aggressor_side provenance quality_state canonical_payload_json canonical_payload_hash normalizer_id normalizer_version record_hash",
        "market_bar" => "canonical_fact_id source_id instrument_id segment_id segment_content_hash capture_session_id raw_event_id ts_event_ns ts_receive_ns ts_ingest_ns bar_start_ns bar_end_ns bar_type_json open high low close price_precision volume quantity_precision quote_volume trade_count provenance quality_state canonical_payload_json canonical_payload_hash normalizer_id normalizer_version record_hash",
        "market_reference_price" => "canonical_fact_id source_id instrument_id segment_id segment_content_hash capture_session_id raw_event_id ts_event_ns ts_receive_ns ts_ingest_ns reference_kind price price_precision provenance quality_state canonical_payload_json canonical_payload_hash normalizer_id normalizer_version record_hash",
        _ => return None,
    }.split_whitespace().collect())
}

fn frame_physical_row(value: &Value, fields: &[&str]) -> Option<String> {
    use std::fmt::Write;
    let values = value.as_array()?;
    if values.len() != fields.len() {
        return None;
    }
    let mut framed = String::new();
    for (value, field) in values.iter().zip(fields) {
        let tag = match *field {
            "price" | "quantity" | "open" | "high" | "low" | "close" | "volume"
            | "quote_volume" => 'D',
            "record_ordinal" | "provider_sequence" | "ts_event_ns" | "ts_receive_ns"
            | "ts_ingest_ns" | "bar_start_ns" | "bar_end_ns" | "price_precision"
            | "quantity_precision" | "trade_count" => 'I',
            _ => 'S',
        };
        if value.is_null() {
            write!(&mut framed, "{tag}N").ok()?;
        } else {
            let text = value.as_str()?;
            let normalized = match tag {
                'I' => text.parse::<i128>().ok()?.to_string(),
                'D' => retained_decimal(text)?,
                _ => text.to_owned(),
            };
            write!(&mut framed, "{tag}V{}:{normalized}", normalized.len()).ok()?;
        }
    }
    Some(framed)
}

fn retained_decimal(text: &str) -> Option<String> {
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |v| (true, v));
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|v| v.is_ascii_digit())
        || !fraction.bytes().all(|v| v.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let fraction = fraction.trim_end_matches('0');
    if whole.len() > 58 || fraction.len() > 18 {
        return None;
    }
    let sign = if negative && (whole != "0" || !fraction.is_empty()) {
        "-"
    } else {
        ""
    };
    Some(if fraction.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    })
}

fn verify_identity_rows<'a>(
    rows: &'a [Value],
    expected_database: &str,
    expected_user: &str,
) -> Result<&'a str, PreflightError> {
    let [row] = rows else {
        return Err(ClickHouseIdentity);
    };
    let Some(
        [
            database,
            user,
            server,
            result_overflow,
            timeout_overflow,
            no_filters,
        ],
    ) = string_fields(row)
    else {
        return Err(ClickHouseIdentity);
    };
    if database != expected_database || user != expected_user || !super::uuid4(server) {
        return Err(ClickHouseIdentity);
    }
    if result_overflow != "throw" || timeout_overflow != "throw" {
        return Err(ClickHousePermissions);
    }
    if no_filters != "1" {
        return Err(ClickHouseRowPolicy);
    }
    Ok(server)
}

fn policy_reader_grant(grant: &str, database: &str, user: &str) -> bool {
    let Some((scope, grantee)) = grant
        .strip_prefix("GRANT SHOW ROW POLICIES ON ")
        .and_then(|text| text.split_once(" TO "))
    else {
        return false;
    };
    scope
        .strip_suffix(".*")
        .is_some_and(|name| identifier_matches(name, database))
        && identifier_matches(grantee, user)
}

fn verify_policy_catalog(rows: &[Value], database: &str) -> Result<(), PreflightError> {
    for row in rows {
        let Some([ddl]) = string_fields(row) else {
            return Err(ClickHousePermissions);
        };
        let (policy_database, table) = policy_scope(ddl).ok_or(ClickHousePermissions)?;
        if !identifier_matches(policy_database, database) {
            return Err(ClickHousePermissions);
        }
        // An unmatched permissive policy can also deny rows depending on the
        // server settings. Any policy on an owned table affects its contract.
        if table == "*"
            || TABLES
                .iter()
                .any(|layout| identifier_matches(table, layout.name))
        {
            return Err(ClickHouseRowPolicy);
        }
    }
    Ok(())
}

fn policy_scope(ddl: &str) -> Option<(&str, &str)> {
    let (_, on) = take_identifier(ddl.strip_prefix("CREATE ROW POLICY ")?)?;
    let (database, scope) = take_identifier(on.strip_prefix(" ON ")?)?;
    let scope = scope.strip_prefix('.')?;
    let (table, suffix) = if let Some(after) = scope.strip_prefix('*') {
        ("*", after)
    } else {
        take_identifier(scope)?
    };
    (suffix.is_empty() || suffix.starts_with(' ')).then_some((database, table))
}

fn take_identifier(input: &str) -> Option<(&str, &str)> {
    // The ClickHouse access AST formats names using backQuoteIfNeed.
    if let Some(quoted) = input.strip_prefix('`') {
        let mut bytes = quoted.bytes().enumerate();
        while let Some((index, byte)) = bytes.next() {
            match byte {
                b'\\' => {
                    bytes.next()?;
                }
                b'`' => return Some(input.split_at(index + 2)),
                _ => {}
            }
        }
        return None;
    }
    let length = input
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    let (name, rest) = input.split_at(length);
    super::identifier(name).then_some((name, rest))
}

fn verify_table_layouts(rows: &[Value], storage_policy: &str) -> Result<(), PreflightError> {
    let mut names = BTreeSet::new();
    for row in rows {
        let Some(
            [
                name,
                "MergeTree",
                policy,
                sorting,
                primary,
                partition,
                partition_matches,
                ddl,
            ],
        ) = string_fields(row)
        else {
            return Err(ClickHouseSchema);
        };
        let table = TABLES
            .iter()
            .find(|table| table.name == name)
            .ok_or(ClickHouseSchema)?;
        let expected_partition = match table.partition_time_column {
            Some(_) => !partition.is_empty() && partition_matches == "1",
            None => partition.is_empty() && partition_matches == "0",
        };
        if policy != storage_policy
            || sorting != table.order_by
            || primary != table.order_by
            || !expected_partition
            || !permitted_table_ddl(ddl)
            || !names.insert(name)
        {
            return Err(ClickHouseSchema);
        }
    }
    if names.len() != TABLES.len() {
        return Err(ClickHouseSchema);
    }
    Ok(())
}

fn permitted_table_ddl(ddl: &str) -> bool {
    // The input is the server-formatted CREATE AST. Its ordering expression
    // list omits direction, and TTL can occur in either table or column DDL.
    if !ddl.starts_with("CREATE TABLE ") {
        return false;
    }
    let mut bytes = ddl.bytes().enumerate().peekable();
    while let Some((start, byte)) = bytes.next() {
        if matches!(byte, b'\'' | b'"' | b'`') {
            let mut closed = false;
            while let Some((_, quoted)) = bytes.next() {
                if quoted == b'\\' {
                    bytes.next();
                } else if quoted == byte && bytes.next_if(|(_, next)| *next == byte).is_none() {
                    closed = true;
                    break;
                }
            }
            if !closed {
                return false;
            }
        } else if byte.is_ascii_alphanumeric() || byte == b'_' {
            let mut end = start + 1;
            while bytes
                .next_if(|(_, next)| next.is_ascii_alphanumeric() || *next == b'_')
                .is_some()
            {
                end += 1;
            }
            if matches!(&ddl.as_bytes()[start..end], b"TTL" | b"DESC") {
                return false;
            }
        }
    }
    true
}

fn string_fields<const N: usize>(row: &Value) -> Option<[&str; N]> {
    let values: &[Value; N] = row.as_array()?.as_slice().try_into().ok()?;
    let mut fields = [""; N];
    for (field, value) in fields.iter_mut().zip(values) {
        *field = value.as_str()?;
    }
    Some(fields)
}

fn permitted_grant(grant: &str, expected_grantee: &str, settings: &ClickHouseSettings) -> bool {
    let Some((rights, grantee)) = grant
        .strip_prefix("GRANT ")
        .and_then(|text| text.split_once(" TO "))
    else {
        return false;
    };
    // SHOW GRANTS uses ClickHouse's backquoted representation where needed.
    // Requiring the complete grantee also excludes all WITH OPTION suffixes.
    if !identifier_matches(grantee, expected_grantee) {
        return false;
    }
    if rights == "USAGE ON *.*" {
        return true;
    }
    if let Some((database, table)) = rights
        .strip_prefix("SELECT ON ")
        .and_then(|scope| scope.split_once('.'))
    {
        return (identifier_matches(database, &settings.database)
            && TABLES
                .iter()
                .any(|layout| identifier_matches(table, layout.name)))
            || (identifier_matches(database, "system")
                && METADATA_TABLES
                    .iter()
                    .any(|name| identifier_matches(table, name)));
    }
    rights.split(", ").all(|role| {
        settings
            .roles
            .iter()
            .any(|name| identifier_matches(role, name))
    })
}

fn identifier_matches(actual: &str, expected: &str) -> bool {
    (super::identifier(expected) && actual == expected)
        || actual
            .strip_prefix('`')
            .and_then(|name| name.strip_suffix('`'))
            .is_some_and(|quoted| {
                let escaped = expected.replace('\\', "\\\\").replace('`', "\\`");
                quoted == escaped
            })
}
