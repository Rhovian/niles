//! Herdr 0.9.5, protocol 22. The CLI has no layout.apply/export subcommands.
//! https://github.com/herdrdev/herdr/blob/v0.9.5/src/api/schema.rs
use super::{Herdr, MIN_PROTOCOL, layout::Tags};
use crate::{agent_window::shell_quote, store, util};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8PathBuf;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reply<T> {
    Result(T),
    Error { code: String, message: String },
}

impl<T> Reply<T> {
    pub(super) fn result(self, method: &str) -> Result<T> {
        match self {
            Self::Result(value) => Ok(value),
            Self::Error { code, message } => bail!("Herdr {method} failed ({code}): {message}"),
        }
    }
}

impl Herdr {
    pub(crate) fn new(socket: Option<&OsStr>) -> Result<Self> {
        let path = match socket {
            Some(path) => {
                Utf8PathBuf::from(path.to_str().context("HERDR_SOCKET_PATH is not UTF-8")?)
            }
            None => util::home_dir()?.join(".niles/herdr.sock"),
        };
        ensure!(path.is_absolute(), "HERDR_SOCKET_PATH must be absolute");
        Ok(Self {
            namespace: format!(
                "herdr://{}/",
                hex::encode(Sha256::digest(path.as_str().as_bytes()))
            ),
            socket: path,
            managed: socket.is_none(),
            tags: Tags::default(),
        })
    }

    pub(super) fn command(&self) -> Command {
        let mut cmd = Command::new("herdr");
        cmd.env("HERDR_SOCKET_PATH", &self.socket);
        if self.managed {
            cmd.env("HERDR_SESSION", "niles").env(
                "HERDR_CONFIG_PATH",
                self.socket.with_extension("generated.toml"),
            );
        }
        cmd
    }

    /// Only an opening operation may start a server. A supplied socket belongs to its caller.
    pub(super) fn ensure_server(&self) -> Result<()> {
        if self.managed && !self.listening()? {
            let dir = self.socket.parent().context("missing socket directory")?;
            fs::create_dir_all(dir)?;
            let status = format!(
                "NILES_BACKEND=herdr HERDR_SOCKET_PATH={} {} status home",
                shell_quote(self.socket.as_str()),
                shell_quote(util::executable()?.as_str())
            );
            let config = format!(
                r#"onboarding = false
[update]
version_check = false
manifest_check = false
[ui]
sidebar_start_collapsed = true
sidebar_collapsed_mode = "hidden"
tab_bar_right = [{{type = "command", command = {}, interval_seconds = 2}}, {{type = "datetime", format = "%H:%M:%S"}}]
[session]
resume_agents_on_restore = false
"#,
                serde_json::to_string(&status)?
            );
            store::atomic_write(self.socket.with_extension("generated.toml"), config)?;
            // Unlike the interactive client, 'herdr server' stays in the foreground and
            // has no readiness fd. https://github.com/herdrdev/herdr/blob/v0.9.5/src/main.rs
            let mut child = self
                .command()
                .arg("server")
                .process_group(0)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .env_remove("NILES_AGENT_DIR")
                .env_remove("NILES_SETUP")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("failed to start herdr server")?;
            let started = Instant::now();
            while !self.listening()? {
                if let Some(status) = child.try_wait()? {
                    bail!(
                        "herdr server exited with {status} before opening {}",
                        self.socket
                    );
                }
                if started.elapsed() >= TIMEOUT {
                    child.kill()?;
                    child.wait()?;
                    bail!("herdr server did not open {}", self.socket);
                }
                thread::sleep(Duration::from_millis(20));
            }
            thread::spawn(move || child.wait());
        }
        #[derive(Deserialize)]
        struct Ping {
            protocol: u32,
        }
        let ping: Ping = self.call("ping", json!({}))?;
        ensure!(
            ping.protocol >= MIN_PROTOCOL,
            "Herdr 0.9.5 or later is required (server protocol {})",
            ping.protocol
        );
        Ok(())
    }

    pub(super) fn listening(&self) -> Result<bool> {
        match UnixStream::connect(&self.socket) {
            Ok(_) => Ok(true),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                Ok(false)
            }
            Err(e) => Err(e).with_context(|| format!("connecting to {}", self.socket)),
        }
    }

    pub(super) fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        Self::request(self.connect(method)?, method, params)?.result(method)
    }

    pub(super) fn connect(&self, method: &str) -> Result<UnixStream> {
        let stream = UnixStream::connect(&self.socket)
            .with_context(|| format!("Herdr {method} failed to connect to {}", self.socket))?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        Ok(stream)
    }

    pub(super) fn request<T: DeserializeOwned>(
        mut stream: UnixStream,
        method: &str,
        params: Value,
    ) -> Result<Reply<T>> {
        let mut frame = serde_json::to_vec(&json!({"id":"niles","method":method,"params":params}))?;
        frame.push(b'\n');
        stream.write_all(&frame)?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .with_context(|| format!("reading Herdr {method}"))?;
        #[derive(Deserialize)]
        struct Envelope<T> {
            id: String,
            #[serde(flatten)]
            reply: Reply<T>,
        }
        let response: Envelope<T> = serde_json::from_str(&line)
            .with_context(|| format!("invalid Herdr {method} response"))?;
        ensure!(
            response.id == "niles",
            "unexpected Herdr {method} response ID"
        );
        Ok(response.reply)
    }

    pub(super) fn action(&self, method: &str, params: Value) -> Result<()> {
        #[derive(Deserialize)]
        struct Ack {
            r#type: String,
        }
        let response: Ack = self.call(method, params)?;
        ensure!(
            response.r#type == "ok",
            "unexpected Herdr {method} result {}",
            response.r#type
        );
        Ok(())
    }
}
