use super::{CONFIG_YAML, Edit, Item, Step, setting};
use crate::config::herdr::{
    DEFAULT_SOUND, DEFAULT_TAB_BAR, FileHerdr, PaneBorders, Sidebar, Theme, Toast,
};
use crate::store;
use anyhow::Result;
use camino::Utf8Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::projects::panels::config) enum Preference {
    Sound,
    Toast,
    Theme,
    Sidebar,
    PaneBorders,
    TabBar,
}

impl Preference {
    pub(super) const ALL: [Self; 6] = [
        Self::Sound,
        Self::Toast,
        Self::Theme,
        Self::Sidebar,
        Self::PaneBorders,
        Self::TabBar,
    ];

    pub(in crate::projects::panels::config) fn options(self) -> &'static [&'static str] {
        match self {
            Self::Sound | Self::TabBar => &["false", "true"],
            Self::Toast => Toast::OPTIONS,
            Self::Theme => Theme::OPTIONS,
            Self::Sidebar => Sidebar::OPTIONS,
            Self::PaneBorders => PaneBorders::OPTIONS,
        }
    }

    pub(super) fn item(self, path: &Utf8Path, prefs: &FileHerdr) -> Item {
        let boolean = |enabled| if enabled { "true" } else { "false" };
        let (key, configured, builtin) = match self {
            Self::Sound => (
                "herdr.sound",
                prefs.sound.map(boolean),
                boolean(DEFAULT_SOUND),
            ),
            Self::TabBar => (
                "herdr.tab_bar",
                prefs.tab_bar.map(boolean),
                boolean(DEFAULT_TAB_BAR),
            ),
            Self::Toast => (
                "herdr.toast",
                prefs.toast.map(Toast::as_str),
                Toast::default().as_str(),
            ),
            Self::Theme => (
                "herdr.theme",
                prefs.theme.map(Theme::as_str),
                Theme::default().as_str(),
            ),
            Self::Sidebar => (
                "herdr.sidebar",
                prefs.sidebar.map(Sidebar::as_str),
                Sidebar::default().as_str(),
            ),
            Self::PaneBorders => (
                "herdr.pane_borders",
                prefs.pane_borders.map(PaneBorders::as_str),
                PaneBorders::default().as_str(),
            ),
        };
        Item::Setting(setting(
            key,
            configured.map(str::to_owned),
            builtin,
            CONFIG_YAML,
            &Edit::Step(Step::Herdr(path.to_owned(), self)),
        ))
    }

    pub(in crate::projects::panels::config) fn set(
        self,
        prefs: &mut FileHerdr,
        text: &str,
    ) -> Result<()> {
        match self {
            Self::Sound => prefs.sound = Some(text.parse()?),
            Self::TabBar => prefs.tab_bar = Some(text.parse()?),
            Self::Toast => prefs.toast = Some(store::parse_yaml(text)?),
            Self::Theme => prefs.theme = Some(store::parse_yaml(text)?),
            Self::Sidebar => prefs.sidebar = Some(store::parse_yaml(text)?),
            Self::PaneBorders => prefs.pane_borders = Some(store::parse_yaml(text)?),
        }
        Ok(())
    }
}
