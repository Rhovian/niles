use super::chat::{Chat, Input, Lookup};
use super::oidc::Principal;
use super::{ApiError, blocking, push};
use crate::harness::{
    Harness, Prompt,
    acp::{Decision, DecisionResult},
};
use crate::mux::{Backend, Target};
use anyhow::{Result, ensure};
use axum::Json;
use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::Arc;

pub(super) const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Message {
    text: MessageText,
    sender_device: Option<push::DeviceId>,
}

impl Message {
    pub(super) fn from_text(text: String) -> Result<Self> {
        Ok(Self {
            text: text.try_into()?,
            sender_device: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
struct MessageText(String);

impl TryFrom<String> for MessageText {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        ensure!(!text.trim().is_empty(), "message must not be blank");
        ensure!(
            !text.contains(['\x1b', '\0']),
            "message cannot contain ESC or NUL: bracketed paste and process arguments cannot carry them"
        );
        Ok(Self(text))
    }
}

pub(super) struct Sender {
    pub principal: Principal,
    pub observer: Arc<push::Observer>,
}

pub(super) fn send(
    chat: Option<Chat>,
    Json(message): Json<Message>,
    sender: Option<Sender>,
) -> Result<StatusCode> {
    let Some(chat) = chat else {
        return Ok(StatusCode::NOT_FOUND);
    };
    let delivery = deliver(chat, message, sender, |server, target, text| {
        server.send_line(target, text)
    })?;
    Ok(match delivery {
        Delivery::Sent => StatusCode::OK,
        Delivery::PaneUnavailable => StatusCode::SERVICE_UNAVAILABLE,
    })
}

pub(super) async fn decide(lookup: Lookup, decision: Decision) -> Result<StatusCode, ApiError> {
    Ok(blocking(move || {
        let Some(chat) = lookup()? else {
            return Ok(StatusCode::NOT_FOUND);
        };
        let Some(Input::Runner(runner)) = chat.input()? else {
            return Ok(StatusCode::CONFLICT);
        };
        Ok(match runner.decide(decision)? {
            DecisionResult::Answered => StatusCode::OK,
            DecisionResult::Stale => StatusCode::CONFLICT,
            DecisionResult::UnknownOption => StatusCode::UNPROCESSABLE_ENTITY,
        })
    })
    .await?)
}

#[derive(Debug)]
pub(super) enum Delivery {
    Sent,
    PaneUnavailable,
}

pub(super) fn deliver(
    session: Chat,
    message: Message,
    sender: Option<Sender>,
    paste: impl FnOnce(&dyn Backend, &Target, &str) -> Result<()>,
) -> Result<Delivery> {
    let origin = match (sender, message.sender_device) {
        (Some(sender), Some(device)) => Some((
            sender.observer,
            push::Sender {
                principal: sender.principal,
                device,
            },
        )),
        _ => None,
    };
    let Some(target) = session.input()? else {
        return Ok(Delivery::PaneUnavailable);
    };
    let receipt = match origin {
        Some((observer, sender)) => Some((
            observer.prepare(&session, &message.text.0, sender)?,
            observer,
        )),
        None => None,
    };
    // Publish the receipt before delivery and release the observer lock during I/O.
    let result = match target {
        Input::Runner(runner) => Harness::negotiate(runner)
            .and_then(|mut harness| harness.prompt(Prompt(message.text.0)))
            .map(drop),
        Input::Pane(server, pane) => paste(server, pane, &message.text.0),
    };
    if result.is_err()
        && let Some((id, observer)) = receipt
    {
        observer.cancel(id)?;
    }
    result?;
    Ok(Delivery::Sent)
}
