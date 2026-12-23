use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_SOUND: bool = true;
pub(crate) const DEFAULT_TAB_BAR: bool = false;

#[derive(Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct FileHerdr {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) sockets: Vec<Utf8PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sound: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) toast: Option<Toast>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) theme: Option<Theme>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sidebar: Option<Sidebar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pane_borders: Option<PaneBorders>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tab_bar: Option<bool>,
}

impl FileHerdr {
    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

macro_rules! choices {
    ($name:ident, $default:ident => $builtin:literal, $($variant:ident => $value:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
        pub(crate) enum $name {
            #[default]
            #[serde(rename = $builtin)]
            $default,
            $(#[serde(rename = $value)] $variant),+
        }

        impl $name {
            pub(crate) const OPTIONS: &'static [&'static str] = &[$builtin, $($value),+];

            pub(crate) fn as_str(self) -> &'static str {
                match self {
                    Self::$default => $builtin,
                    $(Self::$variant => $value),+
                }
            }
        }
    };
}

// Names from Herdr 0.9.5 --default-config and config/theme.rs (including light variants).
choices!(Theme, Catppuccin => "catppuccin",
    CatppuccinLatte => "catppuccin-latte", Terminal => "terminal", TokyoNight => "tokyo-night",
    TokyoNightDay => "tokyo-night-day", Dracula => "dracula", Nord => "nord", Gruvbox => "gruvbox",
    GruvboxLight => "gruvbox-light", OneDark => "one-dark", OneLight => "one-light",
    Solarized => "solarized", SolarizedLight => "solarized-light", Kanagawa => "kanagawa",
    KanagawaLotus => "kanagawa-lotus", RosePine => "rose-pine", RosePineDawn => "rose-pine-dawn",
    Vesper => "vesper",
);
choices!(Toast, Off => "off", Herdr => "herdr", Terminal => "terminal", System => "system");
choices!(PaneBorders, Off => "off", Auto => "auto", Always => "always");
choices!(Sidebar, Hidden => "hidden", Compact => "compact", Expanded => "expanded");
