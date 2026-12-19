## ADDED Requirements

### Requirement: Configuration Picker Overlay

The TUI SHALL provide one Configuration picker overlay with selectable
modes for color scheme and keybinding presets. The overlay SHALL be
available in both Communication and Interaction modes, SHALL render on
top of the active mode without changing it, and opening it SHALL dismiss
the recipient picker, help overlay, and delivery events overlay. It
SHALL present, per mode, the effective selection and its source
(session, remembered, configured with its file path, or built-in), the
configured value it may be shadowing, and the chords for Apply, Apply
and Remember, Reset, and cancel, read from the effective binding table.

Switching modes SHALL NOT commit an uncommitted selection. In color
scheme mode, moving the selection SHALL preview that scheme live —
validated and resolved before it is shown — and cancelling SHALL restore
the effective scheme (and its source) that was in force when the picker
opened. In keybinding mode, moving the selection SHALL NOT change the
effective binding table; the mode SHALL display the resulting ordered
preset list the candidate would install.

#### Scenario: Picker opens over either mode without switching it

- **WHEN** the operator opens the Configuration picker in Interaction mode
- **THEN** the overlay opens over the Interaction surface
- **AND** the active mode remains Interaction

#### Scenario: Color preview applies on navigation and cancels cleanly

- **WHEN** the operator moves the color scheme selection
- **THEN** the whole surface repaints in the previewed scheme
- **AND** cancelling restores the scheme that was effective before the
  picker opened

#### Scenario: Mode switch commits nothing

- **WHEN** the operator previews a color scheme and switches to the
  keybinding mode without applying
- **THEN** the previewed scheme is discarded
- **AND** the previously effective scheme is restored

#### Scenario: Binding navigation changes nothing yet

- **WHEN** the operator moves through binding preset options
- **THEN** dispatch, help presentation, and hint strips are unchanged
- **AND** only the resulting preset list display updates

### Requirement: Selection Consent and Reset

Configuration picker confirmation SHALL offer three distinct commitments
per axis: **Apply**, which changes the effective selection for the
current TUI session only; **Apply and Remember**, which additionally
persists that axis's pin to the remembered preferences file, creating it
on first use; and **Reset**, which clears the session override and the
axis pin and resolves the configured baseline. Opening the picker,
previewing, or cancelling SHALL NOT persist anything. Labels and hints
SHALL name the durable consequence of Remember and of Reset removing a
pin.

Apply and Remember SHALL report applied and remembered as separate
outcomes: if persisting the pin fails, the selection remains applied for
the session and the status names the preferences path and the failure.
Reset SHALL validate before changing memory or disk: it re-reads the
configured baseline through the same validated loaders used at launch
and constructs the reset axis's candidate effective value first; only
on success does it persist the axis pin removal and install the
candidate. If the baseline or candidate is currently invalid, Reset
SHALL keep the current effective selection, memory, and disk untouched
and report the fault rather than clearing to an invalid state. Reset
SHALL publish only its own axis: the other axis's effective selection,
session override, and pin SHALL remain unchanged (its stored configured
snapshot may refresh for provenance display only). If pin removal
cannot be persisted after successful validation, the in-memory Reset
SHALL still apply and the status SHALL report the pin remains on disk.
For bindings, the confirming event SHALL be resolved once under the
pre-commit map, after which dispatch, help presentation, and hint
strips SHALL swap to the new effective table together before the next
event is read.

#### Scenario: Apply is session-only

- **WHEN** the operator applies a color scheme
- **THEN** the scheme changes for this TUI only
- **AND** no remembered file is created or modified
- **AND** a restart returns to the remembered or configured scheme

#### Scenario: Apply and Remember persists only that axis

- **WHEN** the operator chooses Apply and Remember for a binding preset
- **THEN** the preset selection becomes effective for this session
- **AND** the remembered file names that preset list
- **AND** any color scheme pin is preserved unchanged

#### Scenario: Remember failure still reports the applied state

- **WHEN** persisting a pin fails (read-only state root, I/O error)
- **THEN** the selection remains applied for the session
- **AND** status distinguishes "applied" from "remembered" and names
  the path that could not be written

#### Scenario: Reset returns to the configured baseline

- **WHEN** a remembered pin and a session override are active
- **AND** the operator chooses Reset for that axis
- **THEN** both overrides are cleared
- **AND** the effective value re-resolves from the current `ui.toml`
  through the validated loaders, or the built-in default when
  unconfigured

#### Scenario: Reset onto an invalid baseline keeps the effective state

- **WHEN** `ui.toml` currently fails validation
- **AND** the operator chooses Reset
- **THEN** the current effective selection remains in force
- **AND** neither memory nor the remembered file is changed
- **AND** the configuration fault is reported

#### Scenario: Binding commit swaps every consumer together

- **WHEN** the operator confirms a binding preset selection
- **THEN** the confirming chord resolves under the pre-commit table
- **AND** dispatch, help, and hint strips all present the new table
  before the next key event is read
