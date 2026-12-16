use crate::agents::{AgentSpec, gateway};
use crate::util::{self, current_dir_utf8, find_on_path};
use crate::workspace_manifest::setup::SetupSelection;
use crate::{build_info, herdr, mux, tmux, workspace_manifest};
use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod service;

const UNKNOWN_SOURCE_METADATA: &str = "unknown";
const SOURCE_DIFFERS: &str = "unknown (source HEAD differs from binary build)";
const MAGPIE_TESTED_VERSION: &str = "0.1.6636";

pub(crate) fn doctor(selection: Option<&SetupSelection>) -> Result<()> {
    let workspace = current_dir_utf8()?;
    println!("binary: niles {}", build_info::CLAP_VERSION);
    println!("version: {}", build_info::VERSION);
    println!("git_hash: {}", build_info::GIT_HASH);
    println!("built_at: {}", build_info::BUILD_TIMESTAMP);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Err(error) = service::print_status() {
        println!("remote service: unavailable: {error:#}");
    }
    println!("workspace: {workspace}");
    print_dev_mode(&workspace)?;
    gateway::diagnose()?;
    print_setup(&workspace, selection)?;
    Ok(())
}

fn print_setup(workspace: &Utf8Path, selection: Option<&SetupSelection>) -> Result<()> {
    println!("backend: {}", mux::backend().binary());
    for (binary, flag, tested) in [
        ("tmux", "-V", tmux::TESTED_VERSION),
        ("herdr", "--version", herdr::TESTED_VERSION),
        ("magpie", "--version", MAGPIE_TESTED_VERSION),
    ] {
        match find_on_path(binary) {
            Some(path) => println!("{binary}: {}; tested {tested}", version_line(&path, flag)),
            None => println!("{binary}: not found on PATH; tested {tested}"),
        }
    }

    let Some(manifest) = workspace_manifest::load(workspace, selection)? else {
        println!("agents: no workspace manifest");
        return Ok(());
    };

    let bindings = manifest.tiers.agents();
    let mut binaries = BTreeMap::new();
    for agent in bindings {
        let spec = AgentSpec::parse(agent)?;
        let profile = spec.profile();
        binaries
            .entry(profile.binary)
            .or_insert(profile.tested_version);
    }
    for (binary, tested) in binaries {
        match find_on_path(binary) {
            Some(path) => {
                println!(
                    "agent {binary}: {path} — {}; tested {tested}",
                    version_line(&path, "--version")
                );
            }
            None => println!("agent {binary}: not found on PATH"),
        }
    }
    Ok(())
}

pub(crate) fn version_line(path: &Utf8Path, flag: &str) -> String {
    let (line, prefix) = match Command::new(path).arg(flag).output() {
        Ok(output) if output.status.success() => (
            first_line(&output.stdout).or_else(|| first_line(&output.stderr)),
            "",
        ),
        Ok(output) => (first_line(&output.stderr), "version unavailable: "),
        Err(err) => return format!("version unavailable: {err}"),
    };
    match line {
        Some(line) => format!("{prefix}{line}"),
        None => "version unavailable".to_owned(),
    }
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .map(str::to_owned)
}

fn print_dev_mode(workspace: &Utf8Path) -> Result<()> {
    if !is_niles_source_tree(workspace)? {
        println!("dev_mode: no");
        return Ok(());
    }

    println!("dev_mode: yes");
    let source_hash = git_output(workspace, &["rev-parse", "--short=12", "HEAD"]);
    let source_time = git_output(workspace, &["show", "-s", "--format=%cI", "HEAD"]);
    let dirty = worktree_dirty(workspace);
    println!(
        "source_head: {}",
        match source_hash.as_deref() {
            Some(value) => value,
            None => UNKNOWN_SOURCE_METADATA,
        }
    );
    println!(
        "source_head_time: {}",
        match source_time.as_deref() {
            Some(value) => value,
            None => UNKNOWN_SOURCE_METADATA,
        }
    );
    println!("binary_head: {}", build_info::GIT_HASH);
    println!("binary_head_time: {}", build_info::BUILD_HEAD_TIMESTAMP);
    println!(
        "working_tree: {}",
        match dirty {
            Some(true) => "dirty",
            Some(false) => "clean",
            None => "unknown",
        }
    );
    println!(
        "stale: {}",
        stale_status(source_hash.as_deref(), source_time.as_deref(), dirty)
    );
    Ok(())
}

fn is_niles_source_tree(workspace: &Utf8Path) -> Result<bool> {
    let cargo_toml = workspace.join("Cargo.toml");
    if !cargo_toml.is_file() || !workspace.join("src/main.rs").is_file() {
        return Ok(false);
    }
    let body =
        fs::read_to_string(&cargo_toml).with_context(|| format!("failed to read {cargo_toml}"))?;
    Ok(body.lines().any(|line| line.trim() == r#"name = "niles""#))
}

fn stale_status(
    source_hash: Option<&str>,
    source_time: Option<&str>,
    dirty: Option<bool>,
) -> String {
    if dirty == Some(true) {
        return "unknown (working tree dirty)".to_owned();
    }
    if dirty.is_none() {
        return "unknown (working tree status unavailable)".to_owned();
    }
    if build_info::GIT_HASH.ends_with("-dirty") {
        return "unknown (binary was built from a dirty tree)".to_owned();
    }
    if source_hash == Some(build_info::GIT_HASH) {
        return "no".to_owned();
    }

    match (
        source_time.and_then(parse_time),
        parse_time(build_info::BUILD_TIMESTAMP),
    ) {
        (Some(source), Some(build)) if source > build => {
            "yes (source HEAD is newer than this binary)".to_owned()
        }
        _ => SOURCE_DIFFERS.to_owned(),
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "doctor staleness is advisory; malformed git/build timestamps make stale status unknown rather than failing doctor"
)]
fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn git_output(workspace: &Utf8Path, args: &[&str]) -> Option<String> {
    let value = git_output_raw(workspace, args)?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[expect(
    clippy::disallowed_methods,
    reason = "doctor dev-mode git metadata is advisory; git launch failure should be reported as unknown metadata"
)]
fn git_output_raw(workspace: &Utf8Path, args: &[&str]) -> Option<String> {
    let output = util::git_command()
        .arg("-C")
        .arg(workspace.as_str())
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn worktree_dirty(workspace: &Utf8Path) -> Option<bool> {
    Some(
        !git_output_raw(workspace, &["status", "--porcelain"])?
            .trim()
            .is_empty(),
    )
}
