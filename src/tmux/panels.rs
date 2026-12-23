use super::{BACKEND_ENV, SessionName, Tmux, TmuxTarget, WindowTarget, session};
use crate::util;
use anyhow::Result;

const PANEL_SESSION: &str = "niles+panels";

/// Respawns the panel window `name` with `niles panel <name> <flags>`.
pub(crate) fn open_panel(server: &Tmux, name: &str, flags: &[&str]) -> Result<WindowTarget> {
    let session = SessionName::new(PANEL_SESSION)?;
    let target = TmuxTarget::session(&session);
    if !session::has_session(server, &session)? {
        server.run(&["new-session", "-d", "-s", PANEL_SESSION, "-n", "config"])?;
        server.run(&["new-window", "-d", "-t", target.as_str(), "-n", "telemetry"])?;
        server.run(&["new-window", "-d", "-t", target.as_str(), "-n", "help"])?;
        server.run(&["set-option", "-t", target.as_str(), "status", "off"])?;
        for name in ["config", "telemetry", "help"] {
            let window = WindowTarget::new(session.clone(), name)?;
            for (option, value) in [("remain-on-exit", "on"), ("remain-on-exit-format", "")] {
                server.set_window_option(&window, option, value)?;
            }
        }
    }
    let window = WindowTarget::new(session, name)?;
    let executable = util::executable()?;
    let target = window.target_arg();
    let mut command = vec![
        "respawn-window",
        "-k",
        "-t",
        &target,
        "env",
        BACKEND_ENV,
        executable.as_str(),
        "panel",
        name,
    ];
    command.extend(flags);
    server.run(&command)?;
    Ok(window)
}
