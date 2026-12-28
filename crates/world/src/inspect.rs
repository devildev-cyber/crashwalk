//! Looking at the database of a scenario: what it contains, and whether the invariants hold.

use std::time::Duration;

use crashwalk_proxy::wire::shorten;
use crashwalk_proxy::ApiEffect;
use serde::{Deserialize, Serialize};
use tokio_postgres::{Client, SimpleQueryMessage};

use crate::cluster::{sql_error, Database, WorldError};

const TABLES_SHOWN: i64 = 30;
const ROWS_SHOWN: usize = 50;
const VALUE_SHOWN: usize = 200;
const EVIDENCE_SHOWN: usize = 10;

/// Rows as text, as PostgreSQL writes them. `None` is NULL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    /// There are more rows than are shown.
    pub cut: bool,
}

/// The tables of the service at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub tables: Vec<Table>,
}

/// A query that must return no rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invariant {
    pub name: String,
    pub sql: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenInvariant {
    pub name: String,
    /// The rows that should not exist.
    pub evidence: Table,
}

impl Database<'_> {
    pub async fn snapshot(&self) -> Result<Snapshot, WorldError> {
        let client = self.connect().await?;
        let doing = "reading the tables";
        // Quoted by the server. Ordering by the key keeps a row in its place between snapshots.
        let tables = client
            .query(
                "SELECT CASE n.nspname WHEN 'public' THEN c.relname ELSE n.nspname || '.' || c.relname END,
                        format('%I.%I', n.nspname, c.relname),
                        coalesce((SELECT string_agg(format('t.%I', a.attname), ', ' ORDER BY k.place)
                                  FROM pg_index i, unnest(i.indkey) WITH ORDINALITY AS k(column_number, place), pg_attribute a
                                  WHERE i.indrelid = c.oid AND i.indisprimary AND a.attrelid = c.oid
                                    AND a.attnum = k.column_number), 't::text')
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition AND c.relpersistence <> 't'
                   AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast', 'crashwalk')
                 ORDER BY n.nspname, c.relname LIMIT $1",
                &[&TABLES_SHOWN],
            )
            .await
            .map_err(sql_error(doing))?;
        let mut snapshot = Snapshot::default();
        for table in tables {
            let (name, from, order): (String, String, String) = (table.get(0), table.get(1), table.get(2));
            let sql = format!("SELECT * FROM {from} t ORDER BY {order} LIMIT {}", ROWS_SHOWN + 1);
            snapshot.tables.push(select(&client, name, &sql, ROWS_SHOWN).await.map_err(sql_error(doing))?);
        }
        Ok(snapshot)
    }

    /// Check the invariants. The queries can also read `crashwalk.api_effects`.
    pub async fn check(
        &self,
        invariants: &[Invariant],
        effects: &[ApiEffect],
        limit: Duration,
    ) -> Result<Vec<BrokenInvariant>, WorldError> {
        let client = self.connect().await?;
        let doing = "preparing the checks";
        client
            .batch_execute(
                "CREATE SCHEMA crashwalk;
                 CREATE TABLE crashwalk.api_effects (
                     number int PRIMARY KEY, api text NOT NULL, method text NOT NULL, path text NOT NULL,
                     key text, body jsonb, raw_body text NOT NULL, delivery int NOT NULL)",
            )
            .await
            .map_err(sql_error(doing))?;
        for (number, effect) in (1_i32..).zip(effects) {
            // PostgreSQL text cannot contain a zero byte, and jsonb cannot contain it even when escaped.
            let raw = effect.body.replace('\0', "\u{fffd}");
            let json = serde_json::from_str::<serde::de::IgnoredAny>(&raw).is_ok() && !raw.contains("\\u0000");
            let delivery = i32::try_from(effect.delivery).unwrap_or(i32::MAX);
            let body = json.then_some(raw.as_str());
            client
                .execute(
                    "INSERT INTO crashwalk.api_effects VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7, $8)",
                    &[&number, &effect.api, &effect.method, &effect.path, &effect.key, &body, &raw, &delivery],
                )
                .await
                .map_err(sql_error(doing))?;
        }
        let mut broken = Vec::new();
        for invariant in invariants {
            let doing = || format!("the invariant '{}'", invariant.name);
            let begin = format!("BEGIN READ ONLY; SET LOCAL statement_timeout = {}", limit.as_millis());
            client.batch_execute(&begin).await.map_err(sql_error(doing()))?;
            let evidence = select(&client, String::new(), &invariant.sql, EVIDENCE_SHOWN).await;
            let evidence = evidence.map_err(sql_error(doing()))?;
            client.batch_execute("ROLLBACK").await.map_err(sql_error(doing()))?;
            if !evidence.rows.is_empty() {
                broken.push(BrokenInvariant { name: invariant.name.clone(), evidence });
            }
        }
        Ok(broken)
    }
}

/// Run a query and keep the first rows as text.
async fn select(client: &Client, name: String, sql: &str, keep: usize) -> Result<Table, tokio_postgres::Error> {
    let mut table = Table { name, ..Table::default() };
    for message in client.simple_query(sql).await? {
        match message {
            SimpleQueryMessage::RowDescription(columns) => {
                table.columns = columns.iter().map(|column| column.name().to_owned()).collect();
            }
            SimpleQueryMessage::Row(_) if table.rows.len() == keep => table.cut = true,
            SimpleQueryMessage::Row(row) => {
                let values = (0..row.len()).map(|at| row.get(at).map(|value| shorten(value, VALUE_SHOWN)));
                table.rows.push(values.collect());
            }
            // Command tags. The type can grow, so this arm cannot name the rest.
            _ => {}
        }
    }
    Ok(table)
}
