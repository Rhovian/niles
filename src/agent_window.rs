use crate::mux::{SessionName, WindowTarget};
use crate::store::atomic_write;
use crate::{agents, util, wake};
use anyhow::Result;
use camino::Utf8Path;
use std::{
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
};

pub(crate) fn worker_window_name(id: &str) -> String {
    format!("niles-{id}")
}

pub(crate) fn prepare_worker(
    session: SessionName,
    id: &str,
    invocation: &agents::AgentInvocation,
    brief: &Utf8Path,
    launch: &Utf8Path,
    status: &Utf8Path,
) -> Result<(WindowTarget, String)> {
    let target = WindowTarget::new(session, worker_window_name(id))?;
    let mut body = format!(
        "#!/bin/sh\nset -eu\nBRIEF={}\nSTATUS={}\n",
        shell_quote(brief.as_str()),
        shell_quote(status.as_str())
    );
    for (key, value) in &invocation.env {
        body.push_str(&format!("export {key}={}\n", shell_assignment_value(value)));
    }
    // Pin the log before the agent runs. ID reuse can replace its path
    // before exit. Keep descriptor 3 in the launcher only.
    body.push_str("{\ncode=0\n");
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
    body.push_str(" 3>&-");
    // `|| code=$?` rather than a bare call: `set -e` would otherwise abort the script on a failing
    // agent, which is precisely the case the report below exists for.
    body.push_str(" || code=$?\n");
    body.push_str(&shell_quote(util::executable()?.as_str()));
    body.push_str(" __agent-exit \"$code\" >&3\n} 3>> \"$STATUS\"\n");

    atomic_write(launch, body)?;
    Ok((target, format!("sh {}", shell_quote(launch.as_str()))))
}

pub(crate) fn report_exit(code: u8) -> Result<()> {
    let mut log = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    // Wait out a close holding this log so its capacity check stays exact.
    log.lock()?;
    let detail = format!("agent exited (status {code})");
    writeln!(log, "{}", wake::line(wake::WakeKind::Closed, &detail))?;
    Ok(())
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

    #[test]
    fn shell_quotes_single_quotes() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
