use super::{BACKEND_ENV, SessionName, Tmux, TmuxTarget, open_panel, session};
use crate::agent_window::shell_quote;
use crate::theme::{StyleKey, StyleRender, Theme};
use crate::util;
use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use ratatui::crossterm::terminal;
use std::env;
use std::time::Duration;

/// The session that holds the explorer. `+` is outside a project name's charset, so no project
/// session can take this name.
const HOME_SESSION: &str = "niles+home";
const VIEW_WIDTH: &str = "75%";
/// Marks the pane running the nested client, so it is found again from tmux alone.
const VIEW_OPTION: &str = "@niles-view";

/// The explorer's pane: it is created first, top left, in the home session.
pub(crate) fn explorer_pane() -> String {
    format!("={HOME_SESSION}:{{start}}.{{top-left}}")
}

/// Moves the operator's focus back to the explorer.
pub(crate) fn focus_explorer(server: &Tmux) -> Result<()> {
    server.run(&["select-pane", "-t", &explorer_pane()])
}

pub(crate) fn install_home_bindings(server: &Tmux) -> Result<()> {
    let popup = format!(
        "{BACKEND_ENV} {}",
        shell_quote(util::executable()?.as_str())
    );
    let condition = format!("#{{==:#{{session_name}},{HOME_SESSION}}}");
    let mut args = vec![
        "bind-key".to_owned(),
        "-n".to_owned(),
        "M-n".to_owned(),
        "display-popup".to_owned(),
        "-E".to_owned(),
        popup,
    ];
    let toggle = format!(
        "if-shell -F '#{{==:#{{{VIEW_OPTION}}},1}}' {} {}",
        shell_quote(&format!("select-pane -t '{}'", explorer_pane())),
        shell_quote(&format!(
            "select-pane -t '={HOME_SESSION}:{{start}}.{{right}}'"
        )),
    );
    for key in ["[", "]", ";", "'", "\\"] {
        let meta = format!("M-{key}");
        let send = if key == "\\" {
            toggle.clone()
        } else {
            format!("send-keys -t '{}' {}", explorer_pane(), shell_quote(key))
        };
        args.extend([
            ";".to_owned(),
            "bind-key".to_owned(),
            "-n".to_owned(),
            meta.replace(';', "\\;"),
            "if-shell".to_owned(),
            "-F".to_owned(),
            condition.clone(),
            send,
            format!("send-keys {}", shell_quote(&meta)),
        ]);
    }
    server.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Creates the home session unless it exists; an existing one is left as the operator arranged it.
pub(crate) fn open_home(server: &Tmux, cwd: &Utf8Path) -> Result<SessionName> {
    let home = SessionName::new(HOME_SESSION)?;
    if session::has_session(server, &home)? {
        return Ok(home);
    }
    let target = TmuxTarget::session(&home);
    let [width, height] = attaching_size(server)?;
    server.run(&[
        "new-session",
        "-d",
        "-x",
        &width,
        "-y",
        &height,
        "-s",
        HOME_SESSION,
        "-c",
        cwd.as_str(),
        "env",
        BACKEND_ENV,
        util::executable()?.as_str(),
        "explorer",
        ";",
        "set-option",
        "-t",
        target.as_str(),
        "mouse",
        "on",
        ";",
        "set-option",
        "-p",
        "-t",
        target.as_str(),
        "remain-on-exit",
        "failed",
    ])?;
    let explorer = server.display(target.as_str(), "#{pane_id}")?;
    show_in_view(
        server,
        &target,
        &TmuxTarget::window(&open_panel(server, "help", &[])?),
    )?;
    server.run(&["select-pane", "-t", explorer.trim_end()])?;
    Ok(home)
}

/// Draws the fleet header across the top of `home`, ticking every `refresh`, with a rule under it
/// drawn by the panes' top borders.
pub(crate) fn configure_home(
    server: &Tmux,
    home: &SessionName,
    theme: &Theme,
    refresh: Duration,
) -> Result<()> {
    configure_view_prefix(server, home)?;
    let header = format!(
        "{}#[align=right]poll #{{status-interval}}s · %H:%M:%S %Z",
        session::status_command("home")?
    );
    let bar_style = theme.style(StyleKey::Bar).tmux_option();
    let rule_style = theme.style(StyleKey::Guide).tmux_option();
    session::set_options(
        server,
        home,
        &[
            ("status", "on"),
            ("status-position", "top"),
            ("status-style", bar_style.as_str()),
            ("status-interval", &refresh.as_secs().to_string()),
            ("status-format[0]", header.as_str()),
            ("pane-border-status", "top"),
            ("pane-border-format", ""),
            ("pane-border-style", rule_style.as_str()),
            ("pane-active-border-style", rule_style.as_str()),
        ],
    )
}

fn configure_view_prefix(server: &Tmux, home: &SessionName) -> Result<()> {
    let target = TmuxTarget::session(home);
    let quoted = shell_quote(target.as_str());
    let mut restore = Vec::new();
    let mut disable = Vec::new();
    for option in ["prefix", "prefix2"] {
        restore.push(format!("set-option -u -t {quoted} {option}"));
        disable.push(format!("set-option -t {quoted} {option} None"));
    }
    let update = format!(
        "if-shell -F '#{{==:#{{{VIEW_OPTION}}},1}}' {} {}",
        shell_quote(&disable.join(" ; ")),
        shell_quote(&restore.join(" ; ")),
    );
    // Active-pane changes cover mouse selection and select-pane without global focus-events.
    // tmux owns the routing: https://github.com/tmux/tmux/blob/3.8/tmux.1 (HOOKS, prefix).
    let explorer = explorer_pane();
    for (hook, scope) in [
        ("window-pane-changed", explorer.as_str()),
        ("session-window-changed", target.as_str()),
    ] {
        server.run(&["set-hook", "-t", scope, hook, &update])?;
    }
    server.run(&[
        "set-hook",
        "-R",
        "-t",
        target.as_str(),
        "session-window-changed",
    ])
}

/// The size of the client about to show the home session. A detached session otherwise starts at
/// tmux's default size and rescales its panes on attach, losing the explorer's share of the width.
fn attaching_size(server: &Tmux) -> Result<[String; 2]> {
    if env::var_os("TMUX").is_none() {
        let (width, height) = terminal::size().context("failed to read the terminal size")?;
        return Ok([width.to_string(), height.to_string()]);
    }
    let size = server.query(&["display-message", "-p", "#{client_width} #{client_height}"])?;
    match size.split_whitespace().collect::<Vec<_>>()[..] {
        [width, height] => Ok([width.to_owned(), height.to_owned()]),
        _ => bail!("unexpected tmux client size {size:?}"),
    }
}

/// Points the view pane's nested client at `window`, splitting the view off `explorer` when there
/// is none. Only that client moves: the operator's own client and the agent windows stay as they
/// are.
pub(crate) fn show_in_view(
    server: &Tmux,
    explorer: &TmuxTarget,
    target: &TmuxTarget,
) -> Result<()> {
    let window = target.as_str();
    let view = match view_pane(server, explorer)? {
        Some(view) => {
            server.run(&["switch-client", "-c", &view.tty, "-t", window])?;
            view.id
        }
        None => {
            let socket = server.display(explorer.as_str(), "#{socket_path}")?;
            let attach = format!(
                "env -u TMUX tmux -S {} attach-session -t {}",
                shell_quote(socket.trim_end()),
                shell_quote(window)
            );
            let id = server.query(&[
                "split-window",
                "-h",
                "-l",
                VIEW_WIDTH,
                "-t",
                explorer.as_str(),
                "-P",
                "-F",
                "#{pane_id}\t#{pane_tty}",
                &attach,
            ])?;
            let Some((id, tty)) = id.trim_end().split_once('\t') else {
                bail!("invalid tmux pane line {id:?}");
            };
            // Killing the viewed session moves its clients to another session, which can be home
            // itself. Send the view's client to help there so home never nests inside itself.
            let help = open_panel(server, "help", &[])?.target_arg();
            let switch = format!(
                "if-shell -F '#{{==:#{{client_tty}},{tty}}}' 'switch-client -c {tty} -t {help}'"
            );
            server.run(&[
                "set-option",
                "-p",
                "-t",
                id,
                VIEW_OPTION,
                "1",
                ";",
                "set-option",
                "-p",
                "-t",
                id,
                "remain-on-exit",
                "off",
                ";",
                "set-hook",
                "-t",
                explorer.as_str(),
                "client-session-changed",
                &switch,
            ])?;
            id.to_owned()
        }
    };
    // Splitting selects the view before it is tagged; selecting it again fires no change hook.
    server.run(&[
        "select-pane",
        "-t",
        &view,
        ";",
        "set-hook",
        "-R",
        "-t",
        &view,
        "window-pane-changed",
    ])
}

/// Closes the agent view next to `explorer` by showing fresh help, keeping focus where it is.
pub(crate) fn close_view(server: &Tmux, explorer: &TmuxTarget) -> Result<()> {
    match view_pane(server, explorer)? {
        Some(view) => server.run(&[
            "switch-client",
            "-c",
            &view.tty,
            "-t",
            &open_panel(server, "help", &[])?.target_arg(),
        ]),
        None => Ok(()),
    }
}

struct ViewPane {
    id: String,
    tty: String,
}

fn view_pane(server: &Tmux, explorer: &TmuxTarget) -> Result<Option<ViewPane>> {
    let panes = server.query(&[
        "list-panes",
        "-t",
        explorer.as_str(),
        "-F",
        &format!("#{{{VIEW_OPTION}}}\t#{{pane_id}}\t#{{pane_tty}}"),
    ])?;
    panes
        .lines()
        .filter(|line| line.starts_with("1\t"))
        .map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
            [_, id, tty] => Ok(ViewPane {
                id: id.to_owned(),
                tty: tty.to_owned(),
            }),
            _ => bail!("invalid tmux pane line {line:?}"),
        })
        .next()
        .transpose()
}

#[cfg(test)]
mod tests;
