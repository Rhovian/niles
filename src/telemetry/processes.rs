use crate::mux::{Backend, PaneState, Target};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::HashMap;
use std::process::{self, Command, Stdio};

const START_TIME_TOLERANCE: TimeDelta = TimeDelta::seconds(1);

pub(crate) fn process_activity(
    server: &dyn Backend,
    target: &Target,
    since: Option<DateTime<Utc>>,
) -> Result<Option<bool>> {
    let alive = match server.pane_state(target)? {
        PaneState::Live => Some(true),
        PaneState::Exited | PaneState::Missing => Some(false),
        PaneState::Unknown => None,
    };
    let Some(since) = since.filter(|_| alive == Some(true)) else {
        return Ok(alive);
    };
    descendant_activity(server.pane_process_root(target)?, since)
}

pub(crate) fn descendant_activity(root: u32, since: DateTime<Utc>) -> Result<Option<bool>> {
    // etime rounds to seconds; the tolerance favors counting work near a turn boundary.
    // POSIX ps supplies PPIDs and elapsed times, not a descendant query; std::process
    // tracks only our children. https://pubs.opengroup.org/onlinepubs/9799919799/utilities/ps.html
    let probe = Command::new("ps")
        .env("LC_ALL", "C")
        .args(["-ax", "-o", "pid=,ppid=,stat=,etime=,comm="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let probe_pid = probe.id();
    let output = probe.wait_with_output()?;
    if !output.status.success() {
        bail!("ps failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(Some(has_work(
        root,
        [process::id(), probe_pid],
        Utc::now().signed_duration_since(since),
        &String::from_utf8(output.stdout)?,
    )?))
}

fn has_work(root: u32, excluded: [u32; 2], turn_age: TimeDelta, snapshot: &str) -> Result<bool> {
    let mut children = HashMap::<u32, Vec<(u32, i64, bool)>>::new();
    for line in snapshot.lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        let [pid, parent, status, elapsed, command @ ..] = fields.as_slice() else {
            bail!("invalid ps row: {line}");
        };
        anyhow::ensure!(!command.is_empty(), "invalid ps row: {line}");
        let pid: u32 = pid.parse()?;
        let parent = parent.parse()?;
        if status.starts_with('Z') || excluded.contains(&pid) {
            continue;
        }
        let (days, clock) = match elapsed.split_once('-') {
            Some((days, clock)) => (days.parse::<i64>()?, clock),
            None => (0, *elapsed),
        };
        let seconds = clock
            .split(':')
            .try_fold(0i64, |total, part| -> Result<i64> {
                let part = part.parse::<i64>()?;
                anyhow::ensure!(part >= 0, "negative ps elapsed time");
                total
                    .checked_mul(60)
                    .and_then(|total| total.checked_add(part))
                    .context("ps elapsed time overflow")
            })?;
        let elapsed = days
            .checked_mul(86_400)
            .and_then(|days| days.checked_add(seconds))
            .context("ps elapsed time overflow")?;
        // Unix shell executable names conventionally end in sh; comm excludes arguments.
        let shell = command.join(" ").ends_with("sh");
        children
            .entry(parent)
            .or_default()
            .push((pid, elapsed, shell));
    }
    let mut pending = vec![(root, false)];
    while let Some((parent, under_shell)) = pending.pop() {
        if let Some(branch) = children.remove(&parent) {
            for (pid, elapsed, shell) in branch {
                let under_shell = under_shell || shell;
                if under_shell
                    && elapsed
                        <= turn_age
                            .checked_add(&START_TIME_TOLERANCE)
                            .context("turn age overflow")?
                            .num_seconds()
                {
                    return Ok(true);
                }
                pending.push((pid, under_shell));
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendant_liveness_respects_elapsed_time_and_exclusions() {
        let standing = "3 2 S 02:00 helper\n2 1 S 01:00:00 agent\n4 1 Z 00:01 sh\n7 6 S 00:01 sh\n";
        let inspection = "81 80 S 00:00 ps\n82 80 S 00:00 sh\n80 1 S 00:01 niles\n";
        let lazy = "84938 1 S 19:55 sh\n84951 84938 S 19:55 node\n\
                    85064 84951 S 19:55 codex\n87278 85064 S 19:48 codex-code-mode-host\n";
        for (root, elapsed, tree, expected) in [
            (1, 59, standing.to_owned(), Some(false)),
            (
                1,
                59,
                format!("5 3 S 00:39 /bin/zsh\n{standing}"),
                Some(true),
            ),
            (
                1,
                59,
                format!("5 3 Z 00:39 /bin/zsh\n{standing}"),
                Some(false),
            ),
            (1, 59, "5 1 S 2-00:00:39 sh\n".into(), Some(false)),
            (1, 59, "5 1 S 01:00 sh\n".into(), Some(true)),
            (1, 59, "5 1 S 01:01 sh\n".into(), Some(false)),
            (1, 59, "broken\n".into(), None),
            (1, 59, "5 1 S nope sh\n".into(), None),
            (1, 59, inspection.into(), Some(false)),
            (80, 59, "81 80 S 00:00 ps\n".into(), Some(false)),
            (80, 59, inspection.into(), Some(true)),
            (1, 59, format!("3 1 S 00:01 sh\n{inspection}"), Some(true)),
            (84938, 1195, lazy.into(), Some(false)),
            (
                84938,
                1195,
                format!("{lazy}87279 87278 S 00:01 helper\n"),
                Some(false),
            ),
        ] {
            let result = has_work(root, [80, 81], TimeDelta::seconds(elapsed), &tree);
            match expected {
                Some(expected) => assert_eq!(result.unwrap(), expected, "{tree}"),
                None => assert!(result.is_err(), "{tree}"),
            }
        }
    }

    #[test]
    fn shell_commands_and_their_live_descendants_are_work() {
        for shell in ["/bin/zsh", "/bin/bash", "/bin/sh", "/usr/bin/fish"] {
            let tree = format!("2 1 S 20:00 agent\n3 2 S 19:48 helper\n4 3 S 00:39 {shell}\n");
            assert!(has_work(1, [80, 81], TimeDelta::seconds(59), &tree).unwrap());
            let tree = format!("2 1 S 20:00 agent\n3 2 S 02:00 {shell}\n4 3 S 00:39 build\n");
            assert!(has_work(1, [80, 81], TimeDelta::seconds(59), &tree).unwrap());
            let tree = format!("2 1 S 20:00 agent\n3 2 S 02:00 {shell}\n4 3 Z 00:39 build\n");
            assert!(!has_work(1, [80, 81], TimeDelta::seconds(59), &tree).unwrap());
        }
    }
}
