use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    path::PathBuf,
    rc::Rc,
};

use ratatui::widgets::ListState;

use crate::{
    relay::{RelayError, RelayStreamSession},
    runtime::error::RuntimeError,
    transports::StructuredEntry,
};

use super::target::{
    ToCompletionState, append_recipient_token,
    current_recipient_token_context, matching_recipient_candidates,
    merge_tui_targets, sender_bound_bundle,
};

mod compose;
mod history;
mod relay;

pub(crate) use compose::{BindingPresetOption, display_preset_list};

use super::actions::{
    BindingConfiguration, CapabilityClass, ConfiguredBinding,
    EffectiveBindings, ShippedPresetChoice,
};
use super::keyboard::KeyboardEnhancement;
use super::status::BundleStatusDisplay;
use super::theme::{ColorDepth, ResolvedColorScheme};

const STATUS_HISTORY_MAXIMUM: usize = 6;
const EVENT_HISTORY_MAXIMUM: usize = 64;
const CHAT_HISTORY_MAXIMUM: usize = 256;
const SEEN_STREAM_IDS_MAXIMUM: usize = 1024;

#[derive(Clone, Debug)]
pub(crate) enum ChatHistoryDirection {
    Outgoing,
    Incoming,
}

#[derive(Clone, Debug)]
pub(crate) struct ChatHistoryEntry {
    pub direction: ChatHistoryDirection,
    pub peer_session: String,
    pub body: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LookSnapshotFormat {
    Lines,
    StructuredEntriesV1,
}

/// Reloads the configured baseline (color scheme + binding group) through
/// the validated loaders, for the Configuration picker's Reset.
///
/// Injected by the launch seam, which sits above both the configuration
/// and TUI layers: the workbench itself never reads operator
/// configuration files, so Reset's re-read crosses through this closure
/// rather than through a reverse dependency.
#[derive(Clone)]
pub struct BaselineReloader(
    pub(crate) Rc<dyn Fn() -> Result<ConfiguredBaseline, RuntimeError>>,
);

impl BaselineReloader {
    /// Wraps a baseline-loading closure.
    #[must_use]
    pub fn new(
        load: impl Fn() -> Result<ConfiguredBaseline, RuntimeError> + 'static,
    ) -> Self {
        Self(Rc::new(load))
    }

    /// Runs the reload.
    ///
    /// # Errors
    ///
    /// Returns the loader's fault: malformed or invalid operator
    /// configuration.
    pub fn load(&self) -> Result<ConfiguredBaseline, RuntimeError> {
        (self.0)()
    }
}

impl std::fmt::Debug for BaselineReloader {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("BaselineReloader(..)")
    }
}

/// One freshly validated configured baseline, as Reset consumes it.
#[derive(Clone, Debug)]
pub struct ConfiguredBaseline {
    /// The configured color-scheme name, absent when `ui.toml` selects
    /// none (the built-in default then applies).
    pub color_scheme_name: Option<String>,
    /// The configured binding group, absent when `ui.toml` declares none.
    pub bindings: Option<BindingConfiguration>,
}

/// The selection inputs resolved at launch: configured snapshot,
/// remembered pins, terminal depth, the shipped-preset catalog, and the
/// remembered-preferences location.
#[derive(Clone)]
pub struct LaunchSelection {
    /// The color scheme `ui.toml` names, validated, if any.
    pub configured_color_scheme: Option<String>,
    /// The remembered color-scheme pin, if the preferences file held one.
    pub remembered_color_scheme: Option<String>,
    /// The remembered binding-preset list, if pinned.
    pub remembered_binding_presets: Option<Vec<String>>,
    /// The terminal color depth decided at startup.
    pub color_depth: ColorDepth,
    /// Every shipped binding preset, resolved for runtime selection.
    pub shipped_binding_presets: Vec<ShippedPresetChoice>,
    /// Where remembered pins are persisted (state root).
    pub ui_preferences_path: PathBuf,
    /// The effective `ui.toml` path, for provenance display; absent when
    /// no layer supplied one.
    pub configured_ui_path: Option<PathBuf>,
    /// Faults from loading remembered pins, surfaced as status entries at
    /// construction rather than failing launch.
    pub remembered_faults: Vec<String>,
    /// Reloads the configured baseline for Reset; absent in tests that
    /// never reset, where the launch snapshot stands in.
    pub baseline_reloader: Option<BaselineReloader>,
}

impl Default for LaunchSelection {
    fn default() -> Self {
        Self {
            configured_color_scheme: None,
            remembered_color_scheme: None,
            remembered_binding_presets: None,
            color_depth: ColorDepth::TrueColor,
            shipped_binding_presets: Vec::new(),
            ui_preferences_path: PathBuf::new(),
            configured_ui_path: None,
            remembered_faults: Vec::new(),
            baseline_reloader: None,
        }
    }
}

impl std::fmt::Debug for LaunchSelection {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("LaunchSelection")
            .field("configured_color_scheme", &self.configured_color_scheme)
            .field("remembered_color_scheme", &self.remembered_color_scheme)
            .field(
                "remembered_binding_presets",
                &self.remembered_binding_presets,
            )
            .field("color_depth", &self.color_depth)
            .field("shipped_binding_presets", &self.shipped_binding_presets)
            .field("ui_preferences_path", &self.ui_preferences_path)
            .field("baseline_reloader", &self.baseline_reloader.is_some())
            .finish()
    }
}

/// Where an effective selection came from, for provenance display.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectionSource {
    /// Chosen in this session through the Configuration picker.
    Session,
    /// Remembered on this machine from an earlier explicit pin.
    Remembered,
    /// Declared by the effective `ui.toml`.
    Configured,
    /// Built-in default; nothing configured or remembered.
    BuiltIn,
}

impl SelectionSource {
    /// This source's display label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            SelectionSource::Session => "session",
            SelectionSource::Remembered => "remembered",
            SelectionSource::Configured => "configured",
            SelectionSource::BuiltIn => "built-in",
        }
    }
}

/// Which mode of the Configuration picker is showing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ConfigurationPickerMode {
    /// Color scheme selection.
    #[default]
    ColorScheme,
    /// Binding-preset selection.
    Keybindings,
}

#[derive(Clone, Debug)]
pub struct TuiLaunchOptions {
    pub namespace: String,
    pub sender_session: String,
    pub relay_socket: PathBuf,
    pub look_lines: Option<u64>,
    pub available_bundles: Vec<String>,
    /// The operator's validated binding group as configured, absent where
    /// their `ui.toml` declares none or does not exist. This is the
    /// configured snapshot; a remembered preset pin layers over it at
    /// construction (see [`LaunchSelection`]).
    pub bindings: Option<BindingConfiguration>,
    /// The color scheme in force at launch, already resolved for the
    /// decided depth from the remembered-or-configured selection.
    ///
    /// A launch option for the same reason as the bindings: rendering reads
    /// it everywhere, and handing it in here makes an unconfigured default
    /// impossible rather than a fallback scattered across renderers.
    pub color_scheme: ResolvedColorScheme,
    /// Selection inputs resolved at launch: configured and remembered
    /// selections per axis, depth, shipped-preset catalog, and the
    /// baseline reloader behind Reset.
    pub selection: LaunchSelection,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FocusField {
    #[default]
    To,
    Message,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ScreenMode {
    #[default]
    Communication,
    Interaction,
}

/// Which column of the unified bundle+session picker currently has keyboard
/// focus. The filter and Up/Down navigation apply to the focused column; the
/// other column shows its full (unfiltered) list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PickerColumn {
    Bundles,
    #[default]
    Sessions,
}

#[derive(Clone, Debug)]
pub(crate) struct StatusEntry {
    pub code: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Recipient {
    pub session_name: String,
    pub display_name: Option<String>,
    pub ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingChoiceEntry {
    pub choice_request_id: String,
    pub message_id: Option<String>,
    pub target_session: Option<String>,
    pub requested_kind: Option<String>,
    pub requested_details: Option<serde_json::Value>,
    pub enqueued_at: Option<String>,
    pub options: Vec<PendingChoiceOption>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingChoiceOption {
    pub option_id: String,
    pub name: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug)]
pub(crate) struct AppState {
    pub namespace: String,
    pub sender_session: String,
    relay_socket: PathBuf,
    relay_stream: RelayStreamSession,
    look_lines: Option<u64>,
    pub recipients: Vec<Recipient>,
    /// Relay-wide To-field completion candidates as full `session@bundle`
    /// principal ids, spanning every available bundle other than the active
    /// `namespace` (whose sessions are already offered via `recipients`, which
    /// the relay returns as canonical `session@bundle` ids too). Refreshed
    /// eagerly on the same cadence as `recipients`; kept separate so the
    /// recipient picker stays scoped to the active bundle.
    pub cross_bundle_candidates: Vec<String>,
    pub bundle_status: Option<BundleStatusDisplay>,
    pub last_selected_recipient: Option<String>,
    pub available_bundles: Vec<String>,
    pub picker_open: bool,
    pub picker_focus: PickerColumn,
    pub picker_filter: String,
    pub events_overlay_open: bool,
    pub help_overlay_open: bool,
    /// Rows the help overlay's columns are drawn past.
    ///
    /// Counted from the start of the content, unlike `chat_history_scroll`,
    /// which counts back from the newest entry. Help is a document read
    /// downward and has no newest end to anchor to.
    help_overlay_scroll: usize,
    /// Viewport bounds for that offset, published by the renderer.
    ///
    /// How many rows a column occupies is a function of wrapping at the width
    /// it was drawn at, which nothing outside the renderer knows. They are
    /// therefore a frame behind; the overlay is drawn on the frame that opens
    /// it, so no operator-reachable sequence reads them before they are set.
    help_overlay_page_rows: usize,
    help_overlay_maximum_scroll: usize,
    pub picker_session_state: ListState,
    pub picker_bundle_state: ListState,
    pub mode: ScreenMode,
    pub focus: FocusField,
    /// Startup keyboard-enhancement probe outcome. Defaults to `Unsupported` —
    /// the same reporting a terminal without the protocol gives — and `run`
    /// overwrites it with the real probe result before the event loop starts.
    ///
    /// Written through [`AppState::set_keyboard_enhancement`], because the
    /// effective table is built from it and a bare assignment would leave the
    /// two disagreeing.
    keyboard_enhancement: KeyboardEnhancement,
    /// The binding configuration in force: the configured snapshot with
    /// any remembered or session preset selection applied over its preset
    /// tier. Operator rows are never altered by selection.
    binding_configuration: Option<BindingConfiguration>,
    /// The configured binding snapshot as loaded (and refreshed by Reset),
    /// kept so Reset can return to it and provenance can name it.
    configured_bindings: Option<BindingConfiguration>,
    /// The bindings in force: what the operator configured over what ships.
    /// Dispatch resolves against this, and generated presentation reads it.
    pub bindings: EffectiveBindings,
    /// The color scheme in force: every color in rendering resolves
    /// through it.
    pub color_scheme: ResolvedColorScheme,
    /// The terminal color depth decided at startup.
    pub(crate) color_depth: ColorDepth,
    /// The color scheme `ui.toml` names, if any.
    configured_color_scheme_name: Option<String>,
    /// The remembered color-scheme pin loaded at launch, if any.
    remembered_color_scheme_name: Option<String>,
    /// The color scheme chosen in this session, if any.
    session_color_scheme_name: Option<String>,
    /// The remembered binding-preset pin loaded at launch, if any.
    remembered_binding_presets: Option<Vec<String>>,
    /// The binding presets chosen in this session, if any.
    session_binding_presets: Option<Vec<String>>,
    /// Why a remembered color-scheme pin could not be cleared/persisted,
    /// kept separate from effective provenance: after a failed removal
    /// the in-memory source is configured/built-in while the disk pin
    /// still activates next launch.
    color_scheme_pin_warning: Option<String>,
    /// Why a remembered binding-presets pin could not be
    /// cleared/persisted; see `color_scheme_pin_warning`.
    binding_presets_pin_warning: Option<String>,
    /// Every shipped binding preset, resolved for runtime selection.
    shipped_binding_presets: Vec<ShippedPresetChoice>,
    /// Where remembered pins are persisted (state root).
    pub(crate) ui_preferences_path: PathBuf,
    /// The effective `ui.toml` path, for provenance display.
    pub(crate) configured_ui_path: Option<PathBuf>,
    /// Reloads the configured baseline for Reset.
    baseline_reloader: Option<BaselineReloader>,
    /// Schemes resolved this run, keyed by name, so preview and apply
    /// never re-derive a resolution.
    resolved_scheme_cache: HashMap<String, ResolvedColorScheme>,
    /// Whether the Configuration picker overlay is open.
    pub configuration_picker_open: bool,
    /// Which Configuration picker mode is showing.
    pub(crate) configuration_picker_mode: ConfigurationPickerMode,
    /// The picker's selected row within its mode.
    pub(crate) configuration_picker_index: usize,
    /// The effective scheme (and its session selection) to restore when a
    /// color preview is cancelled, captured when the picker opened.
    configuration_picker_snapshot:
        Option<(ResolvedColorScheme, Option<String>)>,
    pub to_field: String,
    to_cursor_index: usize,
    pub message_field: String,
    message_cursor_index: usize,
    message_cursor_preferred_column: Option<usize>,
    pub raww_draft: String,
    pub(crate) raww_cursor_index: usize,
    raww_cursor_preferred_column: Option<usize>,
    pub look_target: Option<String>,
    pub look_captured_at: Option<String>,
    pub look_snapshot_format: Option<LookSnapshotFormat>,
    pub look_snapshot_lines: Vec<String>,
    pub look_snapshot_entries: Vec<StructuredEntry>,
    pub look_overlay_scroll: usize,
    pub(crate) look_choice_request_index: usize,
    pub(crate) look_choice_option_index: usize,
    pub status_history: VecDeque<StatusEntry>,
    pub event_history: VecDeque<String>,
    pub pending_choices: Vec<PendingChoiceEntry>,
    pub pending_choices_state: ListState,
    pub chat_history: VecDeque<ChatHistoryEntry>,
    chat_history_scroll: usize,
    chat_history_viewport_height: usize,
    chat_history_total_lines: usize,
    pending_delivery_ids: HashSet<String>,
    terminal_delivery_message_ids: HashSet<String>,
    terminal_delivery_message_order: VecDeque<String>,
    seen_incoming_message_ids: HashSet<String>,
    seen_incoming_message_order: VecDeque<String>,
    seen_delivery_outcome_ids: HashSet<String>,
    seen_delivery_outcome_order: VecDeque<String>,
    relay_stream_poll_error_reported: bool,
    to_completion: Option<ToCompletionState>,
    pub should_quit: bool,
}

impl AppState {
    pub fn new(options: TuiLaunchOptions) -> Self {
        let TuiLaunchOptions {
            namespace,
            sender_session,
            relay_socket,
            look_lines,
            available_bundles,
            bindings,
            color_scheme,
            selection,
        } = options;
        let LaunchSelection {
            configured_color_scheme,
            remembered_color_scheme,
            remembered_binding_presets,
            color_depth,
            shipped_binding_presets,
            ui_preferences_path,
            configured_ui_path,
            remembered_faults,
            baseline_reloader,
        } = selection;
        // The effective binding configuration starts from the configured
        // snapshot with any remembered preset pin applied over its preset
        // tier; operator rows are never part of the pin.
        let effective_bindings = match &remembered_binding_presets {
            Some(presets) => {
                let mut effective = bindings.clone().unwrap_or_default();
                effective.presets = presets.clone();
                effective.preset_rows =
                    preset_rows_for(&shipped_binding_presets, presets);
                Some(effective)
            },
            None => bindings.clone(),
        };
        let relay_stream = RelayStreamSession::new(
            relay_socket.clone(),
            namespace.clone(),
            sender_session.clone(),
        );
        let mut state = Self {
            namespace,
            sender_session,
            relay_socket,
            relay_stream,
            look_lines,
            recipients: Vec::new(),
            cross_bundle_candidates: Vec::new(),
            bundle_status: None,
            last_selected_recipient: None,
            available_bundles,
            picker_open: false,
            picker_focus: PickerColumn::Sessions,
            picker_filter: String::new(),
            events_overlay_open: false,
            help_overlay_open: false,
            help_overlay_scroll: 0,
            help_overlay_page_rows: 0,
            help_overlay_maximum_scroll: 0,
            picker_session_state: ListState::default(),
            picker_bundle_state: ListState::default(),
            mode: ScreenMode::Communication,
            focus: FocusField::To,
            keyboard_enhancement: KeyboardEnhancement::default(),
            binding_configuration: effective_bindings,
            configured_bindings: bindings,
            color_scheme,
            color_depth,
            configured_color_scheme_name: configured_color_scheme,
            remembered_color_scheme_name: remembered_color_scheme,
            session_color_scheme_name: None,
            remembered_binding_presets,
            session_binding_presets: None,
            color_scheme_pin_warning: None,
            binding_presets_pin_warning: None,
            shipped_binding_presets,
            ui_preferences_path,
            configured_ui_path,
            baseline_reloader,
            resolved_scheme_cache: HashMap::new(),
            configuration_picker_open: false,
            configuration_picker_mode: ConfigurationPickerMode::ColorScheme,
            configuration_picker_index: 0,
            configuration_picker_snapshot: None,
            // Replaced immediately below, once `self` exists to read the two
            // halves the table is built from.
            bindings: EffectiveBindings::default(),
            to_field: String::new(),
            to_cursor_index: 0,
            message_field: String::new(),
            message_cursor_index: 0,
            message_cursor_preferred_column: None,
            raww_draft: String::new(),
            raww_cursor_index: 0,
            raww_cursor_preferred_column: None,
            look_target: None,
            look_captured_at: None,
            look_snapshot_format: None,
            look_snapshot_lines: Vec::new(),
            look_snapshot_entries: Vec::new(),
            look_overlay_scroll: 0,
            look_choice_request_index: 0,
            look_choice_option_index: 0,
            // Deliberately empty. The startup line names a chord, and which
            // chord that is depends on the probe outcome, which has not
            // arrived yet. The render layer composes it against the effective
            // table as the footer's empty-history fallback.
            status_history: VecDeque::new(),
            event_history: VecDeque::new(),
            pending_choices: Vec::new(),
            pending_choices_state: ListState::default(),
            chat_history: VecDeque::new(),
            chat_history_scroll: 0,
            chat_history_viewport_height: 10,
            chat_history_total_lines: 0,
            pending_delivery_ids: HashSet::new(),
            terminal_delivery_message_ids: HashSet::new(),
            terminal_delivery_message_order: VecDeque::new(),
            seen_incoming_message_ids: HashSet::new(),
            seen_incoming_message_order: VecDeque::new(),
            seen_delivery_outcome_ids: HashSet::new(),
            seen_delivery_outcome_order: VecDeque::new(),
            relay_stream_poll_error_reported: false,
            to_completion: None,
            should_quit: false,
        };
        let launched_scheme = state.color_scheme.clone();
        state
            .resolved_scheme_cache
            .insert(launched_scheme.name().to_string(), launched_scheme);
        for fault in remembered_faults {
            state.push_status(None, fault);
        }
        state.rebuild_bindings();
        state
    }

    /// Records the startup probe outcome and rebuilds the effective table for
    /// the capability class it puts this terminal in.
    pub(crate) fn set_keyboard_enhancement(
        &mut self,
        enhancement: KeyboardEnhancement,
    ) {
        self.keyboard_enhancement = enhancement;
        self.rebuild_bindings();
    }

    /// The startup probe outcome, as the help overlay reports it.
    pub(crate) fn keyboard_enhancement(&self) -> KeyboardEnhancement {
        self.keyboard_enhancement
    }

    /// Builds the bindings in force from the operator's configuration and the
    /// probe outcome now in hand.
    ///
    /// The platform is committed to here rather than passed in: this is the one
    /// caller that has to answer for the machine the TUI is actually running
    /// on, and every other caller of `EffectiveBindings::build` supplies it as
    /// an argument precisely so both arms stay reachable from a test.
    fn rebuild_bindings(&mut self) {
        self.bindings = EffectiveBindings::build(
            self.binding_configuration.as_ref(),
            CapabilityClass::of(
                self.keyboard_enhancement.disambiguates_modified_keys(),
            ),
            cfg!(target_os = "macos"),
        );
    }

    /// Asks the event loop to shut down after the current iteration.
    pub fn request_quit(&mut self) {
        self.should_quit = true;
    }

    pub fn push_status(
        &mut self,
        code: Option<String>,
        message: impl Into<String>,
    ) {
        self.status_history.push_front(StatusEntry {
            code,
            message: message.into(),
        });
        while self.status_history.len() > STATUS_HISTORY_MAXIMUM {
            self.status_history.pop_back();
        }
    }

    pub fn push_runtime_error(&mut self, error: RuntimeError) {
        match error {
            RuntimeError::Validation { code, message } => {
                self.push_status(Some(code), message);
            },
            RuntimeError::InvalidArgument { argument, message } => {
                self.push_status(
                    Some("validation_invalid_arguments".to_string()),
                    format!("invalid argument {argument}: {message}"),
                );
            },
            other => self.push_status(None, other.to_string()),
        }
    }
}

/// The rows the named presets contribute, in the order named, skipping
/// names the catalog does not carry (remembered pins are validated at
/// load, so a miss here is a catalog change between launches).
pub(crate) fn preset_rows_for(
    catalog: &[ShippedPresetChoice],
    presets: &[String],
) -> Vec<ConfiguredBinding> {
    let mut rows = Vec::new();
    for name in presets {
        if let Some(choice) =
            catalog.iter().find(|choice| &choice.name == name)
        {
            rows.extend(choice.rows.iter().cloned());
        }
    }
    rows
}

fn map_relay_error(error: RelayError) -> RuntimeError {
    // Preserve the canonical terminal relay codes the tui-surface raww error
    // taxonomy enumerates as stable, machine-readable status codes: the
    // `validation_*` family, `relay_unavailable`, and `authorization_forbidden`.
    // Without the explicit `authorization_forbidden` arm a relay-enforced
    // permission denial collapses into a generic IO status with no code, even
    // though the spec requires it to surface terminally with its code intact.
    // Every other (internal) code stays an IO status so unexpected relay
    // internals do not leak a code the surface would treat as actionable — but
    // the code is retained in the diagnostic message so the real cause is not
    // collapsed into one opaque string.
    if error.code.starts_with("validation_")
        || error.code == "relay_unavailable"
        || error.code == "authorization_forbidden"
    {
        return RuntimeError::validation(error.code, error.message);
    }
    RuntimeError::io(
        error.message,
        io::Error::other(format!("relay error {}", error.code)),
    )
}

fn map_relay_request_failure(
    socket_path: &std::path::Path,
    source: io::Error,
) -> RuntimeError {
    if is_relay_timeout_error(&source) {
        return RuntimeError::validation(
            "relay_timeout",
            format!(
                "relay timed out at {}; relay may be saturated or unresponsive",
                socket_path.display()
            ),
        );
    }
    if is_relay_unavailable_error(&source) {
        return RuntimeError::validation(
            "relay_unavailable",
            format!(
                "relay is unavailable at {}; start agentmux host relay with matching state-directory",
                socket_path.display()
            ),
        );
    }
    RuntimeError::io(
        format!("relay request failed for {}", socket_path.display()),
        source,
    )
}

fn is_relay_timeout_error(source: &io::Error) -> bool {
    matches!(source.kind(), io::ErrorKind::TimedOut)
}

fn is_relay_unavailable_error(source: &io::Error) -> bool {
    matches!(
        source.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

#[cfg(test)]
mod tests {
    use super::super::ResolvedColorScheme;
    use super::*;

    fn launch_options(theme_name: &str) -> TuiLaunchOptions {
        TuiLaunchOptions {
            namespace: "agentmux".to_string(),
            sender_session: "tui".to_string(),
            relay_socket: std::path::PathBuf::from(
                "/tmp/agentmux-theme-state-test-relay.sock",
            ),
            look_lines: None,
            available_bundles: vec!["agentmux".to_string()],
            bindings: None,
            color_scheme: ResolvedColorScheme::named(
                theme_name,
                crate::tui::ColorDepth::TrueColor,
            )
            .expect("built-in color scheme"),
            selection: Default::default(),
        }
    }

    #[test]
    fn app_state_keeps_the_launched_theme() {
        for name in ["default", "contrast"] {
            let state = AppState::new(launch_options(name));
            assert_eq!(state.color_scheme.name(), name);
        }
    }
}
