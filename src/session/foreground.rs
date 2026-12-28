use super::brief::prepare_manager_session;
use crate::harness::{Launch, acp};
use crate::workspace_manifest::WorkspaceManifest;
use crate::{agents, mux, skills, watch};
use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use std::process::{Command, ExitStatus, Stdio};

const SIGNAL_EXIT_LABEL: &str = "signal";

pub(super) async fn launch_foreground_agent(
    workspace: &Utf8Path,
    manifest: &WorkspaceManifest,
    agent: Option<&str>,
    launch: Launch,
) -> Result<()> {
    let agent = match agent {
        Some(agent) => {
            manifest.tiers.admit(agent).context("invalid --agent")?;
            agent
        }
        None => &manifest.entry_agent,
    };
    let mut invocation = agents::invocation(agent, agents::InvocationDefaults::Foreground)?;
    let primary = skills::resolve(&manifest.entry, workspace, &skills::global_dir()?)?;
    launch.qualify(&invocation)?;
    let mut prepared = prepare_manager_session(
        workspace,
        &invocation.spec,
        &manifest.entry,
        manifest.source.as_ref(),
        primary.primary_body()?,
    )?;
    prepared.meta.route = invocation.route.clone();
    prepared.meta.session_link = launch.session_link(&invocation.spec, &prepared.dir);
    invocation.pass_primary(&prepared.brief)?;
    if let Some(file) = &manifest.source {
        invocation.env.push((
            "NILES_SETUP".into(),
            format!("{}:{}", file.setup.origin, file.setup.name),
        ));
        eprintln!("setup: {file}");
    }
    invocation
        .env
        .extend(mux::environment().map(|(key, value)| (key.to_owned(), value.to_owned())));
    eprintln!("skill: {primary}");
    let _running = prepared.write_brief()?;
    launch.configure(&mut invocation, &prepared.dir, &prepared.brief, false)?;
    if launch.is_headless() {
        let (_watcher, nudges) = watch::start_headless(&prepared.dir, workspace)?;
        prepared.publish()?;
        let result = acp::run(&prepared.dir, entry_prompt(&prepared.dir), Some(nudges)).await;
        return prepared.finish(result);
    }
    if let Some(link) = &prepared.meta.session_link {
        invocation.args.extend(link.args());
    }
    invocation.args.push(entry_prompt(&prepared.dir));
    invocation.resolve_credential()?;
    let _watcher = watch::start(
        &prepared.dir,
        workspace,
        prepared.meta.lead_pane.as_deref(),
        invocation.spec.profile().composer,
    );
    prepared.publish()?;
    let status = run_foreground_process(
        workspace,
        invocation.binary,
        &invocation.args,
        &invocation.env,
    );
    prepared.finish(status.and_then(|status| {
        if status.success() {
            Ok(())
        } else {
            bail!(
                "foreground agent `{agent}` exited with {}",
                exit_code_label(status.code())
            )
        }
    }))
}

fn run_foreground_process(
    workspace: &Utf8Path,
    binary: &str,
    args: &[String],
    env: &[(String, String)],
) -> Result<ExitStatus> {
    let mut command = Command::new(binary);
    command
        .current_dir(workspace)
        .args(args)
        .envs(
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdin(Stdio::inherit())
        .status()
        .with_context(|| format!("failed to launch foreground agent `{binary}`"))
}

pub(crate) fn entry_prompt(dir: &Utf8Path) -> String {
    format!(
        "# Niles start session\nsession_dir: {dir}\n\n{}",
        skills::COMMANDS
    )
}

fn exit_code_label(code: Option<i32>) -> String {
    code.map(|code| code.to_string())
        .unwrap_or_else(|| SIGNAL_EXIT_LABEL.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_window::shell_quote;
    use crate::test_support::{temp_dir, write_executable_script};
    use camino::Utf8PathBuf;
    use std::fs;

    #[test]
    fn run_foreground_process_applies_cwd_and_env() {
        let root = temp_dir("foreground-process");
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let script = root.join("manager");
        let args_log = root.join("args.log");
        let pwd_log = root.join("pwd.log");
        let env_log = root.join("env.log");
        write_executable_script(
            &script,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\npwd > {}\nprintf '%s\\n' \"$NILES_FOREGROUND_ENV_TEST\" > {}\n",
                shell_quote(args_log.as_str()),
                shell_quote(pwd_log.as_str()),
                shell_quote(env_log.as_str()),
            ),
        );

        let args = ["--mode", "manager"].map(str::to_owned);
        let env = vec![(
            "NILES_FOREGROUND_ENV_TEST".to_owned(),
            "from-invocation".to_owned(),
        )];
        let status = run_foreground_process(&workspace, script.as_str(), &args, &env).unwrap();

        assert!(status.success());
        let args_body = fs::read_to_string(args_log).unwrap();
        assert_eq!(args_body, "--mode\nmanager\n");
        let expected = Utf8PathBuf::from_path_buf(fs::canonicalize(&workspace).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(pwd_log).unwrap().trim_end(),
            expected.as_str()
        );
        assert_eq!(
            fs::read_to_string(env_log).unwrap().trim_end(),
            "from-invocation"
        );
    }

    #[test]
    fn run_foreground_process_returns_nonzero_child_status() {
        let root = temp_dir("foreground-nonzero-status");
        let script = root.join("manager");
        write_executable_script(&script, "#!/bin/sh\nexit 42\n");

        assert_eq!(
            run_foreground_process(&root, script.as_str(), &[], &[])
                .unwrap()
                .code(),
            Some(42)
        );
    }

    #[test]
    fn entry_header_does_not_expand_replacement_values() {
        let prompt = entry_prompt(Utf8Path::new("/tmp/{dir}"));
        assert_eq!(
            prompt,
            "# Niles start session\nsession_dir: /tmp/{dir}\n\n`niles skills` lists skills; `niles agent skill <name>` loads one."
        );
    }
}
