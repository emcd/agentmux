//! Named color roles and built-in themes for TUI rendering.
//!
//! Call sites name a role, never a color: the theme decides what each role
//! looks like, so a new theme re-skins the whole surface without touching
//! rendering code. Modifiers (`BOLD`, `DIM`) stay at the call site — they
//! are local emphasis decisions, not palette — while every foreground and
//! background color flows through here.
//!
//! Two vocabularies live in the one [`Role`] enum, and the distinction is
//! load-bearing for cross-client sharing. The *core* roles (`accent`,
//! `attention`, `muted`, `disabled`, `text`, `surface`, `selection`, `ok`,
//! `warning`, `danger`) are presentation-agnostic and kebab-case named so a
//! web client can adopt them later without rework. The *content* roles
//! (`user`, `agent`, `cognition`, `tool`, `result`, `update`) tint TUI-only
//! snapshot content and carry no sharing promise; they are filed here rather
//! than in a second enum so one exhaustive match keeps every theme complete.
//!
//! A theme is a named, complete assignment: [`Theme::style`] matches every
//! role for every built-in theme, so adding a role fails to compile until
//! each theme defines it. There is no file format for operator themes in v1;
//! `ui.toml` selects a built-in by name, and an unknown name is refused at
//! load.

use ratatui::style::{Color, Style};

/// One semantic color slot. Resolved to a style through [`Theme::style`].
///
/// Kebab-case names are the stable cross-client spelling; [`Role::name`]
/// and [`Role::from_name`] are the vocabulary's forward and reverse
/// lookups, derived from one declaration each so they cannot drift apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// Brand and emphasis: headers, titles, active items, focused markers.
    Accent,
    /// Interactive prompts, hint keys, focus fields, things asking for input.
    Attention,
    /// De-emphasized text: hints, unfocused chrome, pending placeholders.
    Muted,
    /// Unavailable items. Reads as muted today; a separate role so a theme
    /// can diverge them.
    Disabled,
    /// Ordinary body text.
    Text,
    /// Flat background fills behind chrome bars and unfocused selections.
    Surface,
    /// The focused selection: light text on a filled background.
    Selection,
    /// Healthy and successful states.
    Ok,
    /// Degraded states and things worth a look.
    Warning,
    /// Failed states and things demanding action.
    Danger,
    /// Snapshot content authored by the operator.
    User,
    /// Snapshot content authored by the agent.
    Agent,
    /// Snapshot reasoning traces.
    Cognition,
    /// Snapshot tool-call labels.
    Tool,
    /// Snapshot tool-result labels.
    Result,
    /// Snapshot update labels.
    Update,
}

impl Role {
    /// Every role, so a caller can ask what a theme defines in full.
    pub const ALL: [Role; 16] = [
        Role::Accent,
        Role::Attention,
        Role::Muted,
        Role::Disabled,
        Role::Text,
        Role::Surface,
        Role::Selection,
        Role::Ok,
        Role::Warning,
        Role::Danger,
        Role::User,
        Role::Agent,
        Role::Cognition,
        Role::Tool,
        Role::Result,
        Role::Update,
    ];

    /// This role's name in the shared vocabulary: kebab-case, and
    /// deliberately not the variant identifier, since a web client adopting
    /// the vocabulary reads names, not Rust.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Role::Accent => "accent",
            Role::Attention => "attention",
            Role::Muted => "muted",
            Role::Disabled => "disabled",
            Role::Text => "text",
            Role::Surface => "surface",
            Role::Selection => "selection",
            Role::Ok => "ok",
            Role::Warning => "warning",
            Role::Danger => "danger",
            Role::User => "user",
            Role::Agent => "agent",
            Role::Cognition => "cognition",
            Role::Tool => "tool",
            Role::Result => "result",
            Role::Update => "update",
        }
    }

    /// The role a vocabulary name denotes, if any does.
    ///
    /// Searched from [`Role::ALL`] rather than by a second match, so the
    /// forward and reverse spellings cannot drift apart.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.name() == name)
    }
}

/// A built-in theme, selectable by name from `ui.toml`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeName {
    /// The long-standing look: every role carries exactly the color the
    /// inline literals used before themes existed.
    Default,
    /// Brighter accents on the same 16-color palette; same roles, more
    /// separation between emphasis levels.
    Contrast,
}

impl ThemeName {
    /// Every built-in theme, so validation can name them all when refusing
    /// an unknown one.
    pub const ALL: [ThemeName; 2] = [ThemeName::Default, ThemeName::Contrast];

    /// This theme's name in `ui.toml`. Kebab-case, matching the role
    /// vocabulary's spelling convention.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ThemeName::Default => "default",
            ThemeName::Contrast => "contrast",
        }
    }

    /// The built-in theme a `ui.toml` name denotes, if any does.
    #[must_use]
    pub fn from_name(name: &str) -> Option<ThemeName> {
        ThemeName::ALL
            .into_iter()
            .find(|theme| theme.name() == name)
    }
}

/// A resolved theme: a complete role-to-style assignment.
///
/// Built once at startup from the configured theme name and carried on
/// `AppState`, so rendering resolves roles without parsing or lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Theme {
    name: ThemeName,
}

impl Default for Theme {
    /// The theme an unconfigured TUI runs: the long-standing look.
    fn default() -> Self {
        Theme {
            name: ThemeName::Default,
        }
    }
}

impl Theme {
    /// The theme a `ui.toml` name denotes, or `None` where it names no
    /// built-in. The configuration loader refuses unknown names, so this
    /// answers `None` only for a caller that bypassed validation.
    #[must_use]
    pub fn named(name: &str) -> Option<Theme> {
        ThemeName::from_name(name).map(|theme| Theme { name: theme })
    }

    /// This theme's name, as written in `ui.toml`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.name.name()
    }

    /// The style this theme gives a role: its foreground and background
    /// colors, without modifiers. Call sites add emphasis (`BOLD`, `DIM`)
    /// themselves; the theme owns palette, not weight.
    ///
    /// Exhaustive over themes times roles, so a new role or theme fails to
    /// compile until every combination is defined.
    #[must_use]
    pub fn style(self, role: Role) -> Style {
        let (foreground, background) = match (self.name, role) {
            (ThemeName::Default, Role::Accent) => (Some(Color::Cyan), None),
            (ThemeName::Default, Role::Attention) => {
                (Some(Color::Yellow), None)
            },
            (ThemeName::Default, Role::Muted) => (Some(Color::DarkGray), None),
            (ThemeName::Default, Role::Disabled) => {
                (Some(Color::DarkGray), None)
            },
            (ThemeName::Default, Role::Text) => (Some(Color::White), None),
            (ThemeName::Default, Role::Surface) => {
                (None, Some(Color::DarkGray))
            },
            (ThemeName::Default, Role::Selection) => {
                (Some(Color::White), Some(Color::Blue))
            },
            (ThemeName::Default, Role::Ok) => (Some(Color::Green), None),
            (ThemeName::Default, Role::Warning) => (Some(Color::Yellow), None),
            (ThemeName::Default, Role::Danger) => (Some(Color::Red), None),
            (ThemeName::Default, Role::User) => (Some(Color::Green), None),
            (ThemeName::Default, Role::Agent) => (Some(Color::Cyan), None),
            (ThemeName::Default, Role::Cognition) => {
                (Some(Color::Yellow), None)
            },
            (ThemeName::Default, Role::Tool) => (Some(Color::Magenta), None),
            (ThemeName::Default, Role::Result) => (Some(Color::Blue), None),
            (ThemeName::Default, Role::Update) => (Some(Color::White), None),
            (ThemeName::Contrast, Role::Accent) => {
                (Some(Color::LightCyan), None)
            },
            (ThemeName::Contrast, Role::Attention) => {
                (Some(Color::LightYellow), None)
            },
            (ThemeName::Contrast, Role::Muted) => (Some(Color::Gray), None),
            (ThemeName::Contrast, Role::Disabled) => {
                (Some(Color::DarkGray), None)
            },
            (ThemeName::Contrast, Role::Text) => (Some(Color::White), None),
            (ThemeName::Contrast, Role::Surface) => (None, Some(Color::Black)),
            (ThemeName::Contrast, Role::Selection) => {
                (Some(Color::Black), Some(Color::LightBlue))
            },
            (ThemeName::Contrast, Role::Ok) => (Some(Color::LightGreen), None),
            (ThemeName::Contrast, Role::Warning) => {
                (Some(Color::LightYellow), None)
            },
            (ThemeName::Contrast, Role::Danger) => {
                (Some(Color::LightRed), None)
            },
            (ThemeName::Contrast, Role::User) => {
                (Some(Color::LightGreen), None)
            },
            (ThemeName::Contrast, Role::Agent) => {
                (Some(Color::LightCyan), None)
            },
            (ThemeName::Contrast, Role::Cognition) => {
                (Some(Color::LightYellow), None)
            },
            (ThemeName::Contrast, Role::Tool) => {
                (Some(Color::LightMagenta), None)
            },
            (ThemeName::Contrast, Role::Result) => {
                (Some(Color::LightBlue), None)
            },
            (ThemeName::Contrast, Role::Update) => (Some(Color::White), None),
        };
        let mut style = Style::default();
        if let Some(foreground) = foreground {
            style = style.fg(foreground);
        }
        if let Some(background) = background {
            style = style.bg(background);
        }
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_round_trips() {
        for role in Role::ALL {
            assert_eq!(Role::from_name(role.name()), Some(role));
        }
        for theme in ThemeName::ALL {
            assert_eq!(ThemeName::from_name(theme.name()), Some(theme));
            assert!(Theme::named(theme.name()).is_some());
        }
        assert_eq!(Role::from_name("not-a-role"), None);
        assert_eq!(Theme::named("not-a-theme"), None);
    }

    #[test]
    fn default_theme_carries_the_long_standing_look() {
        let theme = Theme::default();
        let cases = [
            (Role::Accent, Some(Color::Cyan), None),
            (Role::Attention, Some(Color::Yellow), None),
            (Role::Muted, Some(Color::DarkGray), None),
            (Role::Disabled, Some(Color::DarkGray), None),
            (Role::Text, Some(Color::White), None),
            (Role::Surface, None, Some(Color::DarkGray)),
            (Role::Selection, Some(Color::White), Some(Color::Blue)),
            (Role::Ok, Some(Color::Green), None),
            (Role::Warning, Some(Color::Yellow), None),
            (Role::Danger, Some(Color::Red), None),
            (Role::User, Some(Color::Green), None),
            (Role::Agent, Some(Color::Cyan), None),
            (Role::Cognition, Some(Color::Yellow), None),
            (Role::Tool, Some(Color::Magenta), None),
            (Role::Result, Some(Color::Blue), None),
            (Role::Update, Some(Color::White), None),
        ];
        for (role, foreground, background) in cases {
            let style = theme.style(role);
            let mut expected = Style::default();
            if let Some(foreground) = foreground {
                expected = expected.fg(foreground);
            }
            if let Some(background) = background {
                expected = expected.bg(background);
            }
            assert_eq!(style, expected, "default role {}", role.name());
        }
    }
}
