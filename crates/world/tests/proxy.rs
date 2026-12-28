//! The proxy against a real server. Without faults, nobody can tell that it is there.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use bytes::Bytes;
use crashwalk_proxy::gate::{Fault, FaultKind, Gate, Problem, Reply};
use crashwalk_proxy::identity::{hash, sql_content, StepId};
use crashwalk_proxy::ProxyHandle;
use crashwalk_supervisor::RunDir;
use crashwalk_world::{Binaries, Cluster, Database};
use futures_util::{pin_mut, SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_postgres::{AsyncMessage, Client, NoTls};

struct World {
    run: RunDir,
    cluster: Cluster,
}

impl World {
    async fn new() -> World {
        let (run, _) = RunDir::create().unwrap();
        let cluster = Cluster::start(&run, &Binaries::find().unwrap()).await.unwrap();
        let setup = run.path().join("setup.sql");
        std::fs::write(&setup, "CREATE TABLE t (id int PRIMARY KEY, note text);").unwrap();
        cluster.set_up(&[setup]).await.unwrap();
        World { run, cluster }
    }

    async fn end(self) {
        drop(self.cluster);
        self.run.close().unwrap();
    }
}

async fn proxied(database: &Database<'_>, fault: Option<Fault>) -> (Gate, ProxyHandle) {
    let gate = Gate::new(fault);
    let proxy = database.proxy().start(gate.clone()).await.unwrap();
    (gate, proxy)
}

/// Connect and collect the notices and notifications, which arrive beside the results.
async fn connect(config: &str) -> (Client, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let (client, mut connection) = tokio_postgres::connect(config, NoTls).await.unwrap();
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            let text = match message {
                AsyncMessage::Notice(notice) => format!("notice {}", notice.message()),
                AsyncMessage::Notification(n) => format!("notification {} {}", n.channel(), n.payload()),
                _ => continue,
            };
            let _ = send.send(text);
        }
    });
    (client, receive)
}

fn tcp(proxy: &ProxyHandle, database: &Database<'_>) -> String {
    format!("host=127.0.0.1 port={} user=postgres dbname={}", proxy.port(), database.name())
}

fn socket(database: &Database<'_>) -> String {
    let folder = database.proxy().socket.parent().unwrap().display().to_string();
    format!("host={folder} port=1 user=postgres dbname={}", database.name())
}

fn step(sql: &str) -> StepId {
    StepId { content: hash(&format!("sql {}", sql_content(sql))), occurrence: 1 }
}

/// Use most of the protocol, and write down everything that comes back.
async fn conversation(config: &str) -> String {
    let (client, mut beside) = connect(config).await;
    let mut log = String::new();
    let show = |log: &mut String, name: &str, result: Result<String, tokio_postgres::Error>| {
        let text = match result {
            Ok(text) => text,
            Err(error) => format!("{:?}", error.as_db_error()),
        };
        writeln!(log, "{name}: {text}").unwrap();
    };

    let several = client.simple_query("SELECT 1 AS a; INSERT INTO t VALUES (1, 'x'), (2, NULL); SELECT * FROM t").await;
    show(&mut log, "simple", several.map(|messages| format!("{messages:?}")));
    show(&mut log, "empty", client.simple_query(" ; -- nothing").await.map(|m| format!("{}", m.len())));
    show(
        &mut log,
        "simple error",
        client.simple_query("SELECT 1; SELECT nothing; SELECT 2").await.map(|_| String::new()),
    );

    let statement = client.prepare("SELECT id, note FROM t WHERE id >= $1 ORDER BY id").await.unwrap();
    for from in [1, 2, 9] {
        let rows = client.query(&statement, &[&from]).await;
        show(&mut log, "prepared", rows.map(|rows| format!("{rows:?}")));
    }
    let duplicate = client.execute("INSERT INTO t VALUES ($1, $2)", &[&1, &"again"]).await;
    show(&mut log, "extended error", duplicate.map(|n| n.to_string()));
    show(&mut log, "after an error", client.query_one("SELECT 5", &[]).await.map(|r| r.get::<_, i32>(0).to_string()));

    // Three requests on the way at the same time, the middle one failing.
    let (a, b, c) = tokio::join!(
        client.query("SELECT count(*) FROM t", &[]),
        client.query("SELECT 1 / (count(*) - 2) FROM t", &[]),
        client.query("SELECT max(id) FROM t", &[]),
    );
    for result in [a, b, c] {
        show(&mut log, "pipelined", result.map(|rows| format!("{rows:?}")));
    }

    let sink = client.copy_in("COPY t FROM STDIN").await.unwrap();
    pin_mut!(sink);
    for id in 10..2010 {
        sink.send(Bytes::from(format!("{id}\tline {id}\n"))).await.unwrap();
    }
    show(&mut log, "copy in", sink.finish().await.map(|n| n.to_string()));
    let sink = client.copy_in("COPY t FROM STDIN").await.unwrap();
    pin_mut!(sink);
    sink.send(Bytes::from("not a number\tx\n")).await.unwrap();
    show(&mut log, "failed copy in", sink.finish().await.map(|n| n.to_string()));
    let out = client.copy_out("COPY (SELECT * FROM t ORDER BY id) TO STDOUT").await.unwrap();
    let bytes: Vec<Bytes> = out.map(|chunk| chunk.unwrap()).collect().await;
    let bytes = bytes.concat();
    writeln!(log, "copy out: {} bytes, hash {}", bytes.len(), hash(&String::from_utf8(bytes).unwrap())).unwrap();

    // Large in both directions at once.
    let large = "é".repeat(3_000_000);
    let echoed = client.query_one("SELECT $1::text", &[&large]).await;
    show(&mut log, "large", echoed.map(|row| (row.get::<_, String>(0) == large).to_string()));

    client
        .batch_execute("BEGIN; DO $$ BEGIN RAISE NOTICE 'hello'; END $$; LISTEN c; NOTIFY c, 'news'; COMMIT")
        .await
        .unwrap();
    client.batch_execute("SET application_name = 'other'").await.unwrap();
    for _ in 0..2 {
        writeln!(log, "beside: {}", beside.recv().await.unwrap()).unwrap();
    }

    let cancel = client.cancel_token();
    let start = Instant::now();
    let (slept, ()) = tokio::join!(client.simple_query("SELECT pg_sleep(30)"), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel_query(NoTls).await.unwrap();
    });
    show(&mut log, "cancelled", slept.map(|_| "slept".into()));
    assert!(start.elapsed() < Duration::from_secs(10));
    show(&mut log, "at the end", client.query_one("SELECT 6", &[]).await.map(|r| r.get::<_, i32>(0).to_string()));
    log
}

#[tokio::test(flavor = "multi_thread")]
async fn a_driver_cannot_tell_the_proxy_from_the_server() {
    let world = World::new().await;
    let (one, two) = (world.cluster.fresh_database().await.unwrap(), world.cluster.fresh_database().await.unwrap());
    let direct = conversation(&socket(&one)).await;
    let (gate, proxy) = proxied(&two, None).await;
    let through = conversation(&tcp(&proxy, &two)).await;
    assert_eq!(direct, through);
    for part in ["E57014", "copy in: 2000", "large: true", "notice hello", "notification c news"] {
        assert!(direct.contains(part), "{part} is missing in:\n{direct}");
    }
    assert_eq!(one.snapshot().await.unwrap(), two.snapshot().await.unwrap());
    let record = gate.record();
    assert_eq!(record.problems, []);
    assert!(record.steps.iter().all(|step| step.reply == Reply::Delivered), "{:#?}", record.steps);
    let copies = record.steps.iter().filter(|step| step.text == "COPY t FROM STDIN").count();
    assert_eq!(copies, 2, "a COPY is one step, however many messages it takes");
    assert!(record.steps.iter().all(|step| !step.text.contains("nothing") || step.failed), "an empty query is no step");
    drop(proxy);
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn psql_cannot_tell_the_proxy_from_the_server() {
    let world = World::new().await;
    let psql = Binaries::find().unwrap().program("psql");
    if !psql.is_file() {
        // Some minimal installations contain only the server.
        eprintln!("not checked: there is no {}", psql.display());
        return world.end().await;
    }
    let script = "\\set ON_ERROR_STOP off\n\\conninfo\nCREATE TABLE p (a int, b text);\n\\copy p FROM STDIN\n1\tone\n2\ttwo\n\\.\n\
                  SELECT * FROM p ORDER BY a;\nBEGIN;\nDELETE FROM p;\nSELECT 1/0;\nSELECT 1;\nCOMMIT;\n\\copy p TO STDOUT\n\
                  \\d p\nSELECT $1::int + $2::int \\bind 3 4 \\g\nSELECT pg_backend_pid() > 0;\n";
    let run = |host: String, port: u16, database: String| {
        let psql = psql.clone();
        async move {
            let mut child = tokio::process::Command::new(psql)
                .args(["-X", "-a", "-U", "postgres", "-h", &host, "-p", &port.to_string(), "-d", &database])
                .env("PGSSLMODE", "prefer")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(script.as_bytes()).await.unwrap();
            let output = child.wait_with_output().await.unwrap();
            let all = [output.stdout, output.stderr].map(|bytes| String::from_utf8(bytes).unwrap()).concat();
            // The only line that names the connection.
            all.lines().filter(|line| !line.starts_with("You are connected")).collect::<Vec<_>>().join("\n")
        }
    };
    let (one, two) = (world.cluster.fresh_database().await.unwrap(), world.cluster.fresh_database().await.unwrap());
    let folder: PathBuf = one.proxy().socket.parent().unwrap().into();
    let direct = run(folder.display().to_string(), 1, one.name().into()).await;
    let (gate, proxy) = proxied(&two, None).await;
    let through = run("127.0.0.1".into(), proxy.port(), two.name().into()).await;
    assert_eq!(direct, through);
    assert!(direct.contains("division by zero") && direct.contains("2\ttwo"), "{direct}");
    let record = gate.record();
    assert_eq!(record.problems, []);
    let deleted = record.steps.iter().find(|step| step.text.starts_with("DELETE")).unwrap();
    assert!(deleted.rolled_back, "COMMIT after an error rolls back");
    drop(proxy);
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_reply_keeps_the_effect_and_stops_what_follows() {
    let world = World::new().await;
    let sql = "INSERT INTO t VALUES (2, 'second')";
    for kind in [FaultKind::LoseReply, FaultKind::Kill] {
        let database = world.cluster.fresh_database().await.unwrap();
        let (gate, proxy) = proxied(&database, Some(Fault { kind, step: step(sql) })).await;
        let (client, _beside) = connect(&tcp(&proxy, &database)).await;
        let killed = async {
            if kind == FaultKind::Kill {
                gate.kill_requested().await;
                // The connection stays open and silent until the process is dead.
                tokio::time::sleep(Duration::from_millis(100)).await;
                gate.set_dead();
            }
        };
        let start = Instant::now();
        let (first, second, third, ()) = tokio::join!(
            client.simple_query("INSERT INTO t VALUES (1, 'first')"),
            client.simple_query("INSERT INTO t VALUES (2, 'second');"),
            client.simple_query("UPDATE t SET note = 'must not happen'"),
            killed,
        );
        assert!(kind == FaultKind::LoseReply || start.elapsed() >= Duration::from_millis(100));
        // Both have the same content, so the first one got the fault.
        assert!(first.is_err() && second.is_err() && third.is_err());
        database.wait_until_unused(Duration::from_secs(5)).await.unwrap();
        let rows = &database.snapshot().await.unwrap().tables[0].rows;
        assert_eq!(rows, &[[Some("1".into()), Some("first".into())]], "{kind}");
        let record = gate.record();
        assert!(record.fired);
        assert_eq!(record.steps.len(), 1);
        let expected = if kind == FaultKind::Kill { Reply::Killed } else { Reply::Lost };
        assert_eq!(record.steps[0].reply, expected);
        drop(proxy);
        database.remove().await.unwrap();
    }
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replies_before_the_fault_arrive_and_open_work_is_rolled_back() {
    let world = World::new().await;
    let database = world.cluster.fresh_database().await.unwrap();
    let fault = Fault { kind: FaultKind::LoseReply, step: step("DELETE FROM t") };
    let (gate, proxy) = proxied(&database, Some(fault)).await;
    let (client, _beside) = connect(&tcp(&proxy, &database)).await;
    let (begin, insert, delete) = tokio::join!(
        client.simple_query("BEGIN"),
        client.simple_query("INSERT INTO t VALUES (1, 'x')"),
        client.simple_query("DELETE FROM t"),
    );
    assert!(begin.is_ok() && insert.is_ok() && delete.is_err());
    database.wait_until_unused(Duration::from_secs(5)).await.unwrap();
    assert_eq!(database.snapshot().await.unwrap().tables[0].rows.len(), 0);
    proxy.finish(Duration::from_secs(1)).await;
    let steps = gate.record().steps;
    let seen: Vec<_> = steps.iter().map(|s| (s.reply, s.rolled_back)).collect();
    assert_eq!(seen, [(Reply::Delivered, true), (Reply::Delivered, true), (Reply::Lost, true)]);
    world.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_takes_effect_before_its_reply_is_lost() {
    let world = World::new().await;
    let fault = Fault { kind: FaultKind::LoseReply, step: step("COPY t FROM STDIN") };

    // In a simple query, sent by psql.
    let database = world.cluster.fresh_database().await.unwrap();
    let (gate, proxy) = proxied(&database, Some(fault)).await;
    let mut child = tokio::process::Command::new(Binaries::find().unwrap().program("psql"))
        .args(["-X", "-U", "postgres", "-h", "127.0.0.1", "-p", &proxy.port().to_string(), "-d", database.name()])
        .args(["-c", "COPY t FROM STDIN"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"1\ta\n2\tb\n").await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await.unwrap().unwrap();
    assert!(!output.status.success());
    database.wait_until_unused(Duration::from_secs(5)).await.unwrap();
    assert_eq!(database.snapshot().await.unwrap().tables[0].rows.len(), 2);
    assert_eq!(gate.record().steps[0].result.as_deref(), Some("COPY 2"));

    // With the extended protocol, where the first Sync does not count.
    let database = world.cluster.fresh_database().await.unwrap();
    let (gate, proxy) = proxied(&database, Some(fault)).await;
    let (client, _beside) = connect(&tcp(&proxy, &database)).await;
    let sink = client.copy_in("COPY t FROM STDIN").await;
    let finished = match sink {
        Ok(sink) => {
            pin_mut!(sink);
            sink.send(Bytes::from("3\tc\n")).await.unwrap();
            sink.finish().await.map(|_| ())
        }
        Err(error) => Err(error),
    };
    assert!(finished.is_err());
    database.wait_until_unused(Duration::from_secs(5)).await.unwrap();
    assert_eq!(database.snapshot().await.unwrap().tables[0].rows.len(), 1);
    assert!(gate.record().fired);
    world.end().await;
}

/// A startup message with these parameters.
fn startup(parameters: &[(&str, &str)]) -> Vec<u8> {
    let mut body = 196_608_u32.to_be_bytes().to_vec();
    for (name, value) in parameters {
        for part in [name, value] {
            body.extend_from_slice(part.as_bytes());
            body.push(0);
        }
    }
    body.push(0);
    let mut out = (body.len() as u32 + 4).to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn encryption_is_declined_and_the_impossible_is_refused_by_name() {
    let world = World::new().await;
    let database = world.cluster.fresh_database().await.unwrap();

    let (gate, proxy) = proxied(&database, None).await;
    let mut stream = TcpStream::connect(("127.0.0.1", proxy.port())).await.unwrap();
    for request in [80_877_104_u32, 80_877_103] {
        stream.write_all(&[8_u32.to_be_bytes(), request.to_be_bytes()].concat()).await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), b'N');
    }
    stream.write_all(&startup(&[("user", "postgres"), ("database", database.name())])).await.unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), b'R');
    drop(stream);
    assert_eq!(gate.record().problems, []);
    drop(proxy);

    for (hello, expected) in [
        (startup(&[("user", "postgres")]), "asked for the database 'postgres'"),
        (startup(&[("user", "postgres"), ("database", database.name()), ("replication", "database")]), "replication"),
        (vec![0x16, 3, 1, 0, 200, 1], "TLS handshake"),
        (b"GET / HTTP/1.1\r\n\r\n".to_vec(), "length"),
    ] {
        let (gate, proxy) = proxied(&database, None).await;
        let mut stream = TcpStream::connect(("127.0.0.1", proxy.port())).await.unwrap();
        stream.write_all(&hello).await.unwrap();
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply).await;
        let shown = String::from_utf8_lossy(&reply);
        assert!(shown.contains(expected), "{expected}: {shown}");
        assert!(matches!(&gate.record().problems[..], [Problem::Unsupported(text)] if text.contains(expected)));
        drop(proxy);
    }
    world.end().await;
}
