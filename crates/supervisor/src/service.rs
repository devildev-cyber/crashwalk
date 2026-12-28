//! Running the service under test: in its own process group, with a time limit, and killable.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::process::Command;

use crate::process::{kill_group, MARKER};
use crate::run_dir::RunDir;

/// Only the end of the output is kept.
const OUTPUT_KEPT: u64 = 8 * 1024;

/// How to start the service. The environment is exactly `env`; nothing is inherited.
#[derive(Clone, Debug)]
pub struct ServiceCommand {
    pub program: String,
    pub args: Vec<String>,
    pub folder: PathBuf,
    pub env: Vec<(String, String)>,
    pub time_limit: Duration,
}

/// How a delivery ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Killed by a signal that Crashwalk did not send.
    Signal(i32),
    /// Killed as planned.
    Fault,
    /// Killed because it ran longer than allowed.
    TimeLimit,
}

#[derive(Clone, Debug)]
pub struct ServiceEnd {
    pub exit: Exit,
    /// The end of what the service printed, both streams together.
    pub output: String,
}

/// Kills the group when a delivery is abandoned.
struct Group(i32);

impl Drop for Group {
    fn drop(&mut self) {
        kill_group(self.0);
    }
}

impl ServiceCommand {
    /// Run the service until it ends, `kill` resolves, or the time is up. When this returns, the whole
    /// process group is dead.
    pub async fn run(&self, run: &RunDir, kill: impl Future<Output = ()>) -> io::Result<ServiceEnd> {
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        // A file and not a pipe: a process that outlives the service cannot keep a file "open" for us.
        let path = run.path().join(format!("output-{}", NUMBER.fetch_add(1, Ordering::Relaxed)));
        let output = OpenOptions::new().create_new(true).append(true).open(&path)?;
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .current_dir(&self.folder)
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .env(MARKER, run.id())
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = Group(child.id().and_then(|id| i32::try_from(id).ok()).unwrap_or(0));
        let planned = tokio::select! {
            // A process that ended by itself just before the kill still counts as killed: the step took
            // effect and its reply was withheld.
            biased;
            () = kill => Some(Exit::Fault),
            _ = child.wait() => None,
            () = tokio::time::sleep(self.time_limit) => Some(Exit::TimeLimit),
        };
        // Also after a normal end: background processes must not live on into the next delivery.
        drop(group);
        let status = child.wait().await?;
        let exit = planned.unwrap_or_else(|| match (status.code(), status.signal()) {
            (Some(code), _) => Exit::Code(code),
            (None, signal) => Exit::Signal(signal.unwrap_or(0)),
        });
        let output = tail(&path);
        let _ = fs::remove_file(&path);
        Ok(ServiceEnd { exit, output })
    }
}

fn tail(path: &Path) -> String {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(OUTPUT_KEPT)))?;
        let mut bytes = Vec::new();
        file.take(OUTPUT_KEPT).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{is_alive, of_run};
    use std::future::pending;

    fn shell(script: &str, limit: Duration) -> ServiceCommand {
        ServiceCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            folder: "/".into(),
            env: vec![("PATH".into(), "/usr/bin:/bin".into()), ("A".into(), "b".into())],
            time_limit: limit,
        }
    }

    fn run_dir(name: &str) -> (RunDir, PathBuf) {
        let base = std::env::temp_dir().join(format!("crashwalk-test-{name}-{}", std::process::id()));
        (RunDir::create_in(&base).unwrap().0, base)
    }

    #[tokio::test]
    async fn the_service_sees_only_its_own_environment() {
        let (run, base) = run_dir("env");
        let end =
            shell("env | sort; echo oops >&2; exit 3", Duration::from_secs(10)).run(&run, pending()).await.unwrap();
        assert_eq!(end.exit, Exit::Code(3));
        let names: Vec<&str> = end.output.lines().filter_map(|l| l.split('=').next()).collect();
        assert_eq!(names, ["A", "CRASHWALK_RUN", "PATH", "PWD", "oops"]);
        run.close().unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn nothing_of_the_group_survives() {
        let (run, base) = run_dir("group");
        let long = Duration::from_secs(10);
        for (script, limit, kill_after, expected) in [
            ("sleep 60 & echo $!", long, None, Exit::Code(0)),
            ("sleep 60 & echo $!; sleep 60", Duration::from_millis(300), None, Exit::TimeLimit),
            ("sleep 60 & echo $!; sleep 60", long, Some(Duration::from_millis(300)), Exit::Fault),
        ] {
            let kill = async {
                match kill_after {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => pending().await,
                }
            };
            let end = shell(script, limit).run(&run, kill).await.unwrap();
            assert_eq!(end.exit, expected);
            let background: i32 = end.output.trim().parse().unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!is_alive(background), "{script}");
        }
        run.close().unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn an_abandoned_or_escaped_process_is_ended_with_the_run() {
        let (run, base) = run_dir("escape");
        let end = shell("setsid sleep 60 >/dev/null 2>&1 & sleep 0.3", Duration::from_secs(5))
            .run(&run, pending())
            .await
            .unwrap();
        assert_eq!(end.exit, Exit::Code(0));
        let command = shell("sleep 60", Duration::from_secs(60));
        let abandoned = tokio::time::timeout(Duration::from_millis(200), command.run(&run, pending()));
        assert!(abandoned.await.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let left = of_run(run.id(), run.path());
        assert_eq!(left.len(), 1, "only the process with its own session is left: {left:?}");
        run.close().unwrap();
        assert!(!is_alive(left[0]));
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn only_the_end_of_a_long_output_is_kept() {
        let (run, base) = run_dir("tail");
        let end = shell("seq 1 100000", Duration::from_secs(10)).run(&run, pending()).await.unwrap();
        assert!(end.output.len() as u64 <= OUTPUT_KEPT && end.output.ends_with("\n100000\n"));
        run.close().unwrap();
        fs::remove_dir_all(base).unwrap();
    }
}
