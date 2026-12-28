//! A proxy in front of PostgreSQL. Each request that waits for `ReadyForQuery` is one step.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf as ServerRead, OwnedWriteHalf as ServerWrite};
use tokio::net::{TcpStream, UnixStream};

use crate::gate::{FaultKind, Gate, Problem, Request, StepKind, Ticket};
use crate::identity::sql_content;
use crate::listener::ProxyHandle;
use crate::wire::{fatal_error, shorten, Backend, Framer, Frontend, Startup, Target, Transaction, WireError};

/// Where the proxy forwards to, and the only database a service may open there.
#[derive(Clone, Debug)]
pub struct PostgresProxy {
    /// The Unix socket of the server, which nothing but the proxy knows.
    pub socket: PathBuf,
    pub database: String,
}

impl PostgresProxy {
    pub async fn start(self, gate: Gate) -> io::Result<ProxyHandle> {
        let shared = Arc::new(self);
        ProxyHandle::start(move |client, number| {
            let (shared, gate) = (shared.clone(), gate.clone());
            async move { shared.serve(client, number, &gate).await }
        })
        .await
    }

    async fn serve(&self, mut client: TcpStream, number: usize, gate: &Gate) {
        let _ = client.set_nodelay(true);
        let mut framer = Framer::for_client();
        let opening = match self.negotiate(&mut client, &mut framer).await {
            Ok(Some(opening)) => opening,
            // The client left, or asked only to cancel a query.
            Ok(None) | Err(Refusal::Io) => return,
            Err(Refusal::Named(message)) => {
                let _ = client.write_all(&fatal_error(&message)).await;
                let _ = client.shutdown().await;
                gate.problem(Problem::Unsupported(message));
                return;
            }
        };
        let Ok(mut server) = UnixStream::connect(&self.socket).await else {
            let _ = client.write_all(&fatal_error("the test database is not running")).await;
            return;
        };
        if server.write_all(&opening).await.is_err() {
            return;
        }
        let session = Session { channel: format!("database {number}"), gate, state: Mutex::default() };
        let (mut from_client, mut to_client) = client.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        // The connection lives as long as the server's side does, or until the process is dead. Both
        // directions run at the same time, so a large request and a large reply cannot block each other.
        tokio::select! {
            () = session.server_to_client(&mut from_server, &mut to_client) => {}
            () = async {
                session.client_to_server(&mut from_client, &mut to_server, framer).await;
                std::future::pending::<()>().await;
            } => {}
            () = gate.process_dead() => {}
        }
        session.close();
        // Both sockets close here. For a lost reply this is the fault itself.
    }

    /// Handle everything before the session starts. Returns the startup message.
    async fn negotiate(&self, client: &mut TcpStream, framer: &mut Framer) -> Result<Option<bytes::Bytes>, Refusal> {
        loop {
            let Some(frame) = framer.next_frame()? else {
                let mut chunk = [0; 4096];
                match client.read(&mut chunk).await? {
                    0 => return Ok(None),
                    count => framer.push(&chunk[..count]),
                }
                continue;
            };
            match Startup::parse(&frame)? {
                // "No, but go on without encryption."
                Startup::Tls | Startup::GssEncryption => client.write_all(b"N").await?,
                Startup::Cancel => {
                    // The keys were passed through unchanged, so the server knows them. As with a
                    // direct connection, the only answer is that the connection closes.
                    let mut server = UnixStream::connect(&self.socket).await?;
                    server.write_all(&frame.bytes).await?;
                    let _ = server.read(&mut [0; 1]).await;
                    return Ok(None);
                }
                Startup::Session { parameters } => {
                    self.check(&parameters)?;
                    framer.startup_done();
                    return Ok(Some(frame.bytes));
                }
            }
        }
    }

    fn check(&self, parameters: &[(String, String)]) -> Result<(), Refusal> {
        let get = |name: &str| parameters.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());
        if let Some(value) = get("replication") {
            if !matches!(value, "false" | "off" | "no" | "0") {
                return Err(Refusal::Named("replication connections are not supported".into()));
            }
        }
        let database = get("database").or_else(|| get("user")).unwrap_or_default();
        if database != self.database {
            return Err(Refusal::Named(format!(
                "the service asked for the database '{database}', but this run provides '{}'; \
                 take the name from ${{database.url}} or ${{database.name}}",
                self.database
            )));
        }
        Ok(())
    }
}

enum Refusal {
    Io,
    Named(String),
}

impl From<io::Error> for Refusal {
    fn from(_: io::Error) -> Self {
        Refusal::Io
    }
}

impl From<WireError> for Refusal {
    fn from(error: WireError) -> Self {
        Refusal::Named(error.to_string())
    }
}

/// The messages since the last `Sync`.
#[derive(Debug, Default)]
struct Batch {
    executed: Vec<(String, Vec<Option<String>>)>,
    prepared: Vec<String>,
}

/// A request that has been forwarded and not answered with `ReadyForQuery` yet.
#[derive(Debug, Default)]
struct Pending {
    /// Missing when the request does nothing, such as an empty query.
    ticket: Option<Ticket>,
    /// It ended with `Sync`. PostgreSQL ignores that one if the request turns out to be a COPY.
    synced: bool,
    copying: bool,
    results: Vec<String>,
    failed: bool,
    /// The start of a reply that is being withheld.
    withheld: Vec<u8>,
}

#[derive(Debug, Default)]
struct SessionState {
    started: bool,
    statements: HashMap<String, String>,
    portals: HashMap<String, (String, Vec<Option<String>>)>,
    batch: Batch,
    pending: VecDeque<Pending>,
    /// Steps in the transaction that is open now.
    uncommitted: Vec<Ticket>,
}

struct Session<'a> {
    channel: String,
    gate: &'a Gate,
    state: Mutex<SessionState>,
}

/// What to do with a message from the service.
enum Forward {
    Yes,
    /// Forward it. It completes the step that gets the fault, so nothing after it may pass.
    Last,
    /// The process is being killed.
    Never,
}

impl Session<'_> {
    fn state(&self) -> MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn client_to_server(
        &self,
        client: &mut tokio::net::tcp::OwnedReadHalf,
        server: &mut ServerWrite,
        mut framer: Framer,
    ) {
        let mut chunk = vec![0; 64 * 1024];
        let mut held = false;
        loop {
            loop {
                let frame = match framer.next_frame() {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(error) => return self.stop(&error, server).await,
                };
                let message = match Frontend::parse(&frame) {
                    Ok(message) => message,
                    Err(error) => return self.stop(&error, server).await,
                };
                if held && !self.belongs_to_current(&message) {
                    // The next step must not happen. The fault ends this connection.
                    return;
                }
                let forward = self.on_client_message(message);
                match forward {
                    Forward::Never => return,
                    Forward::Yes => {}
                    Forward::Last => held = true,
                }
                if server.write_all(&frame.bytes).await.is_err() {
                    return;
                }
            }
            match client.read(&mut chunk).await {
                Ok(count) if count > 0 => framer.push(&chunk[..count]),
                // The service hung up. The server still finishes what it has received. A step with a
                // fault is left to complete.
                Ok(_) | Err(_) => {
                    if !held {
                        let _ = server.shutdown().await;
                    }
                    return;
                }
            }
        }
    }

    /// The service sent something that cannot be understood, so its steps cannot be known.
    async fn stop(&self, error: &WireError, server: &mut ServerWrite) {
        self.gate.problem(Problem::Unsupported(error.to_string()));
        let _ = server.shutdown().await;
    }

    /// Whether a message still belongs to the step that gets the fault: only the data of a COPY does.
    fn belongs_to_current(&self, message: &Frontend) -> bool {
        match message {
            Frontend::CopyData | Frontend::CopyDone | Frontend::CopyFail => true,
            Frontend::Sync => self.state().pending.back().is_some_and(|p| p.copying && p.synced),
            Frontend::Query(_)
            | Frontend::Parse { .. }
            | Frontend::Bind { .. }
            | Frontend::Execute { .. }
            | Frontend::Close { .. }
            | Frontend::Describe
            | Frontend::Flush
            | Frontend::FunctionCall { .. }
            | Frontend::Password
            | Frontend::Terminate => false,
        }
    }

    fn on_client_message(&self, message: Frontend) -> Forward {
        let mut state = self.state();
        match message {
            Frontend::Query(sql) => {
                // An empty query is how some drivers check that the connection works.
                let content = sql_content(&sql);
                let request = (!content.is_empty()).then(|| (content, sql, vec![]));
                self.begin(&mut state, request, false)
            }
            Frontend::FunctionCall { oid } => {
                let text = format!("function call {oid}");
                self.begin(&mut state, Some((text.clone(), text, vec![])), false)
            }
            Frontend::Sync => {
                let batch = std::mem::take(&mut state.batch);
                if let Some(copy) = state.pending.back_mut().filter(|p| p.copying && p.synced) {
                    copy.synced = false;
                    return Forward::Yes;
                }
                self.begin(&mut state, describe(batch), true)
            }
            Frontend::Parse { statement, sql } => {
                state.batch.prepared.push(sql.clone());
                state.statements.insert(statement, sql);
                Forward::Yes
            }
            Frontend::Bind { portal, statement, values } => {
                let sql =
                    state.statements.get(&statement).cloned().unwrap_or_else(|| format!("statement \"{statement}\""));
                state.portals.insert(portal, (sql, values));
                Forward::Yes
            }
            Frontend::Execute { portal } => {
                let executed =
                    state.portals.get(&portal).cloned().unwrap_or_else(|| (format!("portal \"{portal}\""), vec![]));
                state.batch.executed.push(executed);
                Forward::Yes
            }
            Frontend::Close { target, name } => {
                match target {
                    Target::Statement => drop(state.statements.remove(&name)),
                    Target::Portal => drop(state.portals.remove(&name)),
                }
                Forward::Yes
            }
            Frontend::Describe
            | Frontend::Flush
            | Frontend::CopyData
            | Frontend::CopyDone
            | Frontend::CopyFail
            | Frontend::Password
            | Frontend::Terminate => Forward::Yes,
        }
    }

    /// Start a step for a request that will be answered with `ReadyForQuery`.
    fn begin(
        &self,
        state: &mut SessionState,
        request: Option<(String, String, Vec<Option<String>>)>,
        synced: bool,
    ) -> Forward {
        let mut ticket = None;
        if let Some((content, text, values)) = request {
            let started = self.gate.begin(Request {
                kind: StepKind::Sql,
                channel: self.channel.clone(),
                content: format!("sql {content}"),
                text: shorten(text.trim(), 4000),
                values,
                key: None,
            });
            if started.is_none() {
                return Forward::Never;
            }
            ticket = started;
        }
        state.pending.push_back(Pending { ticket, synced, ..Pending::default() });
        if ticket.is_some_and(|t| t.fault.is_some()) {
            Forward::Last
        } else {
            Forward::Yes
        }
    }

    async fn server_to_client(&self, server: &mut ServerRead, client: &mut tokio::net::tcp::OwnedWriteHalf) {
        let mut framer = Framer::for_server();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let mut out = Vec::new();
            let mut fault = None;
            while fault.is_none() {
                match framer.next_frame() {
                    Ok(Some(frame)) => match self.on_server_message(&frame) {
                        Ok(Deliver::Yes) => out.extend_from_slice(&frame.bytes),
                        Ok(Deliver::Withhold) => {}
                        Ok(Deliver::These(bytes)) => out.extend_from_slice(&bytes),
                        Ok(Deliver::Fault(kind)) => fault = Some(kind),
                        Err(error) => return self.gate.problem(Problem::Unsupported(error.to_string())),
                    },
                    Ok(None) => break,
                    Err(error) => return self.gate.problem(Problem::Unsupported(error.to_string())),
                }
            }
            // Replies to earlier steps in the same batch of bytes do arrive.
            if !out.is_empty() && client.write_all(&out).await.is_err() && fault.is_none() {
                return;
            }
            match fault {
                None => {}
                Some(FaultKind::LoseReply) => return,
                // Keep the connection open until then, so that the process sees nothing.
                Some(FaultKind::Kill) => return self.gate.process_dead().await,
            }
            match server.read(&mut chunk).await {
                Ok(count) if count > 0 => framer.push(&chunk[..count]),
                Ok(_) | Err(_) => {
                    let _ = client.shutdown().await;
                    return;
                }
            }
        }
    }

    fn on_server_message(&self, frame: &crate::wire::Frame) -> Result<Deliver, WireError> {
        let message = Backend::parse(frame)?;
        let mut state = self.state();
        if !state.started {
            if matches!(message, Backend::ReadyForQuery(_)) {
                state.started = true;
            }
            return Ok(Deliver::Yes);
        }
        let Some(current) = state.pending.front_mut() else {
            return Ok(Deliver::Yes);
        };
        let withheld = current.ticket.and_then(|t| t.fault);
        if withheld.is_some() && current.withheld.len() < 64 * 1024 {
            current.withheld.extend_from_slice(&frame.bytes);
        }
        match message {
            Backend::CommandComplete(tag) => {
                if !tag.is_empty() {
                    current.results.push(tag);
                }
            }
            Backend::Error { code, message } => {
                current.results.push(format!("error {code}: {message}"));
                current.failed = true;
            }
            Backend::CopyIn => {
                current.copying = true;
                // This asks the service for its rows. It is not the reply yet, and without it the step
                // could never take effect.
                if withheld.is_some() {
                    return Ok(Deliver::These(std::mem::take(&mut current.withheld)));
                }
            }
            Backend::ReadyForQuery(transaction) => {
                let Some(done) = state.pending.pop_front() else {
                    return Ok(Deliver::Yes);
                };
                self.finish(&mut state, done, transaction);
                if let Some(kind) = withheld {
                    return Ok(Deliver::Fault(kind));
                }
            }
            Backend::Unsolicited | Backend::Other => {}
        }
        Ok(if withheld.is_some() { Deliver::Withhold } else { Deliver::Yes })
    }

    fn finish(&self, state: &mut SessionState, done: Pending, transaction: Transaction) {
        // Record a rollback first: once the step is finished, the process may be killed and the
        // record read.
        match transaction {
            Transaction::Open | Transaction::Failed => state.uncommitted.extend(done.ticket),
            Transaction::Idle => {
                let steps = std::mem::take(&mut state.uncommitted);
                // COMMIT also answers ROLLBACK when a statement in the transaction failed.
                if done.failed || done.results.last().is_some_and(|tag| tag == "ROLLBACK") {
                    self.gate.mark_rolled_back(&steps);
                }
            }
        }
        if let Some(ticket) = done.ticket {
            let result = (!done.results.is_empty()).then(|| summarize(&done.results));
            self.gate.finish(ticket, result, done.failed);
        }
    }

    /// The connection is over, and PostgreSQL rolls back what was not committed.
    fn close(&self) {
        let state = self.state();
        self.gate.mark_rolled_back(&state.uncommitted);
    }
}

enum Deliver {
    Yes,
    Withhold,
    /// Messages that were withheld until now.
    These(Vec<u8>),
    Fault(FaultKind),
}

/// The content, text and values of the statements before a `Sync`, or `None` if there were none.
fn describe(batch: Batch) -> Option<(String, String, Vec<Option<String>>)> {
    if batch.executed.is_empty() {
        let sql = batch.prepared.join("; ");
        let content = sql_content(&sql);
        return (!content.is_empty()).then(|| (format!("prepare {content}"), format!("prepare: {sql}"), vec![]));
    }
    // A batch often runs one statement for many rows. Show it once.
    let mut statements: Vec<(String, usize)> = Vec::new();
    let mut values = Vec::new();
    for (sql, bound) in batch.executed {
        match statements.last_mut() {
            Some((last, count)) if *last == sql => *count += 1,
            Some(_) | None => statements.push((sql, 1)),
        }
        if values.len() < 20 {
            values.extend(bound);
        }
    }
    let content: Vec<String> = statements.iter().map(|(sql, _)| sql_content(sql)).collect();
    let content = content.join("; ");
    let text: Vec<String> = statements
        .into_iter()
        .map(|(sql, count)| if count > 1 { format!("{} (×{count})", sql.trim()) } else { sql })
        .collect();
    (!content.is_empty()).then(|| (content, text.join("; "), values))
}

fn summarize(results: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = results.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if results.len() > SHOWN {
        text.push_str(&format!(" and {} more", results.len() - SHOWN));
    }
    shorten(&text, 500)
}
