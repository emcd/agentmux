//! Configuration picker state: selection, consent, and reset.
//!
//! The picker preview is session state only until an explicit Apply;
//! Remember additionally writes the per-axis pin through the serialized
//! remembered-preferences writer. Reset validates the reloaded baseline
//! before touching memory or disk, then publishes only its own axis.

use crate::runtime::ui_preferences::{
    PreferencesAxisUpdate, update_remembered_axis,
};
use crate::tui::actions::quit_unreachable;
use crate::tui::theme::{
    ResolvedColorScheme, color_scheme_def, resolve_color_scheme,
    shipped_color_schemes,
};

use super::super::{
    AppState, BindingConfiguration, ConfigurationPickerMode, SelectionSource,
    preset_rows_for,
};

/// One selectable binding-preset option in the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BindingPresetOption {
    /// The preset list `ui.toml` declares.
    Configured,
    /// No presets: the embedded base alone.
    Base,
    /// One shipped named preset.
    Shipped(String),
}

impl BindingPresetOption {
    /// The ordered preset list this option installs.
    #[must_use]
    pub fn resulting_presets(&self, configured: &[String]) -> Vec<String> {
        match self {
            BindingPresetOption::Configured => configured.to_vec(),
            BindingPresetOption::Base => Vec::new(),
            BindingPresetOption::Shipped(name) => vec![name.clone()],
        }
    }
}

/// Effective color-scheme selection with its provenance.
#[derive(Clone, Debug)]
pub(crate) struct ColorSchemeProvenance {
    pub effective: String,
    pub source: SelectionSource,
    pub configured: Option<String>,
    pub remembered: Option<String>,
    /// Why the disk pin could not be cleared or persisted, when it
    /// diverges from the in-memory effective source.
    pub pin_warning: Option<String>,
}

/// Effective binding-preset selection with its provenance.
#[derive(Clone, Debug)]
pub(crate) struct BindingPresetsProvenance {
    pub effective: Vec<String>,
    pub source: SelectionSource,
    pub configured: Vec<String>,
    pub remembered: Option<Vec<String>>,
    /// Why the disk pin could not be cleared or persisted.
    pub pin_warning: Option<String>,
}

impl AppState {
    /// The preset list `ui.toml` declares (empty when it declares none).
    pub(crate) fn configured_binding_presets(&self) -> Vec<String> {
        self.configured_bindings
            .as_ref()
            .map_or_else(Vec::new, |configuration| {
                configuration.presets.clone()
            })
    }

    /// The preset list currently in force.
    pub(crate) fn effective_binding_presets(&self) -> Vec<String> {
        self.binding_configuration
            .as_ref()
            .map_or_else(Vec::new, |configuration| {
                configuration.presets.clone()
            })
    }

    /// Effective color scheme and where it came from. A live preview
    /// counts as session selection: it is this session's doing, however
    /// tentative.
    pub(crate) fn color_scheme_provenance(&self) -> ColorSchemeProvenance {
        let previewing =
            self.configuration_picker_snapshot.as_ref().is_some_and(
                |(snapshot, _)| snapshot.name() != self.color_scheme.name(),
            );
        let source = if self.session_color_scheme_name.is_some() || previewing
        {
            SelectionSource::Session
        } else if self.remembered_color_scheme_name.is_some() {
            SelectionSource::Remembered
        } else if self.configured_color_scheme_name.is_some() {
            SelectionSource::Configured
        } else {
            SelectionSource::BuiltIn
        };
        ColorSchemeProvenance {
            effective: self.color_scheme.name().to_string(),
            source,
            configured: self.configured_color_scheme_name.clone(),
            remembered: self.remembered_color_scheme_name.clone(),
            pin_warning: self.color_scheme_pin_warning.clone(),
        }
    }

    /// Effective binding presets and where they came from.
    pub(crate) fn binding_presets_provenance(
        &self,
    ) -> BindingPresetsProvenance {
        let source = if self.session_binding_presets.is_some() {
            SelectionSource::Session
        } else if self.remembered_binding_presets.is_some() {
            SelectionSource::Remembered
        } else if self.configured_bindings.is_some() {
            SelectionSource::Configured
        } else {
            SelectionSource::BuiltIn
        };
        BindingPresetsProvenance {
            effective: self.effective_binding_presets(),
            source,
            configured: self.configured_binding_presets(),
            remembered: self.remembered_binding_presets.clone(),
            pin_warning: self.binding_presets_pin_warning.clone(),
        }
    }

    /// Resolves a scheme at the startup depth, reusing the cached
    /// resolution when this run already computed it.
    pub(crate) fn resolve_scheme_cached(
        &mut self,
        name: &str,
    ) -> Option<ResolvedColorScheme> {
        if let Some(resolved) = self.resolved_scheme_cache.get(name) {
            return Some(resolved.clone());
        }
        let definition = color_scheme_def(name)?;
        let resolved = resolve_color_scheme(definition, self.color_depth);
        self.resolved_scheme_cache
            .insert(name.to_string(), resolved.clone());
        Some(resolved)
    }

    /// Opens the Configuration picker in color-scheme mode, dismissing
    /// the other overlays and capturing the effective scheme so cancel
    /// can restore it.
    pub fn open_configuration_picker(&mut self) {
        if self.configuration_picker_open {
            return;
        }
        self.cancel_configuration_picker();
        self.picker_open = false;
        self.events_overlay_open = false;
        self.help_overlay_open = false;
        self.configuration_picker_open = true;
        self.configuration_picker_mode = ConfigurationPickerMode::ColorScheme;
        self.configuration_picker_snapshot = Some((
            self.color_scheme.clone(),
            self.session_color_scheme_name.clone(),
        ));
        let names = self.scheme_option_names();
        self.configuration_picker_index = names
            .iter()
            .position(|name| name.as_str() == self.color_scheme.name())
            .unwrap_or(0);
    }

    /// Cancels the picker: restores the pre-preview scheme and closes,
    /// persisting nothing.
    pub fn close_configuration_picker(&mut self) {
        self.cancel_configuration_picker();
    }

    /// Cancels any open picker preview and closes it. Called when another
    /// surface takes over so a preview never outlives its picker.
    pub(crate) fn cancel_configuration_picker(&mut self) {
        if !self.configuration_picker_open {
            return;
        }
        if let Some((resolved, session)) =
            self.configuration_picker_snapshot.take()
        {
            self.color_scheme = resolved;
            self.session_color_scheme_name = session;
        }
        self.configuration_picker_open = false;
    }

    /// Switches picker mode without committing: an uncommitted color
    /// preview is discarded.
    pub fn switch_configuration_picker_mode(&mut self) {
        match self.configuration_picker_mode {
            ConfigurationPickerMode::ColorScheme => {
                if let Some((resolved, session)) =
                    self.configuration_picker_snapshot.clone()
                {
                    self.color_scheme = resolved;
                    self.session_color_scheme_name = session;
                }
                self.configuration_picker_mode =
                    ConfigurationPickerMode::Keybindings;
                self.configuration_picker_index = self.binding_option_index();
            },
            ConfigurationPickerMode::Keybindings => {
                self.configuration_picker_mode =
                    ConfigurationPickerMode::ColorScheme;
                let names = self.scheme_option_names();
                self.configuration_picker_index = names
                    .iter()
                    .position(|name| name.as_str() == self.color_scheme.name())
                    .unwrap_or(0);
            },
        }
    }

    /// Moves the picker selection by one row, wrapping. In color-scheme
    /// mode the move previews its scheme live; in keybinding mode it
    /// changes nothing until confirmation.
    pub fn move_configuration_selection(&mut self, delta: isize) {
        match self.configuration_picker_mode {
            ConfigurationPickerMode::ColorScheme => {
                let names = self.scheme_option_names();
                if names.is_empty() {
                    return;
                }
                let next =
                    wrap(self.configuration_picker_index, delta, names.len());
                self.configuration_picker_index = next;
                if let Some(resolved) =
                    self.resolve_scheme_cached(&names[next])
                {
                    self.color_scheme = resolved;
                }
            },
            ConfigurationPickerMode::Keybindings => {
                let count = self.binding_options().len();
                if count == 0 {
                    return;
                }
                self.configuration_picker_index =
                    wrap(self.configuration_picker_index, delta, count);
            },
        }
    }

    /// Applies the current selection. With `remember`, also persists the
    /// axis pin; a persistence failure leaves the session selection
    /// applied and says so.
    pub fn apply_configuration_selection(&mut self, remember: bool) {
        match self.configuration_picker_mode {
            ConfigurationPickerMode::ColorScheme => {
                self.commit_color_selection(remember);
            },
            ConfigurationPickerMode::Keybindings => {
                self.commit_binding_selection(remember);
            },
        }
    }

    fn commit_color_selection(&mut self, remember: bool) {
        let name = self.color_scheme.name().to_string();
        self.session_color_scheme_name = Some(name.clone());
        self.configuration_picker_snapshot = None;
        self.configuration_picker_open = false;
        if !remember {
            self.push_status(
                None,
                format!("Color scheme {name} applied for this session."),
            );
            return;
        }
        match update_remembered_axis(
            &self.ui_preferences_path.clone(),
            PreferencesAxisUpdate::ColorScheme(Some(name.clone())),
        ) {
            Ok(()) => {
                self.remembered_color_scheme_name = Some(name.clone());
                self.color_scheme_pin_warning = None;
                self.push_status(
                    None,
                    format!(
                        "Color scheme {name} applied and remembered ({}).",
                        self.ui_preferences_path.display()
                    ),
                );
            },
            Err(failure) => {
                self.color_scheme_pin_warning = Some(failure.clone());
                self.push_status(
                    None,
                    format!(
                        "Color scheme {name} applied for this session; \
                         remembering failed: {failure} ({})",
                        self.ui_preferences_path.display()
                    ),
                );
            },
        }
    }

    /// The picker options for the keybinding mode, in display order.
    pub(crate) fn binding_options(&self) -> Vec<BindingPresetOption> {
        let mut options =
            vec![BindingPresetOption::Configured, BindingPresetOption::Base];
        options.extend(
            self.shipped_binding_presets.iter().map(|choice| {
                BindingPresetOption::Shipped(choice.name.clone())
            }),
        );
        options
    }

    fn binding_option_index(&self) -> usize {
        let effective = self.effective_binding_presets();
        if effective == self.configured_binding_presets() {
            return 0;
        }
        if effective.is_empty() {
            return 1;
        }
        if effective.len() == 1
            && let Some(position) = self
                .shipped_binding_presets
                .iter()
                .position(|choice| choice.name == effective[0])
        {
            return position + 2;
        }
        0
    }

    /// Builds the candidate configuration for a preset list: the
    /// configured snapshot with its preset tier replaced, operator rows
    /// and primary-modifier selection carried over unchanged.
    fn binding_candidate(&self, presets: &[String]) -> BindingConfiguration {
        let mut candidate =
            self.configured_bindings.clone().unwrap_or_default();
        candidate.presets = presets.to_vec();
        candidate.preset_rows =
            preset_rows_for(&self.shipped_binding_presets, presets);
        candidate
    }

    fn commit_binding_selection(&mut self, remember: bool) {
        let options = self.binding_options();
        let Some(option) = options.get(self.configuration_picker_index) else {
            return;
        };
        let presets =
            option.resulting_presets(&self.configured_binding_presets());
        let candidate = self.binding_candidate(&presets);
        let on_macos = cfg!(target_os = "macos");
        if let Some(classes) = quit_unreachable(Some(&candidate), on_macos) {
            self.push_status(
                Some("validation_configuration_selection".to_string()),
                format!(
                    "Selection refused: quitting would be unreachable under {}.",
                    classes.describe()
                ),
            );
            return;
        }
        self.binding_configuration = Some(candidate);
        self.session_binding_presets = Some(presets.clone());
        self.rebuild_bindings();
        self.configuration_picker_snapshot = None;
        self.configuration_picker_open = false;
        let listed = display_preset_list(&presets);
        if !remember {
            self.push_status(
                None,
                format!("Binding presets {listed} applied for this session."),
            );
            return;
        }
        match update_remembered_axis(
            &self.ui_preferences_path.clone(),
            PreferencesAxisUpdate::BindingPresets(Some(presets.clone())),
        ) {
            Ok(()) => {
                self.remembered_binding_presets = Some(presets);
                self.binding_presets_pin_warning = None;
                self.push_status(
                    None,
                    format!(
                        "Binding presets {listed} applied and remembered ({}).",
                        self.ui_preferences_path.display()
                    ),
                );
            },
            Err(failure) => {
                self.binding_presets_pin_warning = Some(failure.clone());
                self.push_status(
                    None,
                    format!(
                        "Binding presets {listed} applied for this session; \
                         remembering failed: {failure} ({})",
                        self.ui_preferences_path.display()
                    ),
                );
            },
        }
    }

    /// Resets the current mode's axis to its configured baseline:
    /// validate first (no memory or disk change on failure), then persist
    /// pin removal, then swap memory for this axis only.
    pub fn reset_configuration_selection(&mut self) {
        let baseline = match self.reload_baseline() {
            Ok(baseline) => baseline,
            Err(error) => {
                self.push_runtime_error(error);
                return;
            },
        };
        match self.configuration_picker_mode {
            ConfigurationPickerMode::ColorScheme => {
                self.reset_color_selection(baseline);
            },
            ConfigurationPickerMode::Keybindings => {
                self.reset_binding_selection(baseline);
            },
        }
    }

    fn reload_baseline(
        &self,
    ) -> Result<
        super::super::ConfiguredBaseline,
        crate::runtime::error::RuntimeError,
    > {
        match &self.baseline_reloader {
            Some(reloader) => reloader.load(),
            None => Ok(super::super::ConfiguredBaseline {
                color_scheme_name: self.configured_color_scheme_name.clone(),
                bindings: self.configured_bindings.clone(),
            }),
        }
    }

    fn reset_color_selection(
        &mut self,
        baseline: super::super::ConfiguredBaseline,
    ) {
        let name = baseline
            .color_scheme_name
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let Some(candidate) = self.resolve_scheme_cached(&name) else {
            self.push_status(
                Some("validation_configuration_selection".to_string()),
                format!("Reset refused: color scheme {name} is not built in."),
            );
            return;
        };
        // Candidate validated; now remove this axis's pin from current
        // disk state under the lock, whatever this instance knew about
        // it — another TUI may have pinned since launch.
        let mut pin_note = String::new();
        match update_remembered_axis(
            &self.ui_preferences_path.clone(),
            PreferencesAxisUpdate::ColorScheme(None),
        ) {
            Ok(()) => {
                self.remembered_color_scheme_name = None;
                self.color_scheme_pin_warning = None;
            },
            Err(failure) => {
                self.remembered_color_scheme_name = None;
                self.color_scheme_pin_warning = Some(failure.clone());
                pin_note = format!(
                    " Configuration saved; remembered override still active: \
                     clearing the pin failed: {failure} ({})",
                    self.ui_preferences_path.display()
                );
            },
        }
        // Publish this axis only; refresh the bindings snapshot for
        // provenance display without touching its effective state.
        self.configured_color_scheme_name = baseline.color_scheme_name;
        self.configured_bindings = baseline.bindings;
        self.session_color_scheme_name = None;
        self.color_scheme = candidate;
        self.configuration_picker_snapshot = None;
        self.configuration_picker_open = false;
        self.push_status(
            None,
            format!("Color scheme reset to configured {name}.{pin_note}"),
        );
    }

    fn reset_binding_selection(
        &mut self,
        baseline: super::super::ConfiguredBaseline,
    ) {
        let on_macos = cfg!(target_os = "macos");
        if let Some(classes) =
            quit_unreachable(baseline.bindings.as_ref(), on_macos)
        {
            self.push_status(
                Some("validation_configuration_selection".to_string()),
                format!(
                    "Reset refused: quitting would be unreachable under {}.",
                    classes.describe()
                ),
            );
            return;
        }
        let mut pin_note = String::new();
        match update_remembered_axis(
            &self.ui_preferences_path.clone(),
            PreferencesAxisUpdate::BindingPresets(None),
        ) {
            Ok(()) => {
                self.remembered_binding_presets = None;
                self.binding_presets_pin_warning = None;
            },
            Err(failure) => {
                self.remembered_binding_presets = None;
                self.binding_presets_pin_warning = Some(failure.clone());
                pin_note = format!(
                    " Configuration saved; remembered override still active: \
                     clearing the pin failed: {failure} ({})",
                    self.ui_preferences_path.display()
                );
            },
        }
        self.configured_bindings = baseline.bindings.clone();
        self.binding_configuration = baseline.bindings;
        self.session_binding_presets = None;
        self.configured_color_scheme_name = baseline.color_scheme_name;
        self.rebuild_bindings();
        self.configuration_picker_snapshot = None;
        self.configuration_picker_open = false;
        self.push_status(
            None,
            format!(
                "Binding presets reset to configured {}.{pin_note}",
                display_preset_list(&self.configured_binding_presets())
            ),
        );
    }

    /// Whether a shipped preset speaks only for the enhanced terminal
    /// capability class (every row class-qualified, none for standard).
    pub(crate) fn preset_is_enhanced_only(&self, name: &str) -> bool {
        self.shipped_binding_presets
            .iter()
            .find(|choice| choice.name == name)
            .is_some_and(|choice| {
                !choice.rows.is_empty()
                    && choice.rows.iter().all(|row| {
                        row.enhanced.is_some() && row.standard.is_none()
                    })
            })
    }

    /// Built-in scheme names in picker order.
    pub(crate) fn scheme_option_names(&self) -> Vec<String> {
        shipped_color_schemes()
            .iter()
            .map(|scheme| scheme.name().to_string())
            .collect()
    }
}

/// How a preset list is shown in status text and the picker.
pub(crate) fn display_preset_list(presets: &[String]) -> String {
    if presets.is_empty() {
        "(none — embedded base)".to_string()
    } else {
        format!("[{}]", presets.join(", "))
    }
}

fn wrap(index: usize, delta: isize, len: usize) -> usize {
    let len = len.max(1) as isize;
    let wrapped = ((index as isize + delta) % len + len) % len;
    wrapped as usize
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::tui::actions::{
        Action, BindingContext, ConfiguredAction, ConfiguredBinding,
        ShippedPresetChoice, parse_chord,
    };

    fn test_state(temporary: &TempDir) -> AppState {
        let shipped = ShippedPresetChoice {
            name: "test-preset".to_string(),
            rows: vec![ConfiguredBinding {
                context: BindingContext::ComposeMessage,
                chord: parse_chord("enter").expect("chord parses"),
                enhanced: Some(ConfiguredAction::Invoke(
                    Action::InsertMessageNewline,
                )),
                standard: None,
            }],
        };
        AppState::new(crate::tui::TuiLaunchOptions {
            namespace: "agentmux".to_string(),
            sender_session: "tui".to_string(),
            relay_socket: PathBuf::from(
                "/tmp/agentmux-configuration-test.sock",
            ),
            look_lines: None,
            available_bundles: vec!["agentmux".to_string()],
            bindings: None,
            color_scheme: ResolvedColorScheme::default(),
            selection: crate::tui::LaunchSelection {
                shipped_binding_presets: vec![shipped],
                ui_preferences_path: temporary
                    .path()
                    .join("ui-preferences.toml"),
                ..Default::default()
            },
        })
    }

    #[test]
    fn preview_then_cancel_restores_the_launched_scheme() {
        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        state.open_configuration_picker();
        state.move_configuration_selection(1);
        assert_eq!(state.color_scheme.name(), "contrast");
        state.close_configuration_picker();
        assert_eq!(state.color_scheme.name(), "default");
        assert!(!state.configuration_picker_open);
    }

    #[test]
    fn apply_is_session_only_and_remember_persists() {
        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        let path = state.ui_preferences_path.clone();
        state.open_configuration_picker();
        state.move_configuration_selection(1);
        state.apply_configuration_selection(false);
        assert_eq!(state.color_scheme.name(), "contrast");
        assert!(!path.exists(), "plain Apply must not create the file");

        state.open_configuration_picker();
        state.apply_configuration_selection(true);
        assert!(path.exists(), "Apply and Remember creates the file");
        let loaded =
            crate::runtime::ui_preferences::load_remembered_ui_preferences(
                &path,
                &["contrast".to_string()],
                &[],
            );
        assert_eq!(loaded.color_scheme.as_deref(), Some("contrast"));
    }

    #[test]
    fn reset_clears_pin_and_returns_to_configured() {
        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        let path = state.ui_preferences_path.clone();
        state.open_configuration_picker();
        state.move_configuration_selection(1);
        state.apply_configuration_selection(true);
        assert!(path.exists());

        state.open_configuration_picker();
        state.reset_configuration_selection();
        assert_eq!(state.color_scheme.name(), "default");
        assert!(!path.exists(), "resetting the only pin removes the file");
        assert_eq!(
            state.color_scheme_provenance().source,
            SelectionSource::BuiltIn
        );
    }

    #[test]
    fn reset_onto_invalid_baseline_keeps_effective_state() {
        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        state.baseline_reloader =
            Some(crate::tui::BaselineReloader::new(|| {
                Err(crate::runtime::error::RuntimeError::validation(
                    "validation_ui_configuration",
                    "ui.toml is currently invalid".to_string(),
                ))
            }));
        state.open_configuration_picker();
        state.move_configuration_selection(1);
        assert_eq!(state.color_scheme.name(), "contrast");
        state.reset_configuration_selection();
        assert!(state.configuration_picker_open, "failed reset stays open");
        assert_eq!(
            state.color_scheme.name(),
            "contrast",
            "previewed effective scheme is kept"
        );
        assert_eq!(state.session_color_scheme_name, None);
    }

    #[test]
    fn picker_unbound_chord_falls_through_to_mode_row() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        use crate::tui::state::FocusField;

        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        let row = |context, action| ConfiguredBinding {
            context,
            chord: parse_chord("f8").expect("chord parses"),
            enhanced: Some(action),
            standard: Some(action),
        };
        let configured = crate::tui::BindingConfiguration {
            presets: Vec::new(),
            preset_rows: Vec::new(),
            primary_modifier_on_macos: None,
            rows: vec![
                row(
                    BindingContext::ConfigurationPicker,
                    ConfiguredAction::Unbound,
                ),
                row(
                    BindingContext::ComposeTo,
                    ConfiguredAction::Invoke(Action::CycleNextFocus),
                ),
            ],
        };
        state.configured_bindings = Some(configured.clone());
        state.binding_configuration = Some(configured);
        state.set_keyboard_enhancement(
            crate::tui::KeyboardEnhancement::default(),
        );
        state.open_configuration_picker();
        assert_eq!(state.focus, FocusField::To);
        crate::tui::input::handle_event(
            &mut state,
            Event::Key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE)),
        )
        .expect("F8 dispatches");
        assert_eq!(
            state.focus,
            FocusField::Message,
            "the mode row beneath answers after the picker unbinding"
        );
        assert!(state.configuration_picker_open);
    }

    #[test]
    fn binding_preset_applies_without_touching_operator_rows() {
        let temporary = TempDir::new().expect("temporary");
        let mut state = test_state(&temporary);
        state.open_configuration_picker();
        state.switch_configuration_picker_mode();
        // Options: Configured, Base, test-preset. Previous wraps to last.
        state.move_configuration_selection(-1);
        state.apply_configuration_selection(false);
        assert_eq!(
            state.effective_binding_presets(),
            vec!["test-preset".to_string()]
        );
        assert!(!state.configuration_picker_open);
    }
}
