//! A PostgreSQL server of our own.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crashwalk_proxy::PostgresProxy;
use crashwalk_supervisor::process::MARKER;
use crashwalk_supervisor::RunDir;
use tokio::process::{Child, Command};
use tokio_postgres::{Client, NoTls};

use crate::binaries::{Binaries, BinariesError};

/// The first version with `client_connection_check_interval`, which notices a dead client while a
/// query is running.
const OLDEST_VERSION: i32 = 140_000;
const PORT: u16 = 5432;
/// Every scenario's database is a copy of this one.
const TEMPLATE: &str = "crashwalk_template";
/// Marks our own sessions, so that they are not taken for the service's.
const OUR_NAME: &str = "crashwalk";

#[derive(Debug, thiserror::Error)]
pub enum WorldError {
    #[error(transparent)]
    Binaries(#[from] BinariesError),
    #[error("PostgreSQL does not run as root; run crashwalk as an ordinary user")]
    Root,
    #[error("cannot run {0}: {1}")]
    Program(PathBuf, io::Error),
    #[error("PostgreSQL did not start:\n{0}")]
    NotStarted(String),
    #[error("the path of the database socket is too long ({0}); set TMPDIR to a shorter folder")]
    SocketPath(PathBuf),
    #[error("PostgreSQL {0} is too old; version 14 or newer is needed")]
    TooOld(String),
    #[error("cannot read {0}: {1}")]
    File(PathBuf, io::Error),
    #[error("{0} failed: {1}")]
    Sql(String, String),
    #[error("{count} database sessions of the last delivery were still open after {seconds} seconds")]
    SessionsLeft { count: i64, seconds: u64 },
}

/// Turns a database error into one that says what was being done.
pub(crate) fn sql_error(doing: impl Into<String>) -> impl FnOnce(tokio_postgres::Error) -> WorldError {
    move |error| {
        let text = match error.as_db_error() {
            Some(db) => {
                let mut text = format!("{} (SQLSTATE {})", db.message(), db.code().code());
                for (name, part) in [("detail", db.detail()), ("hint", db.hint())] {
                    if let Some(part) = part {
                        let _ = write!(text, "\n  {name}: {part}");
                    }
                }
                text
            }
            None => error.to_string(),
        };
        WorldError::Sql(doing.into(), text)
    }
}

/// A running server. It ends with its [`RunDir`].
#[derive(Debug)]
pub struct Cluster {
    sockets: PathBuf,
    admin: Client,
    version: String,
    /// `STRATEGY` arrived in version 15.
    can_copy_files: bool,
    counter: AtomicUsize,
    _server: Child,
}

impl Cluster {
    /// Create and start a server inside the folder of the run.
    pub async fn start(run: &RunDir, binaries: &Binaries) -> Result<Cluster, WorldError> {
        if fs::metadata(run.path()).is_ok_and(|folder| std::os::unix::fs::MetadataExt::uid(&folder) == 0) {
            return Err(WorldError::Root);
        }
        let sockets = run.path().join("s");
        let socket = sockets.join(format!(".s.PGSQL.{PORT}"));
        if socket.as_os_str().len() > 107 {
            return Err(WorldError::SocketPath(socket));
        }
        fs::create_dir(&sockets).map_err(|e| WorldError::File(sockets.clone(), e))?;
        let data = run.path().join("data");

        let initdb = binaries.program("initdb");
        let made = Command::new(&initdb)
            .arg("-D")
            .arg(&data)
            .args(["-U", "postgres", "-A", "trust", "-N", "-E", "UTF8", "--locale=C"])
            .env_clear()
            .env(MARKER, run.id())
            .stdin(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| WorldError::Program(initdb.clone(), e))?;
        if !made.status.success() {
            return Err(WorldError::NotStarted(String::from_utf8_lossy(&made.stderr).trim().to_owned()));
        }

        let log_path = run.path().join("postgres.log");
        let open_log = || OpenOptions::new().create(true).append(true).open(&log_path);
        let log = || open_log().map_err(|e| WorldError::File(log_path.clone(), e));
        let postgres = binaries.program("postgres");
        // The data is thrown away, so nothing has to survive a power failure.
        let mut command = Command::new(&postgres);
        command.arg("-D").arg(&data);
        for setting in [
            "listen_addresses=".to_owned(),
            format!("unix_socket_directories={}", sockets.display()),
            "unix_socket_permissions=0700".to_owned(),
            format!("port={PORT}"),
            "fsync=off".to_owned(),
            "full_page_writes=off".to_owned(),
            "autovacuum=off".to_owned(),
            "max_connections=200".to_owned(),
            "client_connection_check_interval=100".to_owned(),
        ] {
            command.arg("-c").arg(setting);
        }
        let mut server = command
            .env_clear()
            .env(MARKER, run.id())
            .stdin(Stdio::null())
            .stdout(log()?)
            .stderr(log()?)
            .process_group(0)
            .spawn()
            .map_err(|e| WorldError::Program(postgres.clone(), e))?;

        let limit = Instant::now() + Duration::from_secs(30);
        let admin = loop {
            match connect(&sockets, "postgres").await {
                Ok(admin) => break admin,
                Err(error) => {
                    let ended = server.try_wait().ok().flatten().is_some();
                    if ended || Instant::now() > limit {
                        let log = fs::read_to_string(&log_path).unwrap_or_default();
                        return Err(WorldError::NotStarted(format!("{}\n{error}", log.trim())));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let asking = "asking for the version";
        let row = admin
            .query_one("SELECT current_setting('server_version_num')::int, current_setting('server_version')", &[])
            .await
            .map_err(sql_error(asking))?;
        let (number, version): (i32, String) = (row.get(0), row.get(1));
        if number < OLDEST_VERSION {
            return Err(WorldError::TooOld(version));
        }
        Ok(Cluster {
            sockets,
            admin,
            version,
            can_copy_files: number >= 150_000,
            counter: AtomicUsize::new(1),
            _server: server,
        })
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Prepare the starting data. Call this once, before [`Cluster::fresh_database`].
    pub async fn set_up(&self, files: &[PathBuf]) -> Result<(), WorldError> {
        let doing = "creating the starting database";
        self.admin.batch_execute(&format!("CREATE DATABASE {TEMPLATE}")).await.map_err(sql_error(doing))?;
        let client = connect(&self.sockets, TEMPLATE).await.map_err(sql_error(doing))?;
        for file in files {
            let sql = fs::read_to_string(file).map_err(|e| WorldError::File(file.clone(), e))?;
            client.batch_execute(&sql).await.map_err(sql_error(format!("the setup file {}", file.display())))?;
        }
        let taken = client
            .query_one("SELECT count(*) FROM pg_namespace WHERE nspname = 'crashwalk'", &[])
            .await
            .map_err(sql_error(doing))?;
        if taken.get::<_, i64>(0) > 0 {
            let message = "the setup files create a schema named 'crashwalk', which is reserved for the checks";
            return Err(WorldError::Sql("the setup".into(), message.into()));
        }
        drop(client);
        // A database with open sessions cannot be copied.
        self.wait_for_sessions(TEMPLATE, true, Duration::from_secs(5)).await
    }

    /// A new copy of the starting data.
    pub async fn fresh_database(&self) -> Result<Database<'_>, WorldError> {
        let name = format!("run_{}", self.counter.fetch_add(1, Ordering::Relaxed));
        let strategy = if self.can_copy_files { " STRATEGY file_copy" } else { "" };
        self.admin
            .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}{strategy}"))
            .await
            .map_err(sql_error("copying the starting database"))?;
        Ok(Database { cluster: self, name })
    }

    async fn wait_for_sessions(&self, database: &str, ours_too: bool, limit: Duration) -> Result<(), WorldError> {
        let start = Instant::now();
        loop {
            let row = self
                .admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND ($2 OR application_name <> $3)",
                    &[&database, &ours_too, &OUR_NAME],
                )
                .await
                .map_err(sql_error("looking for open sessions"))?;
            let count: i64 = row.get(0);
            if count == 0 {
                return Ok(());
            }
            if start.elapsed() > limit {
                return Err(WorldError::SessionsLeft { count, seconds: limit.as_secs() });
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
}

/// The database of one scenario.
#[derive(Debug)]
pub struct Database<'a> {
    cluster: &'a Cluster,
    name: String,
}

impl Database<'_> {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The proxy that leads to this database.
    #[must_use]
    pub fn proxy(&self) -> PostgresProxy {
        PostgresProxy { socket: self.cluster.sockets.join(format!(".s.PGSQL.{PORT}")), database: self.name.clone() }
    }

    /// Wait until PostgreSQL has noticed that the service is gone, and has rolled back its work.
    pub async fn wait_until_unused(&self, limit: Duration) -> Result<(), WorldError> {
        self.cluster.wait_for_sessions(&self.name, false, limit).await
    }

    /// A connection of our own, past the proxy.
    pub(crate) async fn connect(&self) -> Result<Client, WorldError> {
        connect(&self.cluster.sockets, &self.name).await.map_err(sql_error("connecting to the scenario's database"))
    }

    pub async fn remove(self) -> Result<(), WorldError> {
        self.cluster
            .admin
            .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .await
            .map_err(sql_error("removing the scenario's database"))
    }
}

async fn connect(sockets: &Path, database: &str) -> Result<Client, tokio_postgres::Error> {
    let (client, connection) = tokio_postgres::Config::new()
        .host_path(sockets)
        .port(PORT)
        .user("postgres")
        .dbname(database)
        .application_name(OUR_NAME)
        .connect(NoTls)
        .await?;
    // Ends when the client is dropped. Errors also reach the client.
    tokio::spawn(connection);
    Ok(client)
}
