use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
};

use super::super::super::actions::{
    Action, binding_lookup_order, effective_binding_for,
};
use super::super::super::state::{
    AppState, BindingPresetOption, ConfigurationPickerMode,
    display_preset_list,
};
use super::super::geometry::centered_rect;
use crate::tui::Role;
use crate::tui::theme::{resolution_path, shipped_color_schemes};

/// Renders the Configuration picker: color-scheme and keybinding-preset
/// modes over one overlay, with provenance for the effective selection
/// and the chords that commit it.
pub(in crate::tui::render) fn render_configuration_picker_overlay(
    frame: &mut Frame,
    state: &mut AppState,
) {
    let popup = centered_rect(72, 72, frame.area());
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .title("Configuration");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let header = header_lines(state);
    let header_height = u16::try_from(header.len()).unwrap_or(1).max(1);
    let hints = hint_lines(state);
    let hint_height = u16::try_from(
        Paragraph::new(hints.clone())
            .wrap(ratatui::widgets::Wrap { trim: false })
            .line_count(inner.width),
    )
    .unwrap_or(1)
    .max(1);
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(hint_height),
        ])
        .split(inner);

    frame.render_widget(Paragraph::new(header), sections[0]);
    frame.render_widget(
        Paragraph::new(Line::from(mode_tabs(state))),
        sections[1],
    );

    let items = match state.configuration_picker_mode {
        ConfigurationPickerMode::ColorScheme => color_scheme_items(state),
        ConfigurationPickerMode::Keybindings => binding_preset_items(state),
    };
    let mut list_state = ListState::default();
    list_state.select(Some(state.configuration_picker_index));
    let list = List::new(items)
        .highlight_style(state.color_scheme.style(Role::Selection));
    frame.render_stateful_widget(list, sections[2], &mut list_state);

    frame.render_widget(Paragraph::new(result_line(state)), sections[3]);
    let visible = hints.len().min(usize::from(sections[4].height));
    frame.render_widget(
        Paragraph::new(hints[..visible].to_vec())
            .wrap(ratatui::widgets::Wrap { trim: false }),
        sections[4],
    );
}

fn mode_tabs(state: &AppState) -> Vec<Span<'static>> {
    let tab = |label: &str, active: bool| {
        let style = if active {
            state
                .color_scheme
                .style(Role::Accent)
                .add_modifier(Modifier::BOLD)
        } else {
            state.color_scheme.style(Role::Muted)
        };
        Span::styled(format!("[{label}]"), style)
    };
    vec![
        tab(
            "Color scheme",
            state.configuration_picker_mode
                == ConfigurationPickerMode::ColorScheme,
        ),
        Span::raw("  "),
        tab(
            "Keybindings",
            state.configuration_picker_mode
                == ConfigurationPickerMode::Keybindings,
        ),
    ]
}

fn header_lines(state: &AppState) -> Vec<Line<'static>> {
    match state.configuration_picker_mode {
        ConfigurationPickerMode::ColorScheme => {
            let provenance = state.color_scheme_provenance();
            let mut lines = vec![Line::from(format!(
                "Color scheme: {} ({})",
                provenance.effective,
                provenance.source.label()
            ))];
            if let Some(remembered) = &provenance.remembered {
                lines.push(Line::from(format!(
                    "Remembered: {} ({})",
                    remembered,
                    state.ui_preferences_path.display()
                )));
            }
            if let Some(warning) = &provenance.pin_warning {
                lines.push(Line::from(format!(
                    "Disk pin still active: {warning}"
                )));
            }
            lines.push(Line::from(format!(
                "Configured: {} ({})",
                provenance
                    .configured
                    .as_deref()
                    .unwrap_or("built-in default"),
                state.configured_ui_path.as_ref().map_or_else(
                    || "no ui.toml".to_string(),
                    |path| path.display().to_string()
                )
            )));
            lines
        },
        ConfigurationPickerMode::Keybindings => {
            let provenance = state.binding_presets_provenance();
            let mut lines = vec![Line::from(format!(
                "Binding presets: {} ({})",
                display_preset_list(&provenance.effective),
                provenance.source.label()
            ))];
            if let Some(remembered) = &provenance.remembered {
                lines.push(Line::from(format!(
                    "Remembered: {} ({})",
                    display_preset_list(remembered),
                    state.ui_preferences_path.display()
                )));
            }
            if let Some(warning) = &provenance.pin_warning {
                lines.push(Line::from(format!(
                    "Disk pin still active: {warning}"
                )));
            }
            lines.push(Line::from(format!(
                "Configured: {} ({})",
                display_preset_list(&provenance.configured),
                state.configured_ui_path.as_ref().map_or_else(
                    || "no ui.toml".to_string(),
                    |path| path.display().to_string()
                )
            )));
            lines
        },
    }
}

fn color_scheme_items(state: &AppState) -> Vec<ListItem<'static>> {
    let provenance = state.color_scheme_provenance();
    shipped_color_schemes()
        .iter()
        .map(|definition| {
            let name = definition.name();
            let mut label = format!(
                "{} · {}",
                name,
                resolution_path(definition, state.color_depth).name()
            );
            if name == provenance.effective {
                label.push_str(" [effective]");
            }
            if provenance.remembered.as_deref() == Some(name) {
                label.push_str(" [remembered]");
            }
            if provenance.configured.as_deref() == Some(name) {
                label.push_str(" [configured]");
            }
            let style = if name == provenance.effective {
                state
                    .color_scheme
                    .style(Role::Accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(Span::styled(label, style)))
        })
        .collect()
}

fn binding_preset_items(state: &AppState) -> Vec<ListItem<'static>> {
    let provenance = state.binding_presets_provenance();
    let standard_class =
        !state.keyboard_enhancement().disambiguates_modified_keys();
    state
        .binding_options()
        .iter()
        .map(|option| {
            let label = match option {
                BindingPresetOption::Configured => {
                    format!(
                        "Configured — {}",
                        display_preset_list(&provenance.configured)
                    )
                },
                BindingPresetOption::Base => "Base (no presets)".to_string(),
                BindingPresetOption::Shipped(name) => {
                    let mut label = name.clone();
                    if standard_class && state.preset_is_enhanced_only(name) {
                        label.push_str(" [enhanced terminals only]");
                    }
                    label
                },
            };
            let effective = option.resulting_presets(&provenance.configured)
                == provenance.effective;
            let style = if effective {
                state
                    .color_scheme
                    .style(Role::Accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(Span::styled(label, style)))
        })
        .collect()
}

fn result_line(state: &AppState) -> Line<'static> {
    match state.configuration_picker_mode {
        ConfigurationPickerMode::ColorScheme => Line::from(format!(
            "Resolution: {} at {} depth",
            state.color_scheme.resolution_path().name(),
            state.color_depth.name()
        )),
        ConfigurationPickerMode::Keybindings => {
            let options = state.binding_options();
            let selected = options
                .get(state.configuration_picker_index)
                .map(|option| {
                    option
                        .resulting_presets(&state.configured_binding_presets())
                })
                .unwrap_or_default();
            Line::from(format!(
                "Resulting presets: {}",
                display_preset_list(&selected)
            ))
        },
    }
}

fn hint_lines(state: &AppState) -> Vec<Line<'static>> {
    let order = binding_lookup_order(state);
    let mut spans: Vec<Span<'static>> = Vec::new();
    for action in [
        Action::MoveNextConfigurationSelection,
        Action::SwitchConfigurationPickerMode,
        Action::ApplyConfigurationSelection,
        Action::ApplyAndRememberConfigurationSelection,
        Action::ResetConfigurationSelection,
        Action::CloseConfigurationPicker,
    ] {
        if let Some(entry) =
            effective_binding_for(&state.bindings, &order, action)
        {
            if !spans.is_empty() {
                spans.push(Span::raw("   "));
            }
            spans.push(Span::styled(
                entry.primary_chord().to_string(),
                state
                    .color_scheme
                    .style(Role::Attention)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(format!(" {}", entry.detail())));
        }
    }
    // One logical line; the caller reserves its wrapped row count at the
    // popup width and Paragraph wrapping does the rest.
    vec![Line::from(spans)]
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::tui::actions::{
        Action, BindingConfiguration, ConfiguredAction, ConfiguredBinding,
        parse_chord,
    };
    use crate::tui::state::{LaunchSelection, TuiLaunchOptions};

    fn picker_state(bindings: Option<BindingConfiguration>) -> AppState {
        AppState::new(TuiLaunchOptions {
            namespace: "agentmux".to_string(),
            sender_session: "tui".to_string(),
            relay_socket: std::path::PathBuf::from(
                "/tmp/agentmux-configuration-overlay-test.sock",
            ),
            look_lines: None,
            available_bundles: vec!["agentmux".to_string()],
            bindings,
            color_scheme: crate::tui::ResolvedColorScheme::default(),
            selection: LaunchSelection::default(),
        })
    }

    fn rendered_text(state: &mut AppState) -> String {
        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|frame| render_configuration_picker_overlay(frame, state))
            .expect("draw picker");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for row in 0..24 {
            for column in 0..80 {
                text.push_str(buffer[(column, row)].symbol());
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn hints_wrap_and_show_consent_chords_at_80_columns() {
        let mut state = picker_state(None);
        state.open_configuration_picker();
        let text = rendered_text(&mut state);
        assert!(text.contains("Apply and"), "remember hint wraps on: {text}");
        assert!(text.contains("remember"), "remember hint visible: {text}");
        assert!(text.contains("Reset"), "reset hint visible: {text}");
        assert!(text.contains("F8"), "remember chord advertised: {text}");
    }

    #[test]
    fn hints_do_not_advertise_a_globally_shadowed_chord() {
        let shadow = BindingConfiguration {
            presets: Vec::new(),
            preset_rows: Vec::new(),
            primary_modifier_on_macos: None,
            rows: vec![ConfiguredBinding {
                context: crate::tui::BindingContext::Global,
                chord: parse_chord("f8").expect("chord parses"),
                enhanced: Some(ConfiguredAction::Invoke(Action::Quit)),
                standard: Some(ConfiguredAction::Invoke(Action::Quit)),
            }],
        };
        let mut state = picker_state(Some(shadow));
        state.open_configuration_picker();
        let text = rendered_text(&mut state);
        assert!(
            !text.contains("F8"),
            "the shadowed remember chord is not advertised: {text}"
        );
        assert!(
            text.contains("Apply selection") && text.contains("Reset"),
            "other consent hints still render: {text}"
        );
    }
}
