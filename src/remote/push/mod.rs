use super::chat::{Chat, Destination};
use super::feed::{Follower, mobile_text};
use super::oidc::Principal;
use super::{ApiError, AppState, Grants, POLL, Session, Source, Verifier, blocking};
use crate::diagnostics::{self, Cause, Context, Operation};
use crate::harness::{Execution, acp};
use crate::projects::{navigation::PushSessions, status::ForegroundSession};
use crate::telemetry::transcript::{TextRole, TranscriptIssue, TranscriptSource};
use crate::util;
use anyhow::{Context as _, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use isahc::HttpClient;
use isahc::config::{Configurable, RedirectPolicy};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use std::{io, mem};
use tokio::time::{self, MissedTickBehavior};
use web_push::{IsahcWebPushClient, WebPushClient, WebPushError};

mod store;
pub(crate) use store::Store;
pub(super) use store::{DeviceId, Subscription};
#[cfg(test)]
mod tests;

const SEND_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn init(subject: &str) -> Result<()> {
    Store::create(util::home_dir()?.join(".niles/remote"), subject)?;
    eprintln!("Web Push initialized; restart niles remote to enable notifications");
    Ok(())
}
pub(super) async fn vapid(State(state): State<AppState>) -> Result<Response, ApiError> {
    let Some(store) = state.push else {
        return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    Ok(Json(serde_json::json!({"public_key": store.public_key()?})).into_response())
}
pub(super) async fn subscribe(
    State(state): State<AppState>,
    Extension(grants): Extension<Arc<Grants>>,
    Json(registration): Json<store::Registration>,
) -> Result<StatusCode, ApiError> {
    let Some(store) = state.push else {
        return Ok(StatusCode::SERVICE_UNAVAILABLE);
    };
    blocking(move || {
        store.save(
            grants.principal.clone(),
            registration.subscription,
            registration.host,
        )
    })
    .await?;
    Ok(StatusCode::OK)
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Reason {
    Waiting,
    OperatorMessage,
    Permission,
}
impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::Waiting => "Agent waiting for your input",
            Self::OperatorMessage => "Operator sent a message",
            Self::Permission => "Agent requests permission",
        }
    }
}
struct Observed {
    follower: Result<Follower>,
    waiting: bool,
    pending: Vec<Pending>,
}
// Interactive Claude 2.1.312, Codex 0.165.0 and Pi 1.4.0 persist different
// surrounding whitespace; all normalize pasted CRLF to LF. Keep interior spacing.
fn echoed_text(text: &str) -> String {
    text.trim().replace("\r\n", "\n")
}
struct Pending {
    id: uuid::Uuid,
    text: String,
    sender: Sender,
}
pub(super) struct Notification {
    pub(super) session: Destination,
    pub(super) reason: Reason,
    excluded: Option<Sender>,
}
impl Notification {
    fn includes(&self, device: &store::Device, verifier: &Verifier) -> bool {
        let access = if self.reason == Reason::Permission {
            super::Operate
        } else {
            super::Read
        };
        verifier.allows(&device.principal, &self.session.project, access)
            && !self
                .excluded
                .as_ref()
                .is_some_and(|sender| device.is_sender(sender))
    }
}
#[derive(Clone)]
pub(super) struct Sender {
    pub principal: Principal,
    pub device: DeviceId,
}
#[derive(Default)]
pub(super) struct Observer(Mutex<Tracker>);
impl Observer {
    fn lock(&self) -> Result<MutexGuard<'_, Tracker>> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("push observer poisoned"))
    }
    pub(super) fn prepare(&self, chat: &Chat, text: &str, sender: Sender) -> Result<uuid::Uuid> {
        let mut tracker = self.lock()?;
        let id = uuid::Uuid::new_v4();
        let session = chat
            .status
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("push receipt requires a lead session"))?;
        let observed = tracker.observe(session, Ok(chat.transcript.clone()));
        if observed.follower.is_ok() {
            observed.pending.push(Pending {
                id,
                text: echoed_text(text),
                sender,
            });
        }
        Ok(id)
    }
    pub(super) fn cancel(&self, id: uuid::Uuid) -> Result<()> {
        for observed in self.lock()?.sessions.values_mut() {
            observed.pending.retain(|pending| pending.id != id);
        }
        Ok(())
    }
}
#[derive(Default)]
struct Tracker {
    sessions: HashMap<String, Observed>,
    notifications: Vec<Notification>,
    // web-push 0.11.0 message.rs set_topic replaces queued messages, but
    // cannot tell us whether a previous poll already sent this permission.
    permissions: HashMap<String, HashSet<String>>,
}
impl Tracker {
    fn observe(&mut self, session: &Session, source: Result<TranscriptSource>) -> &mut Observed {
        let observed = self
            .sessions
            .entry(session.id.clone())
            .or_insert_with(|| Observed {
                follower: Ok(Follower::default()),
                waiting: false,
                pending: Vec::new(),
            });
        if let Ok(follower) = &mut observed.follower {
            let turns = source.and_then(|source| follower.read_new(&source));
            diagnostics::observe_result(
                Operation::PushTranscript,
                Context::session_only(&session.id),
                &turns,
            );
            match turns {
                Ok(turns) => {
                    for text in turns
                        .into_iter()
                        .filter(|turn| turn.role == TextRole::User)
                        .filter_map(mobile_text)
                    {
                        let text = echoed_text(&text);
                        let index = observed
                            .pending
                            .iter()
                            .position(|pending| pending.text == text);
                        self.notifications.push(Notification {
                            session: session.into(),
                            reason: Reason::OperatorMessage,
                            excluded: index.map(|index| observed.pending.remove(index).sender),
                        });
                    }
                }
                // Launch evidence can recover. Retry discovery with a fresh baseline.
                Err(error) if error.is::<TranscriptIssue>() || error.is::<io::Error>() => {
                    observed.follower = Ok(Follower::default());
                    observed.pending.clear();
                }
                Err(error) => {
                    // Invalid transcript state stops this session's observation, as SSE does.
                    observed.follower = Err(error);
                    observed.pending.clear();
                }
            }
        }
        if session.waiting && !observed.waiting {
            self.notifications.push(Notification {
                session: session.into(),
                reason: Reason::Waiting,
                excluded: None,
            });
        }
        observed.waiting = session.waiting;
        observed
    }
    fn changes(&mut self, records: &[ForegroundSession]) -> Vec<Notification> {
        let mut current = HashSet::new();
        for record in records {
            let session = Session::from_record(record);
            self.observe(&session, Chat::lead(record).map(|chat| chat.transcript));
            current.insert(session.id);
        }
        self.sessions.retain(|id, _| current.contains(id));
        mem::take(&mut self.notifications)
    }
}
pub(super) fn poll(
    observer: &Observer,
    source: impl FnOnce() -> Result<PushSessions>,
) -> Result<Vec<Notification>> {
    // Enumeration and reconciliation must both precede the next sender receipt.
    let mut tracker = observer.lock()?;
    let sessions = source()?;
    let mut leads = Vec::new();
    for lead in &sessions.leads {
        if lead.meta.execution.is_some_and(Execution::allows_attention) {
            let dir = lead
                .meta
                .brief
                .parent()
                .context("lead brief has no parent")?;
            leads.push((Destination::from(&Session::from_record(lead)), dir, None));
        }
    }
    let mut previous = mem::take(&mut tracker.permissions);
    let mut changes = tracker.changes(&sessions.leads);
    drop(tracker);

    let workers = sessions.workers.iter().map(|w| {
        (
            Destination::worker(&w.project, &w.id, w.generation),
            w.dir.as_path(),
            Some(w.generation),
        )
    });
    let mut current = HashMap::new();
    for (session, dir, generation) in leads.into_iter().chain(workers) {
        let seen = previous.entry(session.id.clone()).or_default();
        let requests = acp::permissions(dir, generation);
        diagnostics::observe_result(
            Operation::PushPermissions,
            Context::session_only(&session.id),
            &requests,
        );
        match requests {
            Ok(requests) => {
                let instances: HashSet<_> = requests.into_iter().map(|r| r.instance).collect();
                for _ in instances.difference(seen) {
                    changes.push(Notification {
                        session: session.clone(),
                        reason: Reason::Permission,
                        excluded: None,
                    });
                }
                current.insert(session.id, instances);
            }
            Err(_) => {
                // A runner can exit mid-reply. Preserve its receipts until
                // the next successful observation without dropping other chats.
                current.insert(session.id, mem::take(seen));
            }
        }
    }
    observer.lock()?.permissions = current;
    Ok(changes)
}

pub(super) async fn watch(
    source: Source,
    store: Arc<Store>,
    observer: Arc<Observer>,
    verifier: Arc<Verifier>,
) -> Result<()> {
    let client = IsahcWebPushClient::from(
        HttpClient::builder()
            .timeout(SEND_TIMEOUT)
            .redirect_policy(RedirectPolicy::None)
            .build()?,
    );
    let mut timer = time::interval(POLL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let source = source.clone();
        let observer = observer.clone();
        let notifications = blocking(move || poll(&observer, || source())).await?;
        for notification in notifications {
            let list_store = store.clone();
            for device in blocking(move || list_store.subscriptions()).await? {
                if !notification.includes(&device, &verifier) {
                    continue;
                }
                let session = &notification.session;
                let message = store.message(
                    &device.subscription,
                    &device.payload(session, notification.reason)?,
                    device.topic(session)?,
                )?;
                finish_delivery(&store, &device.subscription, client.send(message).await)?;
            }
        }
    }
}
fn finish_delivery(
    store: &Store,
    subscription: &Subscription,
    result: Result<(), WebPushError>,
) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(WebPushError::EndpointNotFound(_) | WebPushError::EndpointNotValid(_)) => {
            store.prune(subscription)
        }
        Err(_) => {
            diagnostics::warn(Operation::PushDelivery, Context::default(), Cause::Other);
            Ok(())
        }
    }
}
