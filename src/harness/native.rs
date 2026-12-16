use super::{Adapter, Capabilities, Prompt, operations::InputDisposition};
use crate::mux::{self, Target};
use anyhow::Result;

/// Native CLIs expose prompt delivery without structured lifecycle negotiation.
pub(crate) struct NativeTui {
    pub(crate) target: Target,
}

impl Adapter for NativeTui {
    fn negotiate(&mut self) -> Result<Capabilities> {
        Ok(Capabilities::default())
    }
    fn prompt(&mut self, prompt: Prompt) -> Result<InputDisposition> {
        mux::backend().send_line(&self.target, &prompt.0)?;
        Ok(InputDisposition::Unconfirmed)
    }
}
