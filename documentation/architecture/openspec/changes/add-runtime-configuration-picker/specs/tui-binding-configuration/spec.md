## ADDED Requirements

### Requirement: Runtime Binding Preset Selection

The TUI SHALL allow selecting binding presets at runtime from the
Configuration picker, without restart. The selectable options SHALL be:
the configured preset list from `ui.toml`, the embedded base with no
presets, and each shipped named preset, applied singly in this change.
The picker SHALL display the resulting ordered preset list for the
candidate before confirmation and SHALL annotate presets that speak only
for the enhanced terminal capability class when the running terminal is
in the standard class.

Committing a selection SHALL rebuild the effective binding table from a
candidate configuration whose preset names and rows come from the
selection while the operator's own configured rows and macOS
primary-modifier selection carry over unchanged. Operator rows SHALL
remain in the top tier above presets, including explicit unbindings,
whose fall-through to the next context is preserved exactly as at
launch; remembered and session selections SHALL NOT introduce row-level
unbind markers. The candidate SHALL be validated before it takes
effect: at least one quit action SHALL remain reachable on each
capability class, under the same rule that governs load-time validation
(reachability of quitting, not survival of every quit chord). A
candidate that fails validation SHALL NOT be applied, and the refusal
SHALL name the unreachable behavior.

Reset for bindings SHALL clear the session selection and the remembered
preset pin and SHALL reload the configured binding group as a whole
through the validated loaders; a group that currently fails validation
keeps the effective table in force and reports the fault. Selecting a
preset at runtime SHALL NOT modify `ui.toml`.

#### Scenario: A shipped preset applies without restart

- **WHEN** the operator confirms a shipped binding preset in the picker
- **THEN** the effective binding table is rebuilt with that preset's rows
- **AND** every surface (dispatch, help, hints) reflects it immediately

#### Scenario: Operator rows stay above the selected preset

- **WHEN** `ui.toml` declares its own row for a chord a preset also binds
- **AND** the operator selects that preset at runtime
- **THEN** the operator row still wins
- **AND** an explicit operator unbinding still answers nothing for its
  context and falls through exactly as it did at launch

#### Scenario: A selection that strands quitting is refused

- **WHEN** a candidate preset selection would leave one of the
  capability classes with no reachable quit action (it loses its last
  reachable quit)
- **THEN** the selection is not applied
- **AND** the refusal names quitting as the unreachable behavior

#### Scenario: Enhanced-only presets are annotated on standard terminals

- **WHEN** the running terminal is in the standard capability class
- **AND** the picker lists a preset whose rows speak only for the
  enhanced class
- **THEN** the option is annotated as contributing nothing there
- **AND** selecting it does not move send onto a chord that cannot
  arrive

#### Scenario: Reset reloads the configured group

- **WHEN** a session or remembered preset selection is active
- **AND** the operator chooses Reset for bindings
- **THEN** the effective table is rebuilt from the current validated
  `ui.toml` binding group
- **AND** the remembered preset pin is removed

#### Scenario: Runtime selection never writes operator configuration

- **WHEN** the operator applies or remembers a preset selection
- **THEN** `ui.toml` is neither created nor modified
