//! The program from the outside, with services written as small shell scripts around `psql`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crashwalk_explore::{Ended, Report, Verdict};
use crashwalk_supervisor::process::is_alive;
use crashwalk_world::Binaries;

/// A project in a temporary folder of its own.
struct Project {
    folder: PathBuf,
}

const SETUP: &str = "CREATE TABLE jobs (id int PRIMARY KEY, done int NOT NULL DEFAULT 0); INSERT INTO jobs VALUES (1);";
const DONE_ONCE: &str = "SELECT id, done FROM jobs WHERE done <> 1";

impl Project {
    fn new(name: &str, script: &str) -> Project {
        Project::with_settings(name, script, "time_limit_seconds = 20")
    }

    fn with_settings(name: &str, script: &str, settings: &str) -> Project {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        // Short, because the path of the database socket is limited.
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("c{}-{number}", std::process::id()));
        fs::create_dir_all(folder.join("t")).unwrap();
        fs::write(folder.join("setup.sql"), SETUP).unwrap();
        // `sql` runs one statement and fails when PostgreSQL does.
        let psql = Binaries::find().unwrap().program("psql");
        let prelude = format!("set -e\nsql() {{ '{}' -XAtq -v ON_ERROR_STOP=1 \"$DB\" -c \"$1\"; }}\n", psql.display());
        fs::write(folder.join("service.sh"), prelude + script).unwrap();
        fs::write(
            folder.join("crashwalk.toml"),
            format!(
                "name = \"{name}\"\n[service]\ncommand = [\"sh\", \"service.sh\"]\n{settings}\n\
                 [service.env]\nDB = \"${{database.url}}\"\n[database]\nsetup = [\"setup.sql\"]\n\
                 [[invariant]]\nname = \"the job is done once\"\nsql = \"{DONE_ONCE}\"\n"
            ),
        )
        .unwrap();
        Project { folder }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crashwalk"));
        command.args(args).current_dir(&self.folder).env("TMPDIR", self.folder.join("t"));
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        shown(&self.command(args).output().unwrap())
    }

    fn report(&self) -> Report {
        serde_json::from_str(&fs::read_to_string(self.folder.join("report.json")).unwrap()).unwrap()
    }

    /// The folders of runs that exist now.
    fn runs(&self) -> Vec<PathBuf> {
        let base = fs::read_dir(self.folder.join("t")).unwrap().flatten().next();
        let entries = base.into_iter().flat_map(|base| fs::read_dir(base.path()).unwrap().flatten());
        entries.map(|entry| entry.path()).filter(|path| path.is_dir()).collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn shown(output: &Output) -> (i32, String, String) {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (output.status.code().unwrap_or(-1), text(&output.stdout), text(&output.stderr))
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let limit = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < limit, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_careful_service_passes_and_a_careless_one_fails_with_a_working_replay() {
    let careful = Project::new("careful", "sql 'UPDATE jobs SET done = 1 WHERE id = 1'\n");
    let (code, out, err) = careful.run(&["run", "--junit", "junit.xml"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(out.contains("1 steps, 2 faults: 2 survived, 0 broke an invariant"), "{out}");
    assert!(careful.runs().is_empty());

    let careless = Project::new("care <less>", "sql 'UPDATE jobs SET done = done + 1 WHERE id = 1'\n");
    let (code, out, _) = careless.run(&["run", "--json", "report.json", "--junit", "junit.xml"]);
    assert_eq!(code, 1, "{out}");
    let report = careless.report();
    assert_eq!(report.counts().broken, 2);
    for scenario in &report.scenarios {
        assert_eq!(scenario.repeated, Some(true));
        assert_eq!(scenario.broken[0].invariant, "the job is done once");
        assert_eq!(scenario.broken[0].rows.rows, [[Some("1".into()), Some("2".into())]]);
        assert_eq!(scenario.states.len(), scenario.deliveries.len() + 1);
        // The printed command works as it is, pasted into a shell in the same folder.
        assert!(out.contains(&scenario.replay));
        let mut shell = Command::new("sh");
        shell.args(["-c", &scenario.replay]).current_dir(&careless.folder);
        let (code, out, err) = shown(&shell.env("TMPDIR", careless.folder.join("t")).output().unwrap());
        assert_eq!(code, 1, "{out}{err}");
        assert!(out.contains("not true: the job is done once  [id=1 done=2]"), "{out}");
    }
    let junit = fs::read_to_string(careless.folder.join("junit.xml")).unwrap();
    assert!(
        junit.contains("tests=\"2\" failures=\"2\" errors=\"0\"") && junit.contains("care &lt;less&gt;"),
        "{junit}"
    );

    // After a change that removes the step, the old replay says so.
    let replay = report.scenarios[0].fault.to_string();
    let script = fs::read_to_string(careless.folder.join("service.sh")).unwrap();
    fs::write(careless.folder.join("service.sh"), script.replace("SET done = done + 1", "SET done = 1")).unwrap();
    let (code, out, err) = careless.run(&["replay", &replay]);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("no longer exists") && err.contains("UPDATE jobs SET done = 1 WHERE id = 1"), "{err}");
}

#[test]
fn a_swallowed_error_is_not_hidden_by_another_delivery() {
    // It reports success although the update failed, so a queue would not deliver the job again.
    let project = Project::new("swallow", "sql 'SELECT 1'\nsql 'UPDATE jobs SET done = 1' || true\nexit 0\n");
    let (code, out, _) = project.run(&["run", "--json", "report.json"]);
    assert_eq!(code, 0, "the update takes effect even when its reply is lost: {out}");
    let report = project.report();
    let last = report.scenarios.last().unwrap();
    assert_eq!(last.deliveries.len(), 1, "a job that reports success is not delivered again");

    let project = Project::new("swallow2", "x=$(sql 'SELECT 1') || exit 0\nsql 'UPDATE jobs SET done = 1'\n");
    let (code, out, _) = project.run(&["run", "--json", "report.json"]);
    assert_eq!(code, 1, "{out}");
    let broken: Vec<_> = project.report().scenarios.into_iter().filter(|s| s.verdict == Verdict::Broken).collect();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].fault.kind.name(), "lose-reply");
}

#[test]
fn a_service_that_gets_stuck_is_a_finding() {
    let script = "sql 'UPDATE jobs SET done = 1' || sleep 60\n";
    let project = Project::with_settings("stuck", script, "time_limit_seconds = 2");
    let (code, out, _) = project.run(&["run", "--json", "report.json"]);
    assert_eq!(code, 1, "{out}");
    let report = project.report();
    let stuck = report.scenarios.iter().find(|s| s.verdict == Verdict::Broken).unwrap();
    assert_eq!(stuck.broken[0].invariant, "every delivery ends within the time limit");
    assert_eq!(stuck.deliveries[0].ended, Ended::TimeLimit);
}

#[test]
fn a_job_that_never_recovers_is_a_finding() {
    let script = "test -z \"$(sql 'SELECT 1 FROM jobs WHERE done = 1')\"\nsql 'UPDATE jobs SET done = 1'\n";
    let (code, out, _) = Project::new("never", script).run(&["run"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not true: the last delivery succeeds  [delivery=2 ended=exit code 1]"), "{out}");
}

#[test]
fn what_cannot_be_judged_is_never_a_pass() {
    let parallel =
        "sql \"SELECT pg_sleep(0.3)\" & sql \"SELECT pg_sleep(0.4)\" & wait\nsql 'UPDATE jobs SET done = 1'\n";
    for (name, script, expected) in [
        ("parallel", parallel, "cannot tell two steps apart"),
        (
            "fails",
            "echo 'no config' >&2; exit 7\n",
            "the job fails without any fault: exit code 7\nThe service printed:\n  | no config",
        ),
        ("wrong", "sql 'SELECT 1'\n", "the job breaks its own rules without any fault"),
        ("nothing", "exit 0\n", "took no step"),
        (
            "elsewhere",
            "DB=$(echo \"$DB\" | sed 's/run_[0-9]*$/postgres/')\nsql 'SELECT 1'\n",
            "asked for the database 'postgres'",
        ),
        (
            "unsteady",
            "test -e \"$0.once\" || { touch \"$0.once\"; sql 'SELECT 2 AS once'; }\nsql 'UPDATE jobs SET done = 1'\n",
            "took different steps",
        ),
    ] {
        let project = Project::new(name, script);
        let (code, out, err) = project.run(&["run"]);
        assert_eq!((code, out.as_str()), (2, ""), "{name}: {err}");
        assert!(err.contains(expected), "{name}: {err}");
        assert!(project.runs().is_empty());
    }
}

#[test]
fn a_fault_that_does_not_fire_is_an_error() {
    // The third time and later, a step is missing. The first two times are the recording.
    let script = "n=$(cat \"$0.n\" 2>/dev/null || echo 0); echo $((n + 1)) > \"$0.n\"\n\
                  test $n -ge 2 || sql 'SELECT 3 AS three'\nsql 'UPDATE jobs SET done = 1'\n";
    let project = Project::new("missing", script);
    let (code, out, _) = project.run(&["run", "--lanes", "1", "--junit", "junit.xml"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("UNTESTED") && out.contains("2 could NOT be tested"), "{out}");
    assert!(out.contains("the fault never fired"), "{out}");
    assert!(fs::read_to_string(project.folder.join("junit.xml")).unwrap().contains("errors=\"2\""));
}

#[test]
fn wrong_usage_is_explained() {
    let project = Project::new("usage", "exit 0\n");
    for (args, expected) in [
        (&["run", "-c", "missing.toml"][..], "cannot read missing.toml"),
        (&["replay", "crash@1"], "not a kind of fault"),
        (&["serve", "crashwalk.toml"], "is not JSON"),
    ] {
        let (code, _, err) = project.run(args);
        assert_eq!(code, 2, "{args:?}");
        assert!(err.contains(expected), "{args:?}: {err}");
    }
    fs::write(project.folder.join("other.json"), "{\"format\": 99}").unwrap();
    assert!(project.run(&["serve", "other.json"]).2.contains("format 99"));
    let mut without = project.command(&["run"]);
    let (code, _, err) = shown(&without.env("PG_BIN", "/nowhere").output().unwrap());
    assert!(code == 2 && err.contains("PG_BIN is set to /nowhere"), "{err}");
}

/// Start a run whose service hangs, and wait until everything is up.
fn start_hanging(project: &Project) -> (Child, Vec<i32>) {
    let child = project.command(&["run"]).spawn().unwrap();
    let service = wait_for("the service", || {
        let text = fs::read_to_string(project.folder.join("pids")).ok()?;
        text.ends_with("ready\n").then(|| text.lines().filter_map(|line| line.parse().ok()).collect::<Vec<i32>>())
    });
    let folder = project.runs().pop().unwrap();
    let postmaster = fs::read_to_string(folder.join("data/postmaster.pid")).unwrap();
    let mut pids = service;
    pids.push(postmaster.lines().next().unwrap().parse().unwrap());
    assert_eq!(pids.len(), 4, "the service, its two children and PostgreSQL");
    assert!(pids.iter().all(|&pid| is_alive(pid)));
    (child, pids)
}

/// One child in the group of the service, and one that has left it.
const HANGING: &str = "sleep 300 & a=$!\nsetsid sleep 300 & b=$!\nsleep 0.3\nprintf '%s\\n%s\\n%s\\nready\\n' $$ $a $b > pids\nsql 'SELECT pg_sleep(300)'\n";
const LONG: &str = "time_limit_seconds = 300";

fn signal(child: &Child, signal: &str) {
    assert!(Command::new("kill").args([signal, &child.id().to_string()]).status().unwrap().success());
}

#[test]
fn a_signal_ends_everything_in_order() {
    for (name, number) in [("-INT", 2), ("-TERM", 15), ("-HUP", 1)] {
        let project = Project::with_settings(&format!("signal{number}"), HANGING, LONG);
        let (child, pids) = start_hanging(&project);
        signal(&child, name);
        let (code, out, err) = shown(&child.wait_with_output().unwrap());
        assert_eq!((code, out.as_str()), (128 + number, ""), "{err}");
        assert!(err.contains("everything it started has ended"), "{err}");
        assert!(pids.iter().all(|&pid| !is_alive(pid)), "{pids:?}");
        assert!(project.runs().is_empty());
    }
}

#[test]
fn a_signal_during_the_start_leaves_nothing() {
    let project = Project::with_settings("early", HANGING, LONG);
    // At different moments while the server is being created.
    for delay in [20, 100, 250, 400, 600] {
        let child = project.command(&["run"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(delay));
        signal(&child, "-INT");
        let (code, _, err) = shown(&child.wait_with_output().unwrap());
        assert!(code == 130 || code == -1, "after {delay} ms: {code} {err}");
        assert!(project.runs().is_empty(), "after {delay} ms");
        assert!(processes_in(&project.folder).is_empty(), "after {delay} ms");
    }
}

#[test]
fn the_next_run_cleans_up_after_one_that_was_killed() {
    let project = Project::with_settings("killed", HANGING, LONG);
    let (mut child, pids) = start_hanging(&project);
    child.kill().unwrap();
    child.wait().unwrap();
    let left = project.runs();
    assert_eq!(left.len(), 1);

    // A run that is alive must not be touched. This one belongs to another project.
    let neighbour = Project::with_settings("neighbour", HANGING, LONG);
    fs::remove_dir_all(neighbour.folder.join("t")).unwrap();
    std::os::unix::fs::symlink(project.folder.join("t"), neighbour.folder.join("t")).unwrap();
    let (other, other_pids) = {
        let other = neighbour.command(&["run"]).spawn().unwrap();
        let pids = wait_for("the neighbour", || {
            let text = fs::read_to_string(neighbour.folder.join("pids")).ok()?;
            text.ends_with("ready\n").then(|| text.lines().filter_map(|l| l.parse().ok()).collect::<Vec<i32>>())
        });
        (other, pids)
    };
    assert!(pids.iter().all(|&pid| !is_alive(pid)), "the neighbour cleaned up when it started");
    assert!(!left[0].exists());

    fs::write(project.folder.join("service.sh"), "exit 5\n").unwrap();
    assert_eq!(project.run(&["run"]).0, 2);
    assert!(other_pids.iter().all(|&pid| is_alive(pid)), "a run that is alive was touched");
    signal(&other, "-TERM");
    let (code, _, err) = shown(&other.wait_with_output().unwrap());
    assert_eq!(code, 143);
    assert!(err.contains("removed what 1 killed run(s) had left behind"), "{err}");
    assert!(other_pids.iter().all(|&pid| !is_alive(pid)));
}

/// Processes that work inside a folder.
fn processes_in(folder: &Path) -> Vec<i32> {
    crashwalk_supervisor::process::of_run("no such id", &folder.join("t"))
}

#[test]
fn only_one_result_can_go_to_standard_output() {
    let project = Project::new("stdout", "sql 'UPDATE jobs SET done = 1 WHERE id = 1'\n");
    let (code, out, err) = project.run(&["run", "--json", "-"]);
    assert_eq!(code, 0, "{err}");
    let report: Report = serde_json::from_str(&out).unwrap();
    assert_eq!(report.recording.delivery.steps.len(), 1);
    assert!(err.contains("2 survived"), "the text moves to standard error: {err}");
    assert_eq!(project.run(&["run", "--json", "-", "--junit", "-"]).0, 2);
}
