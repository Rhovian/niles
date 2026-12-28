use super::transcript::TranscriptIssue;
use super::{SessionFailure, SessionLink, SessionState, StopReason, Turn, TurnState, Usage};
#[cfg(test)]
use crate::store::atomic_write;
use crate::watch::{self, Delay};
use SessionState::{Starting, Unknown, Waiting, Working};
use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::{DateTime, TimeDelta, Utc};

pub(crate) struct SessionRecord {
    pub(crate) turn: Option<Turn>,
    pub(crate) usage: Option<Usage>,
}

/// Why a due check-in reports `blocked:` for the worker instead of nudging about it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Blocker {
    Refused(SessionFailure),
    NoRecord,
    Transcript(TranscriptIssue),
}

pub(crate) struct ResolvedSession {
    pub(crate) state: SessionState,
    pub(crate) blocker: Result<Option<Blocker>>,
    pub(crate) usage: Option<Usage>,
}

impl ResolvedSession {
    pub(super) fn transcript_failure(error: anyhow::Error) -> Self {
        Self {
            state: Unknown,
            blocker: error
                .downcast::<TranscriptIssue>()
                .map(|issue| Some(Blocker::Transcript(issue))),
            usage: None,
        }
    }

    pub(crate) fn transcript_error(&self) -> Option<String> {
        match &self.blocker {
            Err(err) => Some(format!("failed to read activity: {err:#}")),
            Ok(Some(Blocker::Transcript(error))) => Some(error.to_string()),
            Ok(Some(Blocker::NoRecord | Blocker::Refused(_)) | None) => None,
        }
    }
}

pub(crate) fn initial_deadline(
    created_at: DateTime<Utc>,
    delay: Option<Delay>,
) -> Result<DateTime<Utc>> {
    let delay = match delay {
        Some(delay) => delay.duration(),
        None => watch::DEFAULT_DELAY,
    };
    created_at
        .checked_add_signed(TimeDelta::from_std(delay)?)
        .context("initial deadline overflow")
}

pub(crate) fn resolve_session(
    link: Option<&SessionLink>,
    workspace: &Utf8Path,
    needle: &super::transcript::Opening,
    created_at: DateTime<Utc>,
    starting_until: DateTime<Utc>,
    now: DateTime<Utc>,
    process_activity: impl FnOnce(Option<DateTime<Utc>>) -> Result<Option<bool>>,
) -> Result<ResolvedSession> {
    let record = match link
        .map(|link| {
            super::with_transcript(link, workspace, needle, created_at, |reader| {
                reader.session(workspace)
            })
        })
        .transpose()
    {
        Ok(record) => record.flatten(),
        Err(error) => return Ok(ResolvedSession::transcript_failure(error)),
    };
    let (turn, usage) = match record {
        Some(record) => (record.turn, record.usage),
        None => (None, None),
    };
    let started_at = turn.as_ref().and_then(|turn| turn.started_at);
    let (state, blocker) = match turn.map(|turn| turn.state) {
        Some(TurnState::Idle(StopReason::Error(failure))) => {
            (Waiting, Some(Blocker::Refused(failure)))
        }
        Some(TurnState::Running) if matches!(link, Some(SessionLink::Acp { .. })) => {
            (Working, None)
        }
        Some(TurnState::RequiresAction) => (SessionState::NeedsAttention, None),
        Some(TurnState::Idle(_))
            if started_at.is_none() || matches!(link, Some(SessionLink::Acp { .. })) =>
        {
            (Waiting, None)
        }
        Some(state @ (TurnState::Running | TurnState::Idle(_))) => (
            match process_activity(if matches!(state, TurnState::Idle(_)) {
                started_at
            } else {
                None
            })? {
                Some(true) => Working,
                Some(false) => Waiting,
                None => Unknown,
            },
            None,
        ),
        None if now < starting_until => (Starting, None),
        None => (Unknown, Some(Blocker::NoRecord)),
    };
    Ok(ResolvedSession {
        state,
        blocker: Ok(blocker),
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::transcript::Opening;
    use crate::test_support::{at, temp_test_path};
    use std::fs;
    #[test]
    fn session_lifecycle_requires_turn_evidence_deadline_and_liveness() {
        assert!(initial_deadline(DateTime::<Utc>::MAX_UTC, None).is_err());
        let dir = temp_test_path("session-lifecycle");
        fs::create_dir_all(&dir).unwrap();
        let link = SessionLink::Pi {
            session_dir: dir.clone(),
        };
        let path = dir.join("session.jsonl");
        let resolve = |now, alive| {
            let session = resolve_session(
                Some(&link),
                &dir,
                &Opening::Lead(dir.clone()),
                at(1000),
                at(1300),
                at(now),
                |since| {
                    assert_eq!(since, None);
                    Ok(alive)
                },
            )
            .unwrap();
            (session.state, session.blocker.unwrap())
        };
        assert_eq!(resolve(1299, Some(true)), (Starting, None));
        assert_eq!(
            resolve(1300, Some(true)),
            (Unknown, Some(Blocker::NoRecord))
        );
        assert_eq!(Unknown.displayed(), Waiting);
        atomic_write(&path, concat!(r#"{"type":"message","timestamp":"1970-01-01T00:16:40Z","message":{"role":"user"}}"#, "\n")).unwrap();
        let duplicate = dir.join("duplicate.jsonl");
        fs::copy(&path, &duplicate).unwrap();
        assert_eq!(
            resolve(100000, Some(true)),
            (
                Unknown,
                Some(Blocker::Transcript(TranscriptIssue::Ambiguous))
            )
        );
        fs::remove_file(duplicate).unwrap();
        assert_eq!(resolve(100000, Some(true)), (Working, None));
        assert_eq!(resolve(100000, Some(false)), (Waiting, None));
        assert_eq!(resolve(100000, None), (Unknown, None));
        atomic_write(&path, concat!(r#"{"type":"message","timestamp":"1970-01-01T00:16:40Z","message":{"role":"user"}}"#, "\n",
            r#"{"type":"message","timestamp":"1970-01-01T00:17:00Z","message":{"role":"assistant","stopReason":"stop"}}"#, "\n")).unwrap();
        for (pending, expected) in [
            (Some(true), Working),
            (Some(false), Waiting),
            (None, Unknown),
        ] {
            let session = resolve_session(
                Some(&link),
                &dir,
                &Opening::Lead(dir.clone()),
                at(1000),
                at(1300),
                at(2000),
                |since| {
                    assert_eq!(since, Some(at(1000)));
                    Ok(pending)
                },
            )
            .unwrap();
            assert_eq!(session.state, expected);
            assert!(session.blocker.unwrap().is_none());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
