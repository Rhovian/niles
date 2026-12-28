use super::{
    BACKEND_ENV, LeadStart, SessionName, Tmux, TmuxTarget, Window, WindowPresence, target,
};
use crate::{
    agent_window::shell_quote,
    mux::{LEAD_LAUNCH_ENV, LeadPane, OwnershipError, PaneLaunch, WindowTarget},
    theme::{StyleKey, StyleRender, Theme},
    util::{executable, timestamp_id},
};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8Path;
use std::{env, os::unix::process::CommandExt};

pub(super) fn has_session(server: &Tmux, session: &SessionName) -> Result<bool> {
    Ok(server
        .session_output(&["has-session", "-t", &target::exact(session.as_str())])?
        .is_some())
}

pub(crate) fn kill_session(
    server: &Tmux,
    session: &SessionName,
    project: &Utf8Path,
    lead: Option<&LeadPane>,
) -> Result<()> {
    let target = TmuxTarget::session(session);
    let identity = server.query(&[
        "display",
        "-p",
        "-t",
        target.as_str(),
        "#{@niles-project}\t#{session_id}",
    ])?;
    let (tag, id) = identity
        .trim_end()
        .split_once('\t')
        .context("missing tmux session identity")?;
    ensure!(
        tag == project.as_str()
            && id
                .strip_prefix('$')
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())),
        OwnershipError::Unavailable
    );
    let window = WindowTarget::new(session.clone(), "niles")?;
    ensure!(
        lead_pane(server, &window)?.as_ref() == lead,
        OwnershipError::Unavailable
    );
    // A tmux session ID stays bound to that session after a rename and is never reused by the server.
    if let Err(error) = server.run(&["kill-session", "-t", id])
        && server.session_output(&["has-session", "-t", id])?.is_some()
    {
        return Err(error);
    }
    Ok(())
}

pub(crate) fn project_session(server: &Tmux, session: &SessionName) -> Result<Option<String>> {
    if !has_session(server, session)? {
        return Ok(None);
    }
    let Some(tag) = server.session_output(&[
        "display",
        "-p",
        "-t",
        TmuxTarget::session(session).as_str(),
        "#{@niles-project}",
    ])?
    else {
        return Ok(None);
    };
    Ok(Some(
        String::from_utf8_lossy(&tag.stdout).trim_end().to_owned(),
    ))
}

pub(crate) fn lead_running(server: &Tmux, session: &SessionName) -> Result<bool> {
    Ok(server.window_presence_in(session, "niles")? == WindowPresence::Live)
}

pub(super) fn lead_pane(server: &Tmux, target: &WindowTarget) -> Result<Option<LeadPane>> {
    // tmux 3.8a respawn-window preserves the first pane's ID. The launch command changes with the process.
    // https://github.com/tmux/tmux/blob/3.8a/spawn.c
    let format = "#{window_name}\t#{pane_id}\t#{pane_dead}\t#{session_created}\t#{pid}\t#{pane_pid}\t#{window_id}\t#{pane_start_command}";
    let session = TmuxTarget::session(target.session());
    let Some(output) =
        server.session_output(&["list-panes", "-s", "-t", session.as_str(), "-F", format])?
    else {
        return Ok(None);
    };
    let marker = format!("{LEAD_LAUNCH_ENV}=");
    for line in String::from_utf8(output.stdout)?.lines() {
        let [
            window,
            id,
            dead,
            created,
            server_pid,
            pid,
            window_id,
            command,
        ] = line.splitn(8, '\t').collect::<Vec<_>>()[..]
        else {
            bail!("invalid tmux pane listing");
        };
        if window == target.window() && dead == "0" {
            let launch = command.strip_prefix("env ").and_then(|args| {
                args.split_ascii_whitespace()
                    .find_map(|arg| arg.strip_prefix(&marker))
            });
            let launch = match launch {
                Some(id) => PaneLaunch::Marked(id.to_owned()),
                None => PaneLaunch::Legacy {
                    session_created: created
                        .parse()
                        .context("invalid tmux session creation time")?,
                },
            };
            return Ok(Some(LeadPane {
                id: id.to_owned(),
                instance: format!(
                    "{server_pid}:{created}:{window_id}:{pid}:{id}:{}",
                    launch_id(&launch)
                ),
                launch,
            }));
        }
    }
    Ok(None)
}

fn launch_id(launch: &PaneLaunch) -> &str {
    match launch {
        PaneLaunch::Marked(id) => id,
        PaneLaunch::Legacy { .. } | PaneLaunch::Stable => "",
    }
}

pub(crate) fn windows(server: &Tmux, session: &SessionName) -> Result<Option<Vec<Window>>> {
    let target = TmuxTarget::session(session);
    let Some(output) = server.session_output(&[
        "list-windows",
        "-t",
        target.as_str(),
        "-F",
        "#{window_index}\t#{window_id}\t#{window_name}",
    ])?
    else {
        return Ok(None);
    };
    let body = String::from_utf8(output.stdout).context("tmux windows are not UTF-8")?;
    let windows = body
        .lines()
        .map(|line| {
            let [index, id, name] = line.splitn(3, '\t').collect::<Vec<_>>()[..] else {
                bail!("invalid tmux window line {line:?}");
            };
            Ok(Window {
                id: id.to_owned(),
                index: index
                    .parse()
                    .with_context(|| format!("invalid window index {index:?}"))?,
                name: name.to_owned(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(windows))
}

pub(crate) fn configure_status(server: &Tmux, session: &SessionName, theme: &Theme) -> Result<()> {
    let projects = status_command("projects")?;
    // A literal project argument gives each project's window list its own job cache.
    // tmux 3.8 keys jobs by unexpanded command: format.c:394-457.
    // https://github.com/tmux/tmux/blob/3.8/format.c#L394
    let sessions = status_command(&format!(
        "sessions {}",
        shell_quote(session.as_str()).replace('#', "##")
    ))?;
    let bar_style = theme.style(StyleKey::Bar).tmux_option();
    set_options(
        server,
        session,
        &[
            ("status", "2"),
            ("status-position", "top"),
            ("status-style", bar_style.as_str()),
            ("status-interval", "5"),
            ("status-format[0]", projects.as_str()),
            ("status-format[1]", sessions.as_str()),
        ],
    )
}

/// A status-format job that runs `niles status <line>`.
pub(super) fn status_command(line: &str) -> Result<String> {
    let quoted = shell_quote(executable()?.as_str()).replace('#', "##");
    Ok(format!("#({BACKEND_ENV} {quoted} status {line})"))
}

pub(super) fn set_options(
    server: &Tmux,
    session: &SessionName,
    options: &[(&str, &str)],
) -> Result<()> {
    let target = TmuxTarget::session(session);
    let args = options
        .iter()
        .flat_map(|&(option, value)| [";", "set-option", "-t", target.as_str(), option, value])
        .skip(1)
        .collect::<Vec<_>>();
    server.run(&args)
}

pub(crate) fn open_session(
    server: &Tmux,
    session: &SessionName,
    path: &Utf8Path,
    start: LeadStart,
) -> Result<()> {
    let executable = executable()?;
    let launch_id = format!("{LEAD_LAUNCH_ENV}={}", timestamp_id(&chrono::Utc::now()));
    let mut command = vec![
        "env",
        "-u",
        "NILES_SETUP",
        &launch_id,
        BACKEND_ENV,
        executable.as_str(),
        "start",
    ];
    if start == LeadStart::Unattended {
        command.push("--keep-skills");
    }
    let launch = |before: &[&str], after: &[&str]| server.run(&[before, &command, after].concat());
    let name = session.as_str();
    let window = format!("{}:=niles", target::exact(name));
    match project_session(server, session)? {
        Some(tag) if tag != path.as_str() => {
            bail!("tmux session {name} exists but isn't niles' session for {path}")
        }
        Some(_) => match server.window_presence_in(session, "niles")? {
            WindowPresence::Live => return Ok(()),
            WindowPresence::PaneExited => {
                return launch(
                    &["respawn-window", "-k", "-t", &window, "-c", path.as_str()],
                    &[],
                );
            }
            WindowPresence::Absent => launch(
                &[
                    "new-window",
                    "-d",
                    "-t",
                    TmuxTarget::session(session).as_str(),
                    "-n",
                    "niles",
                    "-c",
                    path.as_str(),
                ],
                &[
                    ";",
                    "set-option",
                    "-w",
                    "-t",
                    &window,
                    "remain-on-exit",
                    "failed",
                ],
            )?,
        },
        None => launch(
            &[
                "new-session",
                "-d",
                "-s",
                name,
                "-c",
                path.as_str(),
                "-n",
                "niles",
            ],
            &[
                ";",
                "set-option",
                "-t",
                TmuxTarget::session(session).as_str(),
                "@niles-project",
                path.as_str(),
                ";",
                "set-option",
                "-w",
                "-t",
                &window,
                "remain-on-exit",
                "failed",
            ],
        )?,
    }
    Ok(())
}

/// Takes the client this process runs in, or the terminal it runs on, to `target`.
pub(crate) fn switch_or_attach(server: &Tmux, target: &TmuxTarget) -> Result<()> {
    if env::var_os("TMUX").is_some() {
        server.run(&["switch-client", "-t", target.as_str()])
    } else {
        let error = server
            .command()
            .args(["attach", "-t", target.as_str()])
            .exec();
        Err(error).context("failed to attach to tmux session")
    }
}
