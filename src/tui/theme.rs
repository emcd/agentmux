//! Named color roles and built-in color schemes for TUI rendering.
//!
//! Call sites name a role, never a color: the active scheme decides what
//! each role looks like, so switching schemes re-skins the whole surface
//! without touching rendering code. Modifiers (`BOLD`, `DIM`) stay at the
//! call site — they are local emphasis decisions, not palette — while
//! every foreground and background color flows through here.
//!
//! Two vocabularies live in the one [`Role`] enum, and the distinction is
//! load-bearing for cross-client sharing. The *core* roles (`accent`,
//! `attention`, `muted`, `disabled`, `text`, `surface`, `selection`, `ok`,
//! `warning`, `danger`) are presentation-agnostic and kebab-case named so a
//! web client can adopt them later without rework. The *content* roles
//! (`user`, `agent`, `cognition`, `tool`, `result`, `update`) tint TUI-only
//! snapshot content and carry no sharing promise; they are filed here rather
//! than in a second enum so one exhaustive role list keeps every scheme
//! complete.
//!
//! A scheme is a named, complete assignment of colors to roles plus an
//! optional root background. Schemes ship as embedded TOML artifacts parsed
//! and validated here; a *theme* in the wider vocabulary is a future
//! presentation bundle (glyph sets, borders) that names a preferred scheme
//! and is not represented in this module.

use std::sync::OnceLock;

use ratatui::style::{Color, Style};
use serde::Deserialize;

mod quantize;
mod validate;

use quantize::{nearest_256, nearest_named_color, palette256_reference};
pub use validate::validate_color_scheme;

/// One semantic color slot. Resolved to a style through
/// [`ResolvedColorScheme::style`].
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
    /// Unavailable items. Reads as muted today; a separate role so a scheme
    /// can diverge them.
    Disabled,
    /// Ordinary body text.
    Text,
    /// Flat background fills behind chrome bars and unfocused selections.
    Surface,
    /// The focused selection: text on a filled background.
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
    /// Every role, so a caller can ask what a scheme defines in full.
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

    /// This role's index in [`Role::ALL`], for table storage.
    ///
    /// Hand-written rather than derived by searching `ALL`, so the test
    /// asserting the two agree has something to catch.
    #[must_use]
    pub const fn position(self) -> usize {
        match self {
            Role::Accent => 0,
            Role::Attention => 1,
            Role::Muted => 2,
            Role::Disabled => 3,
            Role::Text => 4,
            Role::Surface => 5,
            Role::Selection => 6,
            Role::Ok => 7,
            Role::Warning => 8,
            Role::Danger => 9,
            Role::User => 10,
            Role::Agent => 11,
            Role::Cognition => 12,
            Role::Tool => 13,
            Role::Result => 14,
            Role::Update => 15,
        }
    }
}

/// How deeply the running terminal can reproduce colors.
///
/// Decided once at startup from the environment and stored in app state;
/// resolution quantizes hex primaries down to it. Named-alias primaries
/// emit their named color at every depth and are unaffected.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColorDepth {
    /// The terminal reproduces 24-bit RGB.
    #[default]
    TrueColor,
    /// The terminal reproduces the 256-color palette.
    Color256,
    /// The terminal reproduces only the 16 named slots.
    Color16,
}

impl ColorDepth {
    /// Every depth, for conformance sweeps that must answer for each.
    pub const ALL: [ColorDepth; 3] = [
        ColorDepth::TrueColor,
        ColorDepth::Color256,
        ColorDepth::Color16,
    ];

    /// The depth the current environment advertises.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_env_values(
            std::env::var("COLORTERM").ok().as_deref(),
            std::env::var("TERM").ok().as_deref(),
        )
    }

    /// The same decision from explicit values, so tests need no environment.
    ///
    /// Conservative by construction: truecolor only on an explicit
    /// `COLORTERM`, then 256 on a `TERM` naming it, else 16. A terminal
    /// whose environment understates it still renders every scheme — hex
    /// primaries merely quantize further than they had to.
    #[must_use]
    pub fn from_env_values(
        colorterm: Option<&str>,
        term: Option<&str>,
    ) -> Self {
        if matches!(colorterm, Some("truecolor" | "24bit")) {
            return ColorDepth::TrueColor;
        }
        if term.is_some_and(|term| term.contains("256color")) {
            return ColorDepth::Color256;
        }
        ColorDepth::Color16
    }

    /// This depth's name, for provenance display.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ColorDepth::TrueColor => "truecolor",
            ColorDepth::Color256 => "256-color",
            ColorDepth::Color16 => "16-color",
        }
    }
}

/// The 16 named slots and their VGA reference triplets, in palette order.
///
/// The reference values are what quantization and contrast claims are
/// computed against; a real terminal's slots are its own to define, which
/// is precisely why named primaries emit the slot instead of the triplet.
const NAMED_COLORS: [(&str, Color, (u8, u8, u8)); 16] = [
    ("black", Color::Black, (0, 0, 0)),
    ("red", Color::Red, (170, 0, 0)),
    ("green", Color::Green, (0, 170, 0)),
    ("yellow", Color::Yellow, (170, 85, 0)),
    ("blue", Color::Blue, (0, 0, 170)),
    ("magenta", Color::Magenta, (170, 0, 170)),
    ("cyan", Color::Cyan, (0, 170, 170)),
    ("gray", Color::Gray, (170, 170, 170)),
    ("dark-gray", Color::DarkGray, (85, 85, 85)),
    ("light-red", Color::LightRed, (255, 85, 85)),
    ("light-green", Color::LightGreen, (85, 255, 85)),
    ("light-yellow", Color::LightYellow, (255, 255, 85)),
    ("light-blue", Color::LightBlue, (85, 85, 255)),
    ("light-magenta", Color::LightMagenta, (255, 85, 255)),
    ("light-cyan", Color::LightCyan, (85, 255, 255)),
    ("white", Color::White, (255, 255, 255)),
];

fn named_color(name: &str) -> Option<Color> {
    NAMED_COLORS
        .iter()
        .find(|(candidate, _, _)| *candidate == name)
        .map(|(_, color, _)| *color)
}

/// A channel's primary color: a terminal slot reference, or a fixed
/// triplet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Primary {
    Named(Color),
    Hex((u8, u8, u8)),
}

/// An authored 256-color alternate: a palette index, or a slot reference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Alternate256 {
    Index(u8),
    Named(Color),
}

/// One resolved-or-raw color channel entry before depth resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChannelSpec {
    primary: Primary,
    ansi256: Option<Alternate256>,
    ansi16: Option<Color>,
}

impl ChannelSpec {
    fn has_hex_primary(self) -> bool {
        matches!(self.primary, Primary::Hex(_))
    }
}

/// One role's channel assignments. Which channels are present is the
/// completeness contract: foreground-required roles carry `fg` only,
/// `surface` carries `bg` only, and `selection` carries both.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RoleSpec {
    fg: Option<ChannelSpec>,
    bg: Option<ChannelSpec>,
}

/// A parsed built-in scheme definition, before depth resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColorSchemeDef {
    name: String,
    background: Option<ChannelSpec>,
    roles: [RoleSpec; 16],
}

impl ColorSchemeDef {
    /// This scheme's registry name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchemeFile {
    name: String,
    #[serde(default)]
    background: Option<RawChannelEntry>,
    roles: std::collections::BTreeMap<String, RawRoleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawRoleEntry {
    Shorthand(String),
    Table(RawRoleTable),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoleTable {
    #[serde(default)]
    fg: Option<RawChannelEntry>,
    #[serde(default)]
    bg: Option<RawChannelEntry>,
    /// A direct channel table (`{ rgb = ..., ansi-256 = ... }`) spelling the
    /// foreground entry without naming the channel.
    #[serde(default)]
    rgb: Option<String>,
    #[serde(default, rename = "ansi-256")]
    ansi256: Option<RawAlternate256>,
    #[serde(default, rename = "ansi-16")]
    ansi16: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawChannelEntry {
    Shorthand(String),
    Table(RawChannelTableDef),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChannelTableDef {
    rgb: String,
    #[serde(default, rename = "ansi-256")]
    ansi256: Option<RawAlternate256>,
    #[serde(default, rename = "ansi-16")]
    ansi16: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum RawAlternate256 {
    Index(u32),
    Name(String),
}

fn parse_hex(value: &str) -> Option<(u8, u8, u8)> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6
        || !digits.chars().all(|character| {
            character.is_ascii_digit() || ('a'..='f').contains(&character)
        })
    {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some((byte(0)?, byte(2)?, byte(4)?))
}

fn spec_from_shorthand(value: &str) -> Result<ChannelSpec, String> {
    let primary = if value.starts_with('#') {
        Primary::Hex(
            parse_hex(value)
                .ok_or_else(|| format!("non-canonical hex color: {value}"))?,
        )
    } else {
        Primary::Named(
            named_color(value)
                .ok_or_else(|| format!("unknown named color: {value}"))?,
        )
    };
    Ok(ChannelSpec {
        primary,
        ansi256: None,
        ansi16: None,
    })
}

fn spec_from_table(table: &RawChannelTableDef) -> Result<ChannelSpec, String> {
    let primary =
        Primary::Hex(parse_hex(&table.rgb).ok_or_else(|| {
            format!("non-canonical rgb color: {}", table.rgb)
        })?);
    let ansi256 = match &table.ansi256 {
        None => None,
        Some(RawAlternate256::Index(index)) => {
            Some(Alternate256::Index(u8::try_from(*index).map_err(|_| {
                format!("ansi-256 index out of range: {index}")
            })?))
        },
        Some(RawAlternate256::Name(name)) => {
            Some(Alternate256::Named(named_color(name).ok_or_else(|| {
                format!("unknown ansi-256 named color: {name}")
            })?))
        },
    };
    let ansi16 =
        match &table.ansi16 {
            None => None,
            Some(name) => Some(named_color(name).ok_or_else(|| {
                format!("unknown ansi-16 named color: {name}")
            })?),
        };
    Ok(ChannelSpec {
        primary,
        ansi256,
        ansi16,
    })
}

fn spec_from_raw(raw: &RawChannelEntry) -> Result<ChannelSpec, String> {
    match raw {
        RawChannelEntry::Shorthand(value) => spec_from_shorthand(value),
        RawChannelEntry::Table(table) => spec_from_table(table),
    }
}

/// Parses and validates one scheme artifact.
///
/// Completeness is per channel: foreground-required roles declare `fg`
/// and no `bg`, `surface` declares `bg` and no `fg`, `selection`
/// declares both. A scheme carrying any hex primary must declare a root
/// background. Every shipped artifact is held to this by conformance
/// tests; a refusal here names the role, channel, or value at fault.
pub fn parse_color_scheme(text: &str) -> Result<ColorSchemeDef, String> {
    let raw: RawSchemeFile =
        toml::from_str(text).map_err(|source| source.to_string())?;
    if raw.name.is_empty()
        || !raw.name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
        })
    {
        return Err(format!("invalid scheme name: {}", raw.name));
    }
    for key in raw.roles.keys() {
        if Role::from_name(key).is_none() {
            return Err(format!("unknown role: {key}"));
        }
    }
    let mut roles = [RoleSpec { fg: None, bg: None }; 16];
    let mut has_hex = false;
    for role in Role::ALL {
        let entry = raw.roles.get(role.name()).ok_or_else(|| {
            format!("scheme {} is missing role {}", raw.name, role.name())
        })?;
        let spec = match entry {
            RawRoleEntry::Shorthand(value) => RoleSpec {
                fg: Some(spec_from_shorthand(value)?),
                bg: None,
            },
            RawRoleEntry::Table(table) => {
                if table.rgb.is_some()
                    || table.ansi256.is_some()
                    || table.ansi16.is_some()
                {
                    // Direct channel table: the entry itself is the foreground
                    // channel, so channel keys must not also be present.
                    if table.fg.is_some() || table.bg.is_some() {
                        return Err(format!(
                            "scheme {} role {} mixes a direct rgb entry with fg/bg channels",
                            raw.name,
                            role.name()
                        ));
                    }
                    let direct = RawChannelTableDef {
                        rgb: table.rgb.clone().ok_or_else(|| {
                            format!(
                                "scheme {} role {} alternate without an rgb primary",
                                raw.name,
                                role.name()
                            )
                        })?,
                        ansi256: table.ansi256.clone(),
                        ansi16: table.ansi16.clone(),
                    };
                    RoleSpec {
                        fg: Some(spec_from_table(&direct)?),
                        bg: None,
                    }
                } else {
                    RoleSpec {
                        fg: match &table.fg {
                            Some(channel) => Some(spec_from_raw(channel)?),
                            None => None,
                        },
                        bg: match &table.bg {
                            Some(channel) => Some(spec_from_raw(channel)?),
                            None => None,
                        },
                    }
                }
            },
        };
        has_hex |= spec.fg.is_some_and(ChannelSpec::has_hex_primary)
            || spec.bg.is_some_and(ChannelSpec::has_hex_primary);
        let complete = match role {
            Role::Surface => spec.fg.is_none() && spec.bg.is_some(),
            Role::Selection => spec.fg.is_some() && spec.bg.is_some(),
            _ => spec.fg.is_some() && spec.bg.is_none(),
        };
        if !complete {
            return Err(format!(
                "scheme {} role {} has incomplete channels",
                raw.name,
                role.name()
            ));
        }
        roles[role.position()] = spec;
    }
    let background = match raw.background {
        Some(channel) => {
            let spec = spec_from_raw(&channel)?;
            has_hex |= spec.has_hex_primary();
            Some(spec)
        },
        None => None,
    };
    if has_hex && background.is_none() {
        return Err(format!(
            "scheme {} carries hex primaries but declares no root background",
            raw.name
        ));
    }
    Ok(ColorSchemeDef {
        name: raw.name,
        background,
        roles,
    })
}

/// The embedded scheme artifacts, in picker order.
const SCHEME_TEXTS: &[&str] = &[
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/default.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/contrast.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/solarized-dark.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/solarized-light.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/catppuccin-latte.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/catppuccin-mocha.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/tokyo-night.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/monokai.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/gruvbox-dark.toml"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/configuration/color-schemes/gruvbox-light.toml"
    )),
];

/// Every built-in scheme, parsed once.
///
/// Parsing a shipped artifact cannot fail in a tested build — the
/// conformance tests run the same parser over the same texts — so a
/// failure here is a defect in the shipped data, reported as a panic
/// rather than a silent fallback scheme.
#[must_use]
pub fn shipped_color_schemes() -> &'static [ColorSchemeDef] {
    static SCHEMES: OnceLock<Vec<ColorSchemeDef>> = OnceLock::new();
    SCHEMES.get_or_init(|| {
        SCHEME_TEXTS
            .iter()
            .map(|text| {
                parse_color_scheme(text)
                    .expect("shipped color scheme parses and validates")
            })
            .collect()
    })
}

/// Every built-in scheme name, in picker order.
#[must_use]
pub fn color_scheme_names() -> Vec<&'static str> {
    shipped_color_schemes()
        .iter()
        .map(ColorSchemeDef::name)
        .collect()
}

/// The built-in scheme a name denotes, if any does.
#[must_use]
pub fn color_scheme_def(name: &str) -> Option<&'static ColorSchemeDef> {
    shipped_color_schemes()
        .iter()
        .find(|scheme| scheme.name == name)
}

/// The preserved legacy schemes, exempt from legibility floors.
const LEGACY_SCHEME_NAMES: [&str; 2] = ["default", "contrast"];

/// Whether a scheme name denotes a preserved legacy scheme.
#[must_use]
pub fn is_legacy_color_scheme(name: &str) -> bool {
    LEGACY_SCHEME_NAMES.contains(&name)
}

/// How a scheme resolved at the decided depth, for picker annotation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolutionPath {
    /// Every entry resolved from a named-alias primary.
    Alias,
    /// At least one entry used an authored depth alternate.
    AuthoredAlternate,
    /// At least one hex primary quantized down the ladder.
    Quantized,
}

impl ResolutionPath {
    /// This path's name, for display.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ResolutionPath::Alias => "alias",
            ResolutionPath::AuthoredAlternate => "authored alternate",
            ResolutionPath::Quantized => "quantized",
        }
    }
}

/// A scheme resolved for one depth: the full role-to-style table plus
/// the root background color, computed once and cached by the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedColorScheme {
    name: String,
    styles: [Style; 16],
    background: Option<Color>,
    path: ResolutionPath,
}

impl Default for ResolvedColorScheme {
    /// The `default` scheme at truecolor depth: the long-standing look.
    fn default() -> Self {
        resolve_named_color_scheme("default", ColorDepth::TrueColor)
            .expect("the default scheme is built in")
    }
}

impl ResolvedColorScheme {
    /// The built-in scheme a name denotes, resolved for a depth.
    #[must_use]
    pub fn named(name: &str, depth: ColorDepth) -> Option<Self> {
        resolve_named_color_scheme(name, depth)
    }

    /// This scheme's registry name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The root background to paint the whole frame, if declared.
    #[must_use]
    pub const fn background(&self) -> Option<Color> {
        self.background
    }

    /// How this resolution was reached at its depth.
    #[must_use]
    pub const fn resolution_path(&self) -> ResolutionPath {
        self.path
    }

    /// The style this scheme gives a role: its foreground and background
    /// colors, without modifiers. Call sites add emphasis (`BOLD`, `DIM`)
    /// themselves; the scheme owns palette, not weight.
    #[must_use]
    pub fn style(&self, role: Role) -> Style {
        self.styles[role.position()]
    }
}

/// How a scheme definition resolves at a depth: alias-only, authored
/// alternates involved, or quantization involved.
#[must_use]
pub fn resolution_path(
    definition: &ColorSchemeDef,
    depth: ColorDepth,
) -> ResolutionPath {
    resolve_color_scheme(definition, depth).path
}

/// The scheme a name denotes, resolved for a depth.
#[must_use]
pub fn resolve_named_color_scheme(
    name: &str,
    depth: ColorDepth,
) -> Option<ResolvedColorScheme> {
    color_scheme_def(name)
        .map(|definition| resolve_color_scheme(definition, depth))
}

/// Resolves a scheme definition for a depth, quantizing hex primaries
/// that carry no authored alternate for it.
///
/// Reduction is nearest-entry by squared Euclidean distance with
/// strict-less comparison, scanning named entries first, then the
/// 6×6×6 cube, then the gray ramp — so ties keep the first-seen entry,
/// including named entries that duplicate cube values.
#[must_use]
pub fn resolve_color_scheme(
    definition: &ColorSchemeDef,
    depth: ColorDepth,
) -> ResolvedColorScheme {
    let mut path = ResolutionPath::Alias;
    let mut resolve_channel = |spec: &ChannelSpec| -> Color {
        match resolve_spec(spec, depth) {
            (color, ResolutionPath::Alias) => color,
            (color, channel_path) => {
                path = stronger_path(path, channel_path);
                color
            },
        }
    };
    let mut styles = [Style::default(); 16];
    for role in Role::ALL {
        let spec = definition.roles[role.position()];
        let mut style = Style::default();
        if let Some(fg) = spec.fg {
            style = style.fg(resolve_channel(&fg));
        }
        if let Some(bg) = spec.bg {
            style = style.bg(resolve_channel(&bg));
        }
        styles[role.position()] = style;
    }
    let background = definition.background.map(|spec| resolve_channel(&spec));
    ResolvedColorScheme {
        name: definition.name.clone(),
        styles,
        background,
        path,
    }
}

fn stronger_path(
    left: ResolutionPath,
    right: ResolutionPath,
) -> ResolutionPath {
    match (left, right) {
        (ResolutionPath::AuthoredAlternate, _)
        | (_, ResolutionPath::AuthoredAlternate) => {
            ResolutionPath::AuthoredAlternate
        },
        (ResolutionPath::Quantized, _) | (_, ResolutionPath::Quantized) => {
            ResolutionPath::Quantized
        },
        _ => ResolutionPath::Alias,
    }
}

fn resolve_spec(
    spec: &ChannelSpec,
    depth: ColorDepth,
) -> (Color, ResolutionPath) {
    match depth {
        ColorDepth::TrueColor => match spec.primary {
            Primary::Named(color) => (color, ResolutionPath::Alias),
            Primary::Hex((r, g, b)) => {
                (Color::Rgb(r, g, b), ResolutionPath::Alias)
            },
        },
        ColorDepth::Color256 => match spec.ansi256 {
            Some(Alternate256::Index(index)) => {
                (Color::Indexed(index), ResolutionPath::AuthoredAlternate)
            },
            Some(Alternate256::Named(color)) => {
                (color, ResolutionPath::AuthoredAlternate)
            },
            None => match spec.primary {
                Primary::Named(color) => (color, ResolutionPath::Alias),
                Primary::Hex(rgb) => (
                    Color::Indexed(nearest_256(rgb)),
                    ResolutionPath::Quantized,
                ),
            },
        },
        ColorDepth::Color16 => match spec.ansi16 {
            Some(color) => (color, ResolutionPath::AuthoredAlternate),
            None => match spec.primary {
                Primary::Named(color) => (color, ResolutionPath::Alias),
                Primary::Hex(rgb) => {
                    (nearest_named_color(rgb), ResolutionPath::Quantized)
                },
            },
        },
    }
}

/// The reference triplet a resolved color claims for contrast purposes:
/// named slots at their VGA values, indices at their palette values,
/// RGB as written.
fn reference_rgb(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Indexed(index) => palette256_reference(index),
        named => NAMED_COLORS
            .iter()
            .find(|(_, candidate, _)| *candidate == named)
            .map_or((0, 0, 0), |(_, _, reference)| *reference),
    }
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let linearize = |channel: u8| -> f64 {
        let scaled = f64::from(channel) / 255.0;
        if scaled <= 0.03928 {
            scaled / 12.92
        } else {
            ((scaled + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

fn contrast_ratio(foreground: (u8, u8, u8), background: (u8, u8, u8)) -> f64 {
    let first = relative_luminance(foreground);
    let second = relative_luminance(background);
    let (lighter, darker) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

#[cfg(test)]
mod tests;
