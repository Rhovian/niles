use super::super::{Control, DecisionResult, Permission, prepare_socket};
use crate::diagnostics::{self, Cause, Context, Operation};
use crate::harness::operations::InputDisposition;
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream, unix::OwnedWriteHalf};
use tokio::time::timeout;

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Reply<'a> {
    Input(InputDisposition),
    Permissions(Vec<&'a Permission>),
    Decision(DecisionResult),
}

pub(super) struct SocketPath(Utf8PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let context = || Context::session_only(self.0.as_str());
        if fs::remove_file(&self.0).is_err() {
            diagnostics::warn(Operation::AcpSocketCleanup, context(), Cause::Io);
        }
        if let Some(parent) = self.0.parent()
            && fs::remove_dir(parent).is_err()
        {
            diagnostics::warn(Operation::AcpSocketCleanup, context(), Cause::Io);
        }
    }
}
pub(super) fn bind(dir: &Utf8Path) -> Result<(UnixListener, SocketPath)> {
    let path = prepare_socket(dir)?;
    match fs::remove_file(&path) {
        Ok(()) => (),
        Err(err) if err.kind() == ErrorKind::NotFound => (),
        Err(err) => return Err(err.into()),
    }
    let listener = UnixListener::bind(&path)?;
    Ok((listener, SocketPath(path)))
}

pub(super) async fn read_control(stream: UnixStream) -> (Result<Control>, OwnedWriteHalf) {
    let (mut input, output) = stream.into_split();
    let mut bytes = Vec::new();
    let result = async {
        timeout(Duration::from_secs(10), input.read_to_end(&mut bytes)).await??;
        Ok(serde_json::from_slice(&bytes)?)
    }
    .await;
    (result, output)
}
pub(super) fn send_reply(reply: Option<OwnedWriteHalf>, result: Result<Reply<'_>>) -> Result<()> {
    if let Some(mut reply) = reply {
        let result: Result<Reply<'_>, String> = result.map_err(|err| format!("{err:#}"));
        // Snapshot while the responder is borrowed. A stalled reader must not
        // block another client's answer or cancellation in the window.
        let bytes = serde_json::to_vec(&result)?;
        drop(tokio::spawn(async move {
            let cause = match timeout(Duration::from_secs(10), reply.write_all(&bytes)).await {
                Ok(Ok(())) => return,
                Ok(Err(_)) => Cause::Io,
                Err(_) => Cause::Timeout,
            };
            diagnostics::warn(Operation::AcpSocketReply, Context::default(), cause);
        }));
    } else if let Err(err) = result {
        eprintln!("ACP command: {err:#}");
    }
    Ok(())
}
