//! Against a real PostgreSQL server. Set `PG_BIN` if it is not on the PATH.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::time::Duration;

use crashwalk_proxy::{ApiEffect, StepId};
use crashwalk_supervisor::RunDir;
use crashwalk_world::{Binaries, Cluster, Invariant, WorldError};

const LIMIT: Duration = Duration::from_secs(5);

fn effect(number: usize, body: &str) -> ApiEffect {
    ApiEffect {
        number,
        api: "bank".into(),
        method: "POST".into(),
        path: "/charges".into(),
        key: None,
        body: body.into(),
        delivery: 1,
        step: StepId { content: 1, occurrence: 1 },
    }
}

fn invariant(name: &str, sql: &str) -> Invariant {
    Invariant { name: name.into(), sql: sql.into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_is_fresh_inspected_and_removed() {
    let (run, _) = RunDir::create().unwrap();
    let folder = run.path().to_owned();
    let cluster = Cluster::start(&run, &Binaries::find().unwrap()).await.unwrap();
    let setup = folder.join("setup.sql");
    fs::write(
        &setup,
        "CREATE TABLE orders (id int PRIMARY KEY, note text, extra json);
         INSERT INTO orders SELECT g, NULL, '{}' FROM generate_series(60, 1, -1) g;
         CREATE SCHEMA \"Odd one\"; CREATE TABLE \"Odd one\".\"T\" (a text); INSERT INTO \"Odd one\".\"T\" VALUES ('x');",
    )
    .unwrap();
    cluster.set_up(&[setup]).await.unwrap();

    let (one, two) = (cluster.fresh_database().await.unwrap(), cluster.fresh_database().await.unwrap());
    assert_ne!(one.name(), two.name());
    let snapshot = one.snapshot().await.unwrap();
    assert_eq!(snapshot, two.snapshot().await.unwrap());
    let names: Vec<_> = snapshot.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Odd one.T", "orders"]);
    let orders = &snapshot.tables[1];
    assert_eq!(orders.columns, ["id", "note", "extra"]);
    assert_eq!((orders.rows.len(), orders.cut), (50, true));
    assert_eq!(orders.rows[0], [Some("1".into()), None, Some("{}".into())]);

    let invariants = [
        invariant("holds", "SELECT 1 WHERE false"),
        invariant(
            "sees effects",
            "SELECT body->>'order' AS \"order\", count(*) FROM crashwalk.api_effects GROUP BY 1 ORDER BY 1",
        ),
    ];
    let effects = [
        effect(1, r#"{"order":7}"#),
        effect(2, r#"{"order":7}"#),
        effect(3, "not json"),
        effect(4, r#"{"a":"\u0000"}"#),
    ];
    let broken = one.check(&invariants, &effects, LIMIT).await.unwrap();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].evidence.columns, ["order", "count"]);
    assert_eq!(broken[0].evidence.rows, [[Some("7".into()), Some("2".into())], [None, Some("2".into())]]);

    // A check can neither change data nor run forever, and its mistakes carry its name.
    for (sql, expected) in
        [("DELETE FROM orders", "read-only"), ("SELECT pg_sleep(60)", "timeout"), ("SELECT nothing", "does not exist")]
    {
        let database = cluster.fresh_database().await.unwrap();
        let error = database.check(&[invariant("bad check", sql)], &[], Duration::from_millis(100)).await.unwrap_err();
        let text = error.to_string();
        assert!(text.contains("'bad check'") && text.contains(expected), "{text}");
        database.remove().await.unwrap();
    }

    two.wait_until_unused(LIMIT).await.unwrap();
    one.remove().await.unwrap();
    two.remove().await.unwrap();
    run.close().unwrap();
    assert!(!folder.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mistake_in_the_setup_is_named() {
    let (run, _) = RunDir::create().unwrap();
    let cluster = Cluster::start(&run, &Binaries::find().unwrap()).await.unwrap();
    let setup = run.path().join("broken.sql");
    fs::write(&setup, "CREATE TABLE a (id int); SELEC 1;").unwrap();
    let error = cluster.set_up(&[setup]).await.unwrap_err();
    assert!(
        matches!(&error, WorldError::Sql(doing, text) if doing.contains("broken.sql") && text.contains("syntax error")),
        "{error}"
    );
}
