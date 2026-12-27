use super::{
    registry::{self, Entry},
    windows::{LEAD_WINDOW, lead_record, matches_lead},
};
use crate::{
    mux::{self, Backend, LeadPane, OwnershipError},
    session,
};
use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Candidate {
    pub id: String,
    pub label: String,
}

pub(super) enum Resolution<T> {
    Owned(T),
    Ambiguous(Vec<Candidate>),
    Absent,
}

impl<T> Resolution<T> {
    pub(super) fn into_owner(self) -> Result<Option<T>> {
        match self {
            Self::Owned(owner) => Ok(Some(owner)),
            Self::Absent => Ok(None),
            Self::Ambiguous(_) => Err(OwnershipError::Ambiguous.into()),
        }
    }
}

pub(crate) struct Owner {
    pub server: &'static dyn Backend,
    pub live: Option<LiveLead>,
    pub lead: Result<Option<session::SessionMeta>>,
    pub contested: bool,
}

pub(crate) struct LiveLead {
    pub pane: LeadPane,
    pub candidate: Candidate,
}

enum Request<'a> {
    Start,
    Action(Option<&'a str>),
    Discover(Option<&'a str>),
}

impl Entry {
    pub(super) fn start_owner(&self) -> Result<Option<&'static dyn Backend>> {
        Ok(self
            .inspect(Request::Start)?
            .into_owner()?
            .map(|owner| owner.server))
    }

    pub(crate) fn resolve(&self, selection: Option<&str>) -> Result<Option<Owner>> {
        self.inspect(Request::Action(selection))?.into_owner()
    }

    pub(super) fn discover(&self, selection: Option<&str>) -> Result<Resolution<Owner>> {
        self.inspect(Request::Discover(selection))
    }

    fn inspect(&self, request: Request<'_>) -> Result<Resolution<Owner>> {
        let session = self.name.session()?;
        let target = self.window(LEAD_WINDOW)?;
        let saved = session::latest_lead(&self.path);
        // An unreadable record supplies no evidence for an owner. Keep the error in `saved`.
        let saved_meta = match &saved {
            Ok(meta) => meta.as_ref().filter(|meta| meta.ended_at.is_none()),
            Err(_) => None,
        };
        let recorded = saved_meta.and_then(|meta| {
            Some(mux::owner(
                meta.lead_pane.as_deref()?,
                meta.mux_socket.as_deref(),
            ))
        });
        let discovery = matches!(request, Request::Discover(_));
        let mut owners = Vec::new();
        let mut unavailable = None;
        for server in mux::connections()? {
            match server.project_session(&session) {
                Ok(Some(path)) if path == self.path.as_str() => owners.push(Owner::new(server)),
                Err(error)
                    if !discovery
                        || matches!(&recorded, Some(Ok(owner)) if mux::same_server(*owner, server)) =>
                {
                    unavailable = Some(error);
                }
                Ok(_) | Err(_) => {}
            }
        }
        if matches!(request, Request::Start) && unavailable.is_none() && owners.len() == 1 {
            return Ok(owners.pop().map_or(Resolution::Absent, Resolution::Owned));
        }

        let contested = owners.len() > 1;
        owners.retain_mut(|owner| match owner.server.lead_pane(&target) {
            Ok(pane) => {
                owner.live = pane.map(|pane| LiveLead {
                    candidate: self.candidate(owner.server, &pane),
                    pane,
                });
                true
            }
            Err(error) => {
                unavailable = Some(error);
                false
            }
        });
        let selection = match request {
            Request::Action(selection) | Request::Discover(selection) => selection,
            Request::Start => None,
        };
        let selected = if let Some(selection) = selection {
            if registry::find(self.name.as_str())?.as_ref() != Some(self) {
                return Err(OwnershipError::Unavailable).context("project registration changed");
            }
            let index = unique_owner(&owners, |owner| {
                owner
                    .live
                    .as_ref()
                    .is_some_and(|live| live.candidate.id == selection)
            });
            if index.is_none() && !discovery {
                return Err(OwnershipError::Unavailable).context("selected session has changed");
            }
            index
        } else {
            None
        };
        let verified = || {
            let meta = saved_meta?;
            if unavailable.is_some()
                && !meta.lead_pane.as_deref().is_some_and(|pane| {
                    mux::has_recorded_connection(pane, meta.mux_socket.as_deref())
                })
            {
                return None;
            }
            unique_owner(&owners, |owner| owner.matches(self, meta, true))
        };
        if let Some(index) = selected.or_else(verified) {
            let mut owner = owners.swap_remove(index).with_lead(self, saved, contested);
            owner.contested |= unavailable.is_some();
            return Ok(Resolution::Owned(owner));
        }
        if contested {
            return Ok(Resolution::Ambiguous(
                owners
                    .into_iter()
                    .filter_map(|owner| owner.live.map(|live| live.candidate))
                    .collect(),
            ));
        }
        if let Some(error) = unavailable {
            return Err(error.context(OwnershipError::Unavailable));
        }
        if let Some(owner) = owners.pop() {
            return Ok(Resolution::Owned(owner.with_lead(self, saved, false)));
        }
        if !matches!(request, Request::Start) {
            saved?;
        }
        if let Some(Err(error)) = recorded {
            return Err(error.context(OwnershipError::Unavailable));
        }
        Ok(Resolution::Absent)
    }

    fn candidate(&self, server: &dyn Backend, pane: &LeadPane) -> Candidate {
        let socket = server
            .recorded_socket_id()
            .unwrap_or_else(|| server.namespace());
        let id = Sha256::digest(format!(
            "{}\0{}\0{}\0{socket}\0{}",
            self.name.as_str(),
            self.path,
            server.binary(),
            pane.instance
        ));
        let label = format!(
            "{} {} · {}",
            server.binary(),
            socket
                .trim_start_matches("herdr://")
                .chars()
                .take(8)
                .collect::<String>(),
            pane.id
                .rsplit_once('/')
                .map_or(pane.id.as_str(), |(_, id)| id)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '%'))
                .take(24)
                .collect::<String>()
        );
        Candidate {
            id: hex::encode(id),
            label,
        }
    }
}

fn unique_owner(owners: &[Owner], matches: impl Fn(&Owner) -> bool) -> Option<usize> {
    let mut indices = owners
        .iter()
        .enumerate()
        .filter_map(|(index, owner)| matches(owner).then_some(index));
    indices.next().filter(|_| indices.next().is_none())
}

impl Owner {
    fn new(server: &'static dyn Backend) -> Self {
        Self {
            server,
            live: None,
            lead: Ok(None),
            contested: false,
        }
    }

    fn with_lead(
        mut self,
        entry: &Entry,
        saved: Result<Option<session::SessionMeta>>,
        contested: bool,
    ) -> Self {
        self.contested = contested;
        self.lead = saved.and_then(|meta| match (meta, &self.live) {
            (Some(meta), Some(live)) => {
                lead_record(self.server, &entry.path, &live.pane, meta, contested)
            }
            (None, _) | (_, None) => Ok(None),
        });
        self
    }

    fn matches(&self, entry: &Entry, meta: &session::SessionMeta, verified: bool) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| matches_lead(self.server, &entry.path, &live.pane, meta, verified))
    }
}
