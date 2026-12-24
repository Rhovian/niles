use super::sessions_dir;
use super::startup::startup_context;
use crate::agents::gateway::Route;
use crate::skills::SkillName;
use crate::store::{self, atomic_write};
use crate::telemetry::SessionLink;
use crate::util::{read_dir_utf8_paths, render_template, timestamp_id};
use crate::workspace_manifest::setup::Setup;
use crate::{agents, mux, workspace_manifest};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{env, fs};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    pub id: String,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<Route>,
    pub entry_skill: SkillName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub created_at: chrono::DateTime<Utc>,
    pub workspace: Utf8PathBuf,
    pub brief: Utf8PathBuf,
    /// The pane the lead is running in, recorded once at session start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead_pane: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mux_socket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead_launch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_link: Option<SessionLink>,
}

pub(super) struct ManagerSession {
    pub meta: SessionMeta,
    pub dir: Utf8PathBuf,
    pub brief: String,
}

pub(super) fn prepare_manager_session(
    workspace: &Utf8Path,
    agent: &agents::AgentSpec,
    skill: &SkillName,
    source: Option<&workspace_manifest::setup::SetupFile>,
    template: &str,
) -> Result<ManagerSession> {
    let now = Utc::now();
    let id = timestamp_id(&now);
    let dir = sessions_dir(workspace)?.join(&id);
    let path = dir.join("lead.md");
    let startup_context = startup_context(workspace)?;
    let body = render_entry_brief(agent, workspace, &dir, &startup_context, template, source)?;
    let meta = SessionMeta {
        setup: source.map(|file| file.setup.clone()),
        id: id.clone(),
        agent: agent.canonical(),
        route: None,
        entry_skill: skill.clone(),
        agent_family: Some(agent.family().to_owned()),
        model: Some(agent.model().to_owned()),
        effort: agent.effort().map(str::to_owned),
        created_at: now,
        workspace: workspace.to_path_buf(),
        brief: path,
        lead_pane: mux::backend().current_pane()?,
        mux_socket: mux::backend().recorded_socket_id().map(str::to_owned),
        lead_launch: env::var_os(mux::LEAD_LAUNCH_ENV)
            .map(|value| {
                value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("invalid lead launch ID"))
            })
            .transpose()?,
        session_link: agents::session_link(agent.family(), &dir),
    };
    Ok(ManagerSession {
        meta,
        dir,
        brief: body,
    })
}

impl ManagerSession {
    pub fn write(&self) -> Result<()> {
        fs::create_dir_all(&self.dir).with_context(|| format!("failed to create {}", self.dir))?;
        atomic_write(&self.meta.brief, &self.brief)?;
        write_session_meta(&self.meta.workspace, &self.meta)
    }
}

pub(super) fn write_session_meta(workspace: &Utf8Path, meta: &SessionMeta) -> Result<()> {
    let meta_path = session_meta_path(workspace, &meta.id)?;
    store::write_json(&meta_path, meta)
}

fn render_entry_brief(
    agent: &agents::AgentSpec,
    workspace: &Utf8Path,
    dir: &Utf8Path,
    startup_context: &str,
    template: &str,
    source: Option<&workspace_manifest::setup::SetupFile>,
) -> Result<String> {
    let manifest_path = match source {
        Some(file) => file.path().to_owned(),
        None => workspace_manifest::manifest_path(workspace, None)?,
    };
    Ok(render_template(
        template,
        &[
            ("{workspace}", workspace.as_str()),
            ("{agent}", &agent.canonical()),
            ("{dir}", dir.as_str()),
            ("{manifest}", manifest_path.as_str()),
            ("{startup_context}", startup_context),
        ],
    ))
}

fn session_meta_path(workspace: &Utf8Path, id: &str) -> Result<Utf8PathBuf> {
    Ok(sessions_dir(workspace)?.join(id).join("session.json"))
}

pub(crate) fn live_lead(workspace: &Utf8Path) -> Result<Option<SessionMeta>> {
    let Some(pane) = mux::backend().current_pane()? else {
        return Ok(None);
    };
    Ok(latest_lead(workspace)?.filter(|meta| {
        meta.lead_pane.as_deref() == Some(&pane)
            && meta
                .mux_socket
                .as_deref()
                .is_none_or(|id| mux::backend().recorded_socket_id() == Some(id))
    }))
}

pub(crate) fn latest_lead(workspace: &Utf8Path) -> Result<Option<SessionMeta>> {
    lead_matching(workspace, None, |_| true)
}

pub(crate) fn lead_matching(
    workspace: &Utf8Path,
    before: Option<&str>,
    matches: impl Fn(&SessionMeta) -> bool,
) -> Result<Option<SessionMeta>> {
    for dir in read_dir_utf8_paths(&sessions_dir(workspace)?)?
        .into_iter()
        .rev()
        .filter(|dir| {
            dir.is_dir()
                && before.is_none_or(|before| dir.file_name().is_some_and(|id| id < before))
        })
    {
        match read_session_meta(&dir) {
            Ok(Some(meta)) if matches(&meta) => return Ok(Some(meta)),
            Err(error) if before.is_none() => return Err(error),
            // An unreadable historical record cannot establish the live pane's identity.
            Ok(_) | Err(_) => {}
        }
    }
    Ok(None)
}

pub(crate) fn read_session_meta(dir: &Utf8Path) -> Result<Option<SessionMeta>> {
    let meta: Option<SessionMeta> = store::read_optional_json(&dir.join("session.json"))?;
    if let Some(meta) = &meta {
        ensure!(
            Some(meta.id.as_str()) == dir.file_name(),
            "session id does not match directory {dir}"
        );
    }
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{self, temp_dir, temp_test_path};

    #[test]
    fn session_meta_records_the_lead_pane() {
        let workspace = temp_dir("session-lead-pane");
        let mut meta = SessionMeta {
            setup: None,
            entry_skill: "lead".parse().unwrap(),
            id: "session".to_owned(),
            agent: "claude".to_owned(),
            agent_family: None,
            model: None,
            effort: None,
            created_at: Utc::now(),
            workspace: workspace.to_path_buf(),
            brief: workspace.join("lead.md"),
            lead_pane: Some("%7".to_owned()),
            mux_socket: None,
            lead_launch: None,
            route: None,
            session_link: None,
        };
        let file = session_meta_path(&workspace, &meta.id).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        write_session_meta(&workspace, &meta).unwrap();

        let body = fs::read_to_string(&file).unwrap();
        assert!(body.contains("\"lead_pane\": \"%7\""), "{body}");

        // A session with no pane omits the field rather than writing a null nobody records.
        meta.lead_pane = None;
        write_session_meta(&workspace, &meta).unwrap();
        let body = fs::read_to_string(&file).unwrap();
        assert!(!body.contains("lead_pane"), "{body}");

        test_support::remove_workspace(&workspace).unwrap();
    }

    #[test]
    fn lead_brief_render_fills_every_placeholder() {
        let workspace = temp_test_path("brief-{dir}-render");
        let dir = workspace.join(".niles/sessions/test-session");
        let agent = agents::AgentSpec::parse("codex:gpt-5.5:xhigh").unwrap();

        let body = render_entry_brief(
            &agent,
            &workspace,
            &dir,
            "worker: none",
            "{manifest}\n{workspace}\n{agent}\n{dir}\n{startup_context}\n{unknown}",
            None,
        )
        .unwrap();

        assert_eq!(
            body,
            format!(
                "{}\n{workspace}\ncodex:gpt-5.5:xhigh\n{dir}\nworker: none\n{{unknown}}",
                workspace_manifest::manifest_path(&workspace, None).unwrap()
            )
        );
    }
}
