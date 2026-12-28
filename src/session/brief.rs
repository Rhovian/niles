use super::sessions_dir;
use super::startup::startup_context;
use crate::agents::gateway::Route;
use crate::harness::Execution;
use crate::provenance::{Provenance, Selection};
use crate::skills::{Skill, SkillName};
use crate::store::{self, atomic_write};
use crate::telemetry::SessionLink;
use crate::util::{render_template, timestamp_id};
use crate::workspace_manifest::setup::Setup;
use crate::{agents, mux, workspace_manifest};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{env, fs};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provenance: Option<Provenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    pub id: String,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<Route>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<Execution>,
    pub entry_skill: SkillName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub created_at: chrono::DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<Utc>>,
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
    invocation: &agents::AgentInvocation,
    execution: Execution,
    skill: &Skill,
    source: Option<&workspace_manifest::setup::SetupFile>,
    selection: Selection,
) -> Result<ManagerSession> {
    let template = skill.primary_body()?;
    let agent = &invocation.spec;
    let now = Utc::now();
    let id = timestamp_id(&now);
    let dir = sessions_dir(workspace)?.join(&id);
    let path = dir.join("lead.md");
    let startup_context = startup_context(workspace)?;
    let body = render_entry_brief(agent, workspace, &dir, &startup_context, template, source)?;
    let meta = SessionMeta {
        provenance: Some(Provenance::new(selection, vec![skill.into()], &body)),
        setup: source.map(|file| file.setup.clone()),
        id: id.clone(),
        agent: agent.canonical(),
        route: invocation.route.clone(),
        execution: Some(execution),
        entry_skill: skill.name.clone(),
        agent_family: Some(agent.family().to_owned()),
        model: Some(agent.model().to_owned()),
        effort: agent.effort().map(str::to_owned),
        created_at: now,
        ended_at: None,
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
        session_link: execution.session_link(agent, &dir),
    };
    Ok(ManagerSession {
        meta,
        dir,
        brief: body,
    })
}

impl ManagerSession {
    // Lock before publishing even the brief. Prune can then distinguish an
    // abandoned preparation from a slow launch, including at --older-than 0.
    pub fn write_brief(&self) -> Result<fs::File> {
        let sessions = sessions_dir(&self.meta.workspace)?;
        fs::create_dir_all(&sessions).with_context(|| format!("failed to create {sessions}"))?;
        fs::create_dir(&self.dir).with_context(|| format!("failed to create {}", self.dir))?;
        let running = fs::File::open(&self.dir)
            .with_context(|| format!("failed to open lead session directory {}", self.dir))?;
        running
            .lock()
            .with_context(|| format!("failed to lock lead session directory {}", self.dir))?;
        atomic_write(&self.meta.brief, &self.brief)?;
        Ok(running)
    }

    pub fn publish(&mut self) -> Result<()> {
        self.meta.created_at = Utc::now();
        self.meta.write()
    }

    pub fn finish(self, outcome: Result<()>) -> Result<()> {
        match (outcome, self.meta.end()) {
            (Err(agent), Err(write)) => {
                Err(agent.context(format!("recording lead exit failed: {write:#}")))
            }
            (outcome, end) => outcome.and(end),
        }
    }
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

impl SessionMeta {
    fn write(&self) -> Result<()> {
        store::write_json(&session_meta_path(&self.workspace, &self.id)?, self)
    }

    pub(crate) fn end(mut self) -> Result<()> {
        self.ended_at = Some(Utc::now());
        self.write()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::session_dirs;
    use crate::test_support::{self, temp_dir, temp_test_path};

    #[test]
    fn session_meta_records_the_lead_pane() {
        let workspace = temp_dir("session-lead-pane");
        let mut meta = SessionMeta {
            setup: None,
            provenance: None,
            entry_skill: "lead".parse().unwrap(),
            id: "session".to_owned(),
            agent: "claude".to_owned(),
            agent_family: None,
            model: None,
            effort: None,
            created_at: Utc::now(),
            ended_at: None,
            workspace: workspace.to_path_buf(),
            brief: workspace.join("lead.md"),
            lead_pane: Some("%7".to_owned()),
            mux_socket: None,
            lead_launch: None,
            route: None,
            execution: None,
            session_link: None,
        };
        let file = session_meta_path(&workspace, &meta.id).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        meta.write().unwrap();

        let body = fs::read_to_string(&file).unwrap();
        assert!(body.contains("\"lead_pane\": \"%7\""), "{body}");

        // A session with no pane omits the field rather than writing a null nobody records.
        meta.lead_pane = None;
        meta.write().unwrap();
        let body = fs::read_to_string(&file).unwrap();
        assert!(!body.contains("lead_pane"), "{body}");

        let mut listed = session_dirs(&workspace).unwrap();
        test_support::remove_workspace(&workspace).unwrap();
        assert!(listed.next().is_none());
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
