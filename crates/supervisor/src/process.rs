//! Finding and ending processes. A process is only touched when it is proved to belong to the run.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::sys::signal::{kill, killpg, Signal};
use nix::unistd::Pid;

/// The environment variable that marks the processes of a run.
pub const MARKER: &str = "CRASHWALK_RUN";

/// Kill a whole process group. It is not an error when the group is already gone.
pub fn kill_group(leader: i32) {
    // 0 and 1 would mean "my own group" and "everything".
    if leader > 1 {
        let _ = killpg(Pid::from_raw(leader), Signal::SIGKILL);
    }
}

fn process_ids() -> Vec<i32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return vec![];
    };
    entries.flatten().filter_map(|entry| entry.file_name().to_str()?.parse().ok()).collect()
}

/// Whether a process exists and is not just waiting to be reaped.
#[must_use]
pub fn is_alive(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The name in parentheses can contain anything, so look after the last one.
    let state = stat.rsplit(')').next().and_then(|rest| rest.trim_start().chars().next());
    !matches!(state, None | Some('Z' | 'X'))
}

fn working_folder(pid: i32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

fn carries_marker(pid: i32, id: &str) -> bool {
    let wanted = format!("{MARKER}={id}");
    fs::read(format!("/proc/{pid}/environ"))
        .is_ok_and(|environ| environ.split(|byte| *byte == 0).any(|entry| entry == wanted.as_bytes()))
}

/// The processes of a run: those that carry its id, and those that work inside its folder.
#[must_use]
pub fn of_run(id: &str, folder: &Path) -> Vec<i32> {
    let own = i32::try_from(std::process::id()).unwrap_or(0);
    process_ids()
        .into_iter()
        .filter(|&pid| pid != own && is_alive(pid))
        .filter(|&pid| carries_marker(pid, id) || working_folder(pid).is_some_and(|cwd| cwd.starts_with(folder)))
        .collect()
}

/// End every process of a run. PostgreSQL gets a moment to release its shared memory.
/// Returns the processes that are still there.
#[must_use]
pub fn end_all(id: &str, folder: &Path) -> Vec<i32> {
    stop_postgres(&folder.join("data"));
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        let left = of_run(id, folder);
        if left.is_empty() || Instant::now() > limit {
            return left;
        }
        for pid in left {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Ask the PostgreSQL server of a data folder for an immediate shutdown.
fn stop_postgres(data: &Path) {
    let first_line = |text: String| text.lines().next().and_then(|line| line.trim().parse::<i32>().ok());
    let Some(pid) = fs::read_to_string(data.join("postmaster.pid")).ok().and_then(first_line) else {
        return;
    };
    // The file can be old and the number can belong to another program by now.
    if pid <= 1 || working_folder(pid).as_deref() != Some(data) {
        return;
    }
    let _ = kill(Pid::from_raw(pid), Signal::SIGQUIT);
    let limit = Instant::now() + Duration::from_secs(5);
    while is_alive(pid) && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    #[test]
    fn only_marked_processes_are_found_and_ended() {
        let folder = std::env::temp_dir().join("crashwalk-test-that-does-not-exist");
        let id = format!("test-{}", std::process::id());
        let sleeper = |mark: Option<&str>| {
            let mut command = Command::new("sleep");
            command.arg("60").process_group(0);
            if let Some(mark) = mark {
                command.env(MARKER, mark);
            }
            command.spawn().unwrap()
        };
        let mut ours = sleeper(Some(&id));
        let mut longer_id = sleeper(Some(&format!("{id}0")));
        let mut unmarked = sleeper(None);
        std::thread::sleep(Duration::from_millis(50));
        let found = of_run(&id, &folder);
        let left = end_all(&id, &folder);
        let others_live = is_alive(longer_id.id() as i32) && is_alive(unmarked.id() as i32);
        let _ = (longer_id.kill(), unmarked.kill());
        let _ = (ours.wait(), longer_id.wait(), unmarked.wait());
        assert_eq!(found, [ours.id() as i32]);
        assert!(left.is_empty());
        assert!(others_live, "a process of another run was ended");
    }

    #[test]
    fn a_stale_pid_file_does_not_hurt_others() {
        let folder = std::env::temp_dir().join(format!("crashwalk-stale-{}", std::process::id()));
        fs::create_dir_all(folder.join("data")).unwrap();
        let mut innocent = Command::new("sleep").arg("60").spawn().unwrap();
        fs::write(folder.join("data/postmaster.pid"), format!("{}\n/x\n", innocent.id())).unwrap();
        let left = end_all("no-such-run", &folder);
        let lives = is_alive(innocent.id() as i32);
        let _ = innocent.kill();
        let _ = innocent.wait();
        fs::remove_dir_all(&folder).unwrap();
        assert!(left.is_empty() && lives);
    }

    #[test]
    fn a_dead_process_is_not_alive_before_it_is_reaped() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        let limit = Instant::now() + Duration::from_secs(5);
        while is_alive(pid) {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        }
        child.wait().unwrap();
        assert!(!is_alive(pid));
    }
}
