use super::{
    Herdr,
    layout::{Info, Pane, Scroll},
    socket::TIMEOUT,
};
use crate::mux::{CursorPosition, format_capture, send};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fmt,
    io::{BufRead, BufReader},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::Stdio,
    str,
};

pub(super) struct Terminal<'a> {
    pub server: &'a Herdr,
    pub pane: &'a Pane,
}

impl fmt::Display for Terminal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.pane.pane_id)
    }
}

#[derive(Deserialize, Serialize)]
struct Point {
    row: u32,
    col: u16,
}

#[derive(Deserialize)]
struct End {
    cursor: Point,
    content_revision: u64,
}

impl Terminal<'_> {
    fn scroll(&self) -> Result<&Scroll> {
        self.pane
            .scroll
            .as_ref()
            .with_context(|| format!("Herdr has no scroll metrics for {self}"))
    }

    // pane.list has scroll metrics but no content sequence. Recheck the
    // geometry inside the interval pinned by copy_motion and selection.read.
    // https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/panes.rs#L234-L405
    fn check_viewport(&self) -> Result<()> {
        let current: Info = self
            .server
            .call("pane.get", json!({"pane_id":self.pane.pane_id}))?;
        ensure!(
            current.pane.terminal_id == self.pane.terminal_id
                && current.pane.scroll == self.pane.scroll,
            "Herdr viewport changed while reading {self}"
        );
        Ok(())
    }

    fn end(&self, revision: Option<u64>) -> Result<End> {
        let scroll = self.scroll()?;
        let last = scroll
            .viewport_rows
            .checked_sub(1)
            .context("empty Herdr viewport")?;
        let bottom = scroll
            .max_offset_from_bottom
            .checked_add(last)
            .context("invalid Herdr dimensions")?;
        self.server.call(
            "pane.copy_motion",
            json!({
                "pane_id": self.pane.pane_id, "motion": "line_end",
                "cursor": {"row": bottom, "col": 0}, "content_revision": revision
            }),
        )
    }

    // A recent read can include history for blank screen rows and is capped at 1000.
    // https://github.com/herdrdev/herdr/blob/v0.9.5/src/pane/terminal.rs#L3039-L3076
    pub fn rows(&self, history: Option<usize>) -> Result<String> {
        Ok(format_capture(&self.selection(&self.end(None)?, history)?))
    }

    fn selection(&self, end: &End, history: Option<usize>) -> Result<String> {
        self.check_viewport()?;
        let top = self.scroll()?.max_offset_from_bottom;
        let start = history.map_or(0, |n| top.saturating_sub(n));
        let text: Text = self.server.call(
            "pane.selection.read",
            json!({
                "pane_id": self.pane.pane_id, "anchor": {"row":start,"col":0},
                "cursor": end.cursor, "content_revision": end.content_revision
            }),
        )?;
        Ok(text.text)
    }

    pub fn composer(&self) -> Result<(String, CursorPosition)> {
        ensure!(
            self.scroll()?.offset_from_bottom == 0,
            "lead pane is scrolled up"
        );
        // Scrolling can change the visible read without changing the content
        // sequence. Absolute physical rows stay anchored to the live screen.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/pane/terminal.rs#L3094-L3101
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/pane/terminal.rs#L5882-L5902
        let end = self.end(None)?;
        let screen = self.selection(&end, Some(0))?;
        let cursor = self.cursor()?;
        self.check_viewport()?;
        self.end(Some(end.content_revision))?;
        Ok((screen, cursor))
    }

    fn cursor(&self) -> Result<CursorPosition> {
        // pane.read does not expose a cursor. The first observer frame ends
        // with Herdr's own absolute cursor anchor and visibility on Unix.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/client/terminal_sessions.rs#L130
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/protocol/render_ansi.rs#L665
        #[derive(Deserialize)]
        struct Frame {
            bytes: String,
            full: bool,
            height: usize,
        }
        let (reader, writer) = UnixStream::pair()?;
        reader.set_read_timeout(Some(TIMEOUT))?;
        let mut child = self
            .server
            .command()
            .args(["terminal", "session", "observe", &self.pane.terminal_id])
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .stderr(Stdio::null())
            .spawn()?;
        let mut line = String::new();
        let read = BufReader::new(reader).read_line(&mut line);
        child.kill()?;
        child.wait()?;
        read?;
        let frame: Frame = serde_json::from_str(&line).context("invalid Herdr terminal frame")?;
        ensure!(frame.full, "Herdr sent an incomplete first frame");
        ensure!(
            frame.height == self.scroll()?.viewport_rows,
            "Herdr viewport changed during observation"
        );
        let bytes = STANDARD.decode(frame.bytes)?;
        let text = str::from_utf8(&bytes)?;
        let mut parts = text.rsplit("\x1b[");
        // A scroll during just this frame hides the cursor without changing the revision.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/server/render_stream.rs#L593-L601
        ensure!(
            parts.next() == Some("?25h"),
            "Herdr cursor is hidden or unavailable"
        );
        let (row, col) = parts
            .next()
            .and_then(|s| s.strip_suffix('H'))
            .and_then(|s| s.split_once(';'))
            .context("missing Herdr cursor coordinates")?;
        let cell = |v: &str| {
            v.parse::<usize>()?
                .checked_sub(1)
                .context("invalid Herdr cursor coordinate")
        };
        Ok(CursorPosition {
            x: cell(col)?,
            y: cell(row)?,
            visible: true,
        })
    }
}

#[derive(Deserialize)]
struct Text {
    text: String,
}

impl send::Pane for Terminal<'_> {
    fn leave_copy_mode(&self) -> Result<()> {
        let _: Info = self.server.call(
            "pane.scroll",
            json!({"pane_id":self.pane.pane_id,"offset_from_bottom":0}),
        )?;
        Ok(())
    }
    fn capture_watched_lines(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Read {
            read: Text,
        }
        let result: Read = self.server.call(
            "pane.read",
            json!({"pane_id":self.pane.pane_id,"source":"recent","lines":send::SEND_WATCH_LINES}),
        )?;
        Ok(result.read.text)
    }
    fn paste_literal(&self, line: &str) -> Result<()> {
        self.server.action(
            "pane.send_text",
            json!({"pane_id":self.pane.pane_id,"text":line}),
        )
    }
    fn send_submit_key(&self) -> Result<()> {
        self.server.action(
            "pane.send_keys",
            json!({"pane_id":self.pane.pane_id,"keys":["Enter"]}),
        )
    }
}
