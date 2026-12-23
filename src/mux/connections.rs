use super::{Backend, backend, selected};
use crate::{config::user, herdr::Herdr, tmux::Tmux};
use anyhow::{Context, Result, ensure};
use std::{iter, sync::OnceLock};

static SERVERS: OnceLock<Servers> = OnceLock::new();

struct Servers {
    tmux: Vec<Tmux>,
    herdr: Vec<Herdr>,
}

fn configured() -> Result<&'static Servers> {
    if SERVERS.get().is_none() {
        let config = user::FileConfig::load(&user::path()?)?;
        let mut herdr = vec![Herdr::new(None)?];
        for path in config.herdr.sockets {
            let server = Herdr::new(Some(path.as_std_path().as_os_str()))?;
            if herdr
                .iter()
                .all(|existing| existing.socket != server.socket)
            {
                herdr.push(server);
            }
        }
        let mut tmux = Vec::<Tmux>::new();
        for path in config.tmux.sockets {
            let server = Tmux::new(path)?;
            if tmux
                .iter()
                .all(|existing| existing.recorded_socket_id() != server.recorded_socket_id())
            {
                tmux.push(server);
            }
        }
        // Concurrent requests can initialize the same catalog.
        drop(SERVERS.set(Servers { tmux, herdr }));
    }
    SERVERS
        .get()
        .context("multiplexer connections not initialized")
}

pub(crate) fn tmux_connections() -> Result<impl Iterator<Item = &'static dyn Backend>> {
    let ambient = &selected().tmux;
    Ok(iter::once(ambient as &dyn Backend).chain(
        configured()?
            .tmux
            .iter()
            .filter(move |server| server.recorded_socket_id() != ambient.recorded_socket_id())
            .map(|server| server as &dyn Backend),
    ))
}

pub(crate) fn connections() -> Result<impl Iterator<Item = &'static dyn Backend>> {
    let servers = configured()?;
    let inherited = selected().herdr.as_ref().filter(|server| {
        servers
            .herdr
            .iter()
            .all(|existing| existing.socket != server.socket)
    });
    Ok(tmux_connections()?.chain(
        servers
            .herdr
            .iter()
            .chain(inherited)
            .map(|server| server as &dyn Backend),
    ))
}

pub(crate) fn owner(record: &str, socket_id: Option<&str>) -> Result<&'static dyn Backend> {
    if !record.starts_with("herdr://") {
        return match socket_id {
            Some(id) if selected().tmux.recorded_socket_id() != Some(id) => tmux_connections()?
                .find(|server| server.recorded_socket_id() == Some(id))
                .context("recorded target belongs to an unconfigured tmux socket"),
            _ => Ok(&selected().tmux),
        };
    }
    ensure!(
        socket_id.is_none(),
        "conflicting recorded multiplexer ownership"
    );
    if record.starts_with(backend().namespace()) && !backend().namespace().is_empty() {
        return Ok(backend());
    }
    connections()?
        .find(|server| !server.namespace().is_empty() && record.starts_with(server.namespace()))
        .context("recorded target belongs to an unconfigured Herdr socket")
}
