use crate::store::atomic_write;
use crate::tmux::{self, SessionName, WindowTarget};
use crate::{agents, wake};
use anyhow::Result;
use camino::Utf8Path;

pub(crate) fn worker_window_name(id: &str) -> String {
    format!("niles-{id}")
}

/// The files a worker window is launched from and reports into.
pub(crate) struct WorkerPaths<'a> {
    pub(crate) brief: &'a Utf8Path,
    pub(crate) launch: &'a Utf8Path,
    pub(crate) status: &'a Utf8Path,
}

pub(crate) fn launch_worker_window(
    session: &SessionName,
    window_name: &str,
    cwd: &Utf8Path,
    invocation: &agents::AgentInvocation,
    paths: &WorkerPaths<'_>,
) -> Result<WindowTarget> {
    let WorkerPaths {
        brief: brief_path,
        launch: launch_path,
        status: status_path,
    } = *paths;
    atomic_write(
        launch_path,
        launch_script(invocation, brief_path, status_path),
    )?;
    let command = format!("sh {}", shell_quote(launch_path.as_str()));
    tmux::ensure_window_available(session, window_name)?;
    let target = WindowTarget::new(session.clone(), window_name.to_owned())?;
    tmux::new_window(session, window_name, cwd, &command)?;
    Ok(target)
}

/// Run, not `exec`ed, so the script outlives the agent and reports its exit.
fn launch_script(
    invocation: &agents::AgentInvocation,
    brief_path: &Utf8Path,
    status_path: &Utf8Path,
) -> String {
    let mut body = format!(
        "#!/bin/sh\nset -eu\nBRIEF={}\nSTATUS={}\n",
        shell_quote(brief_path.as_str()),
        shell_quote(status_path.as_str())
    );
    for (key, value) in &invocation.env {
        body.push_str(&format!("export {key}={}\n", shell_assignment_value(value)));
    }
    body.push_str("code=0\n");
    let credential = invocation.credential();
    if let Some((target, key)) = credential {
        // A missing key aborts the subshell, leaving the worker's exit reporter alive.
        body.push_str(&format!(
            "(export {target}=\"${{{key}:?missing gateway key}}\"\nexec "
        ));
    }
    body.push_str(&shell_quote(invocation.binary));
    for arg in &invocation.args {
        body.push_str(&format!(" {}", shell_quote(arg)));
    }
    body.push_str(" \"$(cat \"$BRIEF\")\"");
    if credential.is_some() {
        body.push(')');
    }
    // `|| code=$?` rather than a bare call: `set -e` would otherwise abort the script on a failing
    // agent, which is precisely the case the report below exists for.
    body.push_str(" || code=$?\n");
    // Literal halves single-quoted, `$code` double-quoted between them: the message expands the
    // exit status without the rest of it being subject to expansion.
    body.push_str("echo ");
    body.push_str(&shell_quote(&wake::line(
        wake::WakeKind::Closed,
        "agent exited (status ",
    )));
    body.push_str("\"$code\"");
    body.push_str(&shell_quote(")"));
    body.push_str(" >> \"$STATUS\"\n");

    body
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell_assignment_value(value: &str) -> String {
    if value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
    {
        return value.to_owned();
    }

    shell_quote(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script_for() -> String {
        let invocation = agents::AgentInvocation {
            binary: "codex",
            args: vec!["--flag".to_owned()],
            system_prompt: agents::profile_for("codex").unwrap().system_prompt,
            env: Vec::new(),
            route: None,
            spec: agents::AgentSpec::parse("codex:fixture:high").unwrap(),
        };
        launch_script(
            &invocation,
            Utf8Path::new("/w/brief.md"),
            Utf8Path::new("/w/status.log"),
        )
    }

    /// The agent is run, not `exec`ed, so something survives it to report the exit.
    #[test]
    fn the_launch_script_reports_the_agents_exit() {
        let script = script_for();

        assert!(
            !script.contains("exec "),
            "agent must not replace the shell:\n{script}"
        );
        // `|| code=$?` and not a bare call: `set -e` would abort before the report otherwise.
        assert!(script.contains("|| code=$?"), "{script}");
        assert!(
            script.contains(r#"echo 'closed: agent exited (status '"$code"')' >> "$STATUS""#),
            "the status must expand, and the rest of the line must not:\n{script}"
        );
    }

    #[test]
    fn shell_quotes_single_quotes() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
