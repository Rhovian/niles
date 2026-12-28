use super::registry;
use crate::agents;
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::session;
#[cfg(test)]
use crate::store::atomic_write;
use crate::telemetry::{BUCKET, Buckets};
use crate::worker::{snapshot::metadata_snapshot, usage};
use anyhow::{Context, Result};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Session {
    project: String,
    id: String,
    entry: bool,
    family: String,
    model: Option<String>,
    created_at: DateTime<Utc>,
    closed_at: Option<DateTime<Utc>>,
    buckets: Buckets,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'static str>,
}

const HISTORY: TimeDelta = TimeDelta::days(30);

pub(crate) fn collect_for(allows: impl Fn(&str) -> bool) -> Result<Vec<Session>> {
    let since = Utc::now()
        .checked_sub_signed(HISTORY)
        .context("telemetry history overflow")?
        .duration_trunc(BUCKET)?;
    let mut sessions = Vec::new();
    for entry in registry::entries()?
        .into_iter()
        .filter(|entry| allows(entry.name.as_str()))
    {
        sessions.extend(project(&entry, since)?);
    }
    Ok(sessions)
}

// A worker close can move a session between these reads. Like the local panel,
// one snapshot can miss or double-count it; refreshing replaces that cached snapshot.
fn project(entry: &registry::Entry, since: DateTime<Utc>) -> Result<Vec<Session>> {
    let make_session =
        |id,
         entry_session,
         agent: &str,
         created_at,
         (closed_at, buckets, target): (Option<DateTime<Utc>>, Buckets, Option<&'static str>)|
         -> Result<Session> {
            let (family, model) = agents::recorded_model(agent)?;
            Ok(Session {
                project: entry.name.as_str().to_owned(),
                id,
                entry: entry_session,
                family: family.to_owned(),
                model: model.map(str::to_owned),
                created_at,
                closed_at,
                buckets: buckets.since(since),
                target,
            })
        };
    let session::History {
        current: lead,
        past,
    } = session::history(&entry.path)?;
    let lead_server = if let Some(meta) = lead.as_ref().filter(|meta| meta.lead_pane.is_some()) {
        let owner = entry.live_owner().and_then(|owner| {
            owner
                .map(|server| {
                    super::windows::current_lead(server, &entry.name.session()?, &entry.path)
                        .map(|record| record.filter(|record| record.id == meta.id).map(|_| server))
                })
                .transpose()
                .map(Option::flatten)
        });
        diagnostics::observe_optional(
            Operation::RemoteTelemetry,
            DiagnosticContext::project(&entry.path),
            owner,
        )
    } else {
        None
    };
    let open = usage::collect_snapshots(
        metadata_snapshot(&entry.path)?
            .into_iter()
            .filter(|worker| worker.meta.is_some()),
        lead,
        lead_server,
    )?
    .into_iter()
    .map(|open| {
        let buckets = match open.usage {
            Some(usage) => usage.buckets,
            None => Buckets::default(),
        };
        make_session(
            open.id,
            open.entry,
            &open.agent,
            open.created_at,
            (
                None,
                buckets,
                open.target_unavailable.then_some("unavailable"),
            ),
        )
    });
    let closed = usage::closed_workers(&entry.path, since)?
        .into_iter()
        .chain(usage::historical_leads(past, since)?)
        .map(|closed| {
            make_session(
                closed.id,
                closed.entry,
                &closed.agent,
                closed.created_at,
                (closed.closed_at, closed.buckets, None),
            )
        });
    open.chain(closed).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::paths;
    use crate::telemetry::fixtures::{self, PI};
    use crate::test_support;
    use crate::test_support::telemetry::{archive, lead, pi_link, pi_transcript, write};
    use serde_json::json;
    use std::{collections::BTreeSet, fs};

    #[test]
    fn exports_latest_archived_and_superseded_usage_without_transcript_text() {
        let root = test_support::temp_test_path("telemetry-export");
        let entry = registry::Entry::fixture("demo", root.clone());
        fs::create_dir_all(&root).unwrap();
        let state = paths::project_dir(&root).unwrap();
        let transcript = root.join("transcript");
        let link = pi_link(&transcript);
        write(
            &transcript.join("session.jsonl"),
            &format!(
                "{}{}\n",
                PI,
                json!({"type":"message","timestamp":"2026-10-01T17:00:00Z","message":{"role":"user","content":"private prompt"}})
            ),
        );

        let old = root.join("old");
        let older = lead(&root, "2026-10-01T00:00:00Z", None, pi_link(&old));
        let opening = format!("# Niles start session\nsession_dir: {older}\n");
        write(&old.join("session.jsonl"), &pi_transcript(&opening));
        let latest = lead(&root, "2026-10-02T00:00:00Z", None, link.clone());
        let live = state.join("worker/impl/pi");
        let closed = archive(
            &root,
            "impl",
            "2026-10-01T00:00:00Z",
            "2026-10-03T00:00:00Z",
            Some(pi_link(&live)),
        );
        let brief = "# Niles worker brief\noriginal";
        write(&closed.join("brief.md"), brief);
        write(&live.join("session.jsonl"), &pi_transcript(brief));
        fs::rename(&live, closed.join("pi")).unwrap();
        write(&live.join("new.jsonl"), &PI.repeat(2));
        write(&closed.join("usage.json"), "{}"); // Legacy cache may already be wrong.
        archive(
            &root,
            "old",
            "2026-09-01T00:00:00Z",
            "2026-09-29T00:00:00Z",
            Some(link),
        );
        let since = "2026-09-30T00:00:00Z".parse().unwrap();
        let active = fs::File::open(&older).unwrap();
        active.try_lock().unwrap();
        let sessions = project(&entry, since).unwrap();
        assert!(!older.join("usage-v2.json").exists());
        drop(active);
        assert_eq!(sessions.len(), 3);
        assert!(sessions.iter().all(|s| s.entry == s.closed_at.is_none()));
        let tokens = |s: &Session| s.buckets.iter().map(|(_, n)| n).sum::<u64>();
        let total = fixtures::pi().total_tokens().unwrap();
        for session in &sessions {
            assert_eq!(session.project, "demo");
            assert_eq!(session.family, "pi");
            assert_eq!(session.model.as_deref(), Some("tencent/hy3"));
            assert_eq!(tokens(session), total);
        }
        fs::remove_dir_all(closed.join("pi")).unwrap();
        let clipped = project(&entry, "2026-10-01T12:00:00Z".parse().unwrap()).unwrap();
        assert_eq!(clipped.iter().map(tokens).collect::<Vec<_>>(), [140; 3]);
        assert!(older.join("usage-v2.json").is_file());
        let recent = project(&entry, "2026-10-02T12:00:00Z".parse().unwrap()).unwrap();
        assert_eq!(
            recent.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            [latest.file_name().unwrap(), "impl"]
        );
        assert!(
            recent
                .iter()
                .all(|session| session.buckets.iter().next().is_none())
        );
        let wire = serde_json::to_value(&sessions).unwrap();
        let keys = wire
            .as_array()
            .unwrap()
            .first()
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            keys,
            BTreeSet::from([
                "buckets",
                "closed_at",
                "created_at",
                "entry",
                "family",
                "id",
                "model",
                "project"
            ])
        );
        assert!(!wire.to_string().contains("private prompt"));
        assert!(!wire.to_string().contains(root.as_str()));
        atomic_write(latest.join("session.json"), "bad").unwrap();
        assert!(project(&entry, since).is_err());
        test_support::remove_workspace(&root).unwrap();
    }
}
