## ADDED Requirements

### Requirement: Configuration Picker Actions and Context

The action vocabulary SHALL include the Configuration picker behaviors:
open the picker, move to the next and previous option, switch picker
mode, apply the selection, apply and remember the selection, reset the
selection to configured, and close/cancel the picker. Each SHALL carry a
kebab-case configuration name like every other operator-invocable
behavior, SHALL be filed under the picker display section, and SHALL be
applicable through the public workbench facade without a key event.

The vocabulary SHALL include a `configuration-picker` binding context
consulted while the picker is open. Context consultation SHALL keep the
existing order — global rows first, then the `configuration-picker`
context, then the active screen-mode context — so a global chord is not
shadowed by an open picker, exactly as a global chord is not shadowed by
any other open surface. An explicit unbinding answers nothing for its
context and lookup continues to the next context, preserving the
existing fall-through: unbinding a global chord uncovers the picker row
beneath it, and unbinding a picker chord uncovers the mode row beneath
that.

Default chords for these actions SHALL be capability-neutral: every
picker action SHALL be reachable on both the enhanced and standard
terminal capability classes under the shipped defaults. No picker action
SHALL depend solely on a modified-`Enter` form, which standard
terminals collapse onto bare `Enter`; function-key defaults are the
expected shape, and enhanced-only chords MAY exist only as additional
rows for the same action. Generated help and generated binding
documentation SHALL present the picker actions from the effective table
like every other behavior.

#### Scenario: Picker actions are in the operator vocabulary

- **WHEN** an operator configuration names a picker action in the
  `configuration-picker` context
- **THEN** the row validates against the named vocabulary
- **AND** generated help presents it under the picker section

#### Scenario: Every picker action is reachable without key enhancement

- **WHEN** the shipped default table is resolved for the standard
  capability class
- **THEN** open, navigate, switch mode, apply, apply-and-remember,
  reset, and close each have at least one answering chord
- **AND** the same holds for the enhanced class

#### Scenario: Picker context outranks the mode beneath it

- **WHEN** the Configuration picker is open
- **AND** a chord is bound differently in the picker context and the
  active mode context
- **THEN** the picker context's row answers
- **AND** global rows still answer ahead of both

#### Scenario: A global chord is not shadowed by the open picker

- **WHEN** the Configuration picker is open
- **AND** a chord such as quit is bound in the global context
- **AND** the same chord is bound to a different action in the
  `configuration-picker` context
- **THEN** the global row answers
- **AND** the picker-context row is shadowed for that chord

#### Scenario: Unbinding global uncovers the picker row

- **WHEN** a chord is explicitly unbound in the global context
- **AND** the same chord is bound in the `configuration-picker` context
- **THEN** the picker row answers while the picker is open

#### Scenario: A host applies picker actions without chords

- **WHEN** an external host applies the apply or reset picker action
  through the public facade
- **THEN** the selection behavior occurs with no key event constructed
