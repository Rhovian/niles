use super::{Herdr, MANAGED_SOCKET};
use crate::agent_window::shell_quote;
use crate::config::{
    herdr::{DEFAULT_SOUND, DEFAULT_TAB_BAR, Sidebar},
    user,
};
use crate::{store, util};
use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use serde::Deserialize;
use serde_json::json;
use std::{env, fs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HomeLayout {
    External,
    Tabbed,
    SingleTab,
}

impl Herdr {
    pub(super) fn config_path(&self) -> Utf8PathBuf {
        self.socket.with_extension("generated.toml")
    }

    pub(super) fn home_layout(&self) -> Result<HomeLayout> {
        let path = self.config_path();
        // Herdr's managed server passes the config path to its panes along with the socket.
        // An inherited socket permits layout operations, but only a bare launch owns startup and reload.
        let inherited = env::var_os("HERDR_PANE_ID").is_some()
            && env::var_os("HERDR_CONFIG_PATH").as_deref() == Some(path.as_os_str())
            && self.socket == util::home_dir()?.join(MANAGED_SOCKET);
        if !self.managed && !inherited {
            return Ok(HomeLayout::External);
        }
        #[derive(Deserialize)]
        struct Generated {
            ui: Ui,
        }
        #[derive(Deserialize)]
        struct Ui {
            #[serde(default)]
            hide_tab_bar_when_single_tab: bool,
        }
        let config: Generated = toml::from_str(&fs::read_to_string(path)?)?;
        Ok(if config.ui.hide_tab_bar_when_single_tab {
            HomeLayout::SingleTab
        } else {
            HomeLayout::Tabbed
        })
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "resolve absent Herdr preferences to their builtins"
    )]
    pub(super) fn config_body(&self) -> Result<String> {
        let prefs = user::FileConfig::load(&user::path()?)?.herdr;
        let tab_bar = prefs.tab_bar.unwrap_or(DEFAULT_TAB_BAR);
        let hide_tab_bar = !tab_bar;
        let tab_bar_right = if tab_bar {
            let status = format!(
                "NILES_BACKEND=herdr HERDR_SOCKET_PATH={} {} status home",
                shell_quote(self.socket.as_str()),
                shell_quote(util::executable()?.as_str())
            );
            format!(
                r#"[{{type = "command", command = {}, interval_seconds = 2}}, {{type = "datetime", format = "%H:%M:%S"}}]"#,
                serde_json::to_string(&status)?
            )
        } else {
            "[]".into()
        };
        let sidebar = prefs.sidebar.unwrap_or_default();
        let collapsed = sidebar != Sidebar::Expanded;
        let collapsed_mode = if sidebar == Sidebar::Compact {
            "compact"
        } else {
            "hidden"
        };
        Ok(format!(
            r#"onboarding = false
[update]
version_check = false
manifest_check = false
[theme]
name = "{}"
[ui]
sidebar_start_collapsed = {collapsed}
sidebar_collapsed_mode = "{collapsed_mode}"
pane_borders = "{}"
hide_tab_bar_when_single_tab = {hide_tab_bar}
tab_bar_right = {tab_bar_right}
[ui.toast]
delivery = "{}"
[ui.sound]
enabled = {}
[session]
resume_agents_on_restore = false
"#,
            prefs.theme.unwrap_or_default().as_str(),
            prefs.pane_borders.unwrap_or_default().as_str(),
            prefs.toast.unwrap_or_default().as_str(),
            prefs.sound.unwrap_or(DEFAULT_SOUND),
        ))
    }

    pub(super) fn refresh_config(&self) -> Result<()> {
        if !self.managed {
            return Ok(());
        }
        let path = self.config_path();
        let pending = self.socket.with_extension("reload-pending");
        let config = self.config_body()?;
        if util::read_optional_string(&path)?.as_deref() != Some(config.as_str()) {
            // Publish the retry marker first so a failed reload can be retried on the next attach.
            store::atomic_write(&pending, "")?;
            store::atomic_write(path, config)?;
        }
        if pending.try_exists()? {
            // https://github.com/herdrdev/herdr/blob/v0.9.5/src/api/schema/response.rs
            #[derive(Deserialize)]
            struct Reload {
                status: String,
                diagnostics: Vec<String>,
            }
            let reload: Reload = self.call("server.reload_config", json!({}))?;
            ensure!(
                reload.status == "applied",
                "Herdr config reload {}: {}",
                reload.status,
                reload.diagnostics.join(", ")
            );
            fs::remove_file(pending)?;
        }
        Ok(())
    }
}
