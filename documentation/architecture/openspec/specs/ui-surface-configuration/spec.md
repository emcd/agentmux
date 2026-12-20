# ui-surface-configuration Specification

## Purpose
Operator configuration of UI-surface defaults, held separately from identity and
policy. The spec governs the `ui.toml` file: its resolution through the shared
effective-file lookup across configuration layers, where a copy in an earlier
layer shadows one in a later layer; its kebab-case fields, of which
`default-bundle` names the bundle the TUI browses when none is given explicitly;
absence from every layer treated as no configured defaults rather than a fault;
malformed content failing fast without falling through to a shadowed copy; and
pre-flight validation through the same read-only loader, reporting the physical
file in effect so an operator can tell which layer is at fault. Loading is
read-only and never scaffolds or modifies configuration artifacts.
## Requirements
### Requirement: UI Surface Configuration File

The runtime SHALL support a `ui.toml` operator configuration file for
UI-surface operational defaults, distinct from identity and policy. It SHALL be
resolved at relative path `ui.toml` through the shared effective-file lookup
across the configuration layers, so a copy in an earlier layer shadows a copy in
a later one.

`ui.toml` SHALL be parsed with kebab-case keys. Supported fields SHALL include:

- `default-bundle` (optional): the bundle the TUI browses by default.
- `bindings` (optional): the operator's key bindings, whose contents the
  `tui-binding-configuration` capability governs.
- `color-scheme` (optional): the named built-in color scheme the TUI starts
  with. Unknown or blank names are refused at TUI launch and by
  pre-flight validation, with the built-ins listed; readers of neighboring
  keys (one-shot commands, default-bundle resolution) ignore it.

The vocabulary is normative: a **color scheme** is the independently
selectable assignment of colors to semantic roles, plus its optional
root background and optional per-depth alternates. A **theme** is a
presentation bundle
(glyph sets, borders, assets) that names a preferred color scheme; this
field does not select one, and no theme selection exists in this change.
The former `theme` key is removed: it is an unknown field, diagnosed as
such by TOML parsing for every `ui.toml` consumer, with no alias and no
implicit migration to `color-scheme`.

`default-bundle` is a `ui.toml` key; `users.toml` remains the identity and
policy file and does not carry it.

Because layer resolution replaces `ui.toml` whole rather than merging its keys,
a copy supplying `bindings` SHALL supply `default-bundle` as well for that key
to take effect. That coupling is the uniform whole-file rule rather than a
property of the binding group, and the binding group SHALL NOT be given
key-merging semantics across layers to avoid it.

The runtime SHALL treat a missing `ui.toml` as no configured UI-surface
defaults, not an error. Absence from every configuration layer is absence, not a
fault. A malformed `ui.toml` SHALL fail fast with a structured bootstrap
validation error, and a malformed copy in one layer SHALL NOT fall through to a
copy in a later layer. Loading `ui.toml` SHALL be read-only and SHALL NOT
scaffold or modify configuration artifacts. In particular, the default bindings
SHALL be compiled rather than scaffolded into a `ui.toml`, so deleting the file
returns the TUI to its defaults rather than changing what its defaults are.

`agentmux check configuration` SHALL validate `ui.toml` through the same
read-only loader and the same effective-file lookup, reporting a malformed
file with its path and field-level detail before the relay or TUI would
reject it at startup — matching the pre-flight coverage of `relay.toml`
and `users.toml`. The path reported for a malformed file SHALL be the
physical file the effective lookup selected, so an operator can tell
which layer is at fault rather than inspecting a copy that is being
shadowed.

#### Scenario: Resolve default browsing bundle from ui.toml

- **WHEN** the runtime resolves the TUI browsing bundle without `--bundle`
- **AND** `ui.toml` defines `default-bundle`
- **THEN** the runtime resolves the browsing bundle from that `default-bundle`

#### Scenario: Earlier layer ui.toml shadows a later one

- **WHEN** `ui.toml` exists under two configuration layers
- **THEN** the copy from the earlier layer supplies the UI-surface defaults
- **AND** the binding group in effect is the one that copy carries, if any

#### Scenario: Treat missing ui.toml as no UI defaults

- **WHEN** no `ui.toml` exists under any configuration layer
- **THEN** the runtime resolves no configured `default-bundle`
- **AND** the compiled default bindings are in force
- **AND** startup proceeds

#### Scenario: Malformed ui.toml does not fall through

- **WHEN** a `ui.toml` in one layer exists but cannot be parsed
- **THEN** loading fails with a structured bootstrap validation error
- **AND** a `ui.toml` in a later layer is not used

#### Scenario: Loading never writes a binding file

- **WHEN** the runtime loads UI-surface configuration
- **THEN** no `ui.toml` is created or modified
- **AND** no default binding is written to disk

#### Scenario: Pre-flight names the layer of a malformed ui.toml

- **WHEN** `agentmux check configuration` reports a malformed `ui.toml`
- **AND** more than one configuration layer supplies a copy
- **THEN** the reported path is the copy in effect rather than a copy it
  shadows

#### Scenario: Unknown color scheme name is refused with the built-ins listed

- **WHEN** `ui.toml` names a color scheme that is no built-in (or a blank one)
- **AND** the consumer is TUI launch or pre-flight validation
- **THEN** loading fails with a structured error naming the built-ins

#### Scenario: One-shot commands ignore the color-scheme key

- **WHEN** `ui.toml` names an unknown color scheme
- **AND** the reader only consumes neighboring keys (default bundle,
  bindings, session identity for a one-shot send, list, or bundle command)
- **THEN** the read succeeds; color-scheme name validation applies at TUI
  launch and pre-flight only

#### Scenario: The former theme key is diagnosed, not migrated

- **WHEN** `ui.toml` declares a `theme` key
- **THEN** loading fails as an unknown field
- **AND** the failure names the supported fields, including `color-scheme`
- **AND** no value is carried over to the color scheme implicitly

### Requirement: Built-in Color Scheme Registry and Validation

The TUI SHALL ship a registry of built-in color schemes embedded in the
binary as data artifacts parsed through the same validation discipline as
operator configuration. A scheme SHALL declare a name, an optional root
background, and exactly one entry per semantic role, structured by color
channel: styles carry independent foreground and background channels, so
a role entry is a shorthand string (its foreground channel) or a table
with `fg` and/or `bg` channel entries. A channel entry SHALL be either a
shorthand string — a lowercase `#rrggbb` hex triplet or a named ANSI
color from the closed kebab-case set — or a table with a required `rgb`
hex primary and optional authored alternates: `ansi-256` (an index
0-255 or a named alias) and `ansi-16` (a named alias). The root
background SHALL be a background-channel entry. Completeness is per
channel: foreground-required roles (`accent`, `attention`, `muted`,
`disabled`, `text`, `ok`, `warning`, `danger`, `user`, `agent`,
`cognition`, `tool`, `result`, `update`) SHALL declare `fg` and no `bg`;
`surface` SHALL declare `bg`
and no `fg`; `selection` SHALL declare both `fg` and `bg`. Unknown
roles or channels, gaps, duplicates, non-canonical values,
out-of-range alternates, and a missing root background on a scheme
carrying any hex primary SHALL refuse the scheme.

Resolution SHALL be per channel entry by decided depth: an authored
alternate for that depth wins; a named-alias primary emits that named
color at every depth; a hex primary without an alternate resolves
through the depth ladder (truecolor identity, nearest 256-color entry
with indices 0-15 included in the scan, nearest of the 16 named colors
against the fixed VGA reference table), using squared-Euclidean distance
and strict-less first-seen tie retention in named, cube, then gray-ramp
scan order; the pinned output vectors SHALL be covered by exact tests.
The `default` and `contrast` schemes SHALL use named-alias primaries
throughout and declare no root background, so their resolved styles —
including background-only `surface` and dual-channel `selection` —
remain byte-identical to the pre-registry named-color literals at every
depth.

Validation SHALL include pairwise legibility floors: body and content
text against the root background, muted and disabled text against the
root background and surface, selection foreground against selection
background, and emphasis and status roles against the root background
SHALL each meet their configured minimum contrast ratio, evaluated on
the resolved table at reference values (hex as written; named slots at
their VGA reference triplets; 256 indices at their palette reference
values). Floors SHALL apply only where both sides of a pairing are
scheme-determined (declared root background, `surface` background, or
`selection` background); pairings against an inherited terminal
background SHALL NOT be floor-evaluated. The `default` and `contrast`
schemes SHALL be exempt from legibility floors — their preserved styles
include `muted`/`disabled` foregrounds equal to the `surface`
background in `default`, a collision the byte-identical mandate
forbids fixing — while completeness, canonical-grammar, and resolution
validation apply to them in full. No other scheme SHALL be exempt.
Every non-exempt shipped scheme SHALL pass at every depth. Resolution
SHALL be computed once per (scheme, depth) and cached; no render path
SHALL re-derive or quantize per span, and no legibility failure SHALL
be compensated at render time in place of validation.

Terminal color depth SHALL be decided once at TUI startup from the
environment (`COLORTERM`, then `TERM`) with a conservative fallback and
stored in app state. No terminal query is required by this capability.

#### Scenario: A complete scheme resolves at the decided depth

- **WHEN** a built-in scheme is selected and the startup depth is decided
- **THEN** its role table is resolved for that depth once and cached
- **AND** rendering reads only the resolved table

#### Scenario: An incomplete or non-canonical scheme is refused

- **WHEN** a scheme artifact omits a role or a required channel, repeats
  one, names an unknown role or channel, or carries a non-canonical
  color value
- **THEN** validation refuses it by name
- **AND** no partial scheme is resolvable

#### Scenario: A legibility collision is refused at load

- **WHEN** a resolved scheme places a text role below its contrast floor
  against a scheme-determined background it can sit on at the decided
  depth
- **THEN** validation refuses the scheme at load, before any preview or
  render uses it
- **AND** the refusal names the role pairing

#### Scenario: A new scheme colliding muted with surface is refused

- **WHEN** a non-legacy scheme resolves `muted` (or `disabled`) to the
  same reference color as its `surface` background
- **THEN** validation refuses it at load
- **AND** the legacy `default` scheme's identical preserved pairing is
  the only exempt instance

#### Scenario: Reduction ties keep the first-seen entry

- **WHEN** two palette entries are equidistant from a scheme color
- **THEN** the earlier entry in named, cube, gray-ramp scan order wins
- **AND** the pinned vectors (including named-over-cube duplicates)
  reproduce exactly at every depth

#### Scenario: The default scheme is unchanged by depth

- **WHEN** the `default` (or `contrast`) scheme resolves at any terminal
  color depth
- **THEN** every role style equals the pre-registry named-color literal,
  including background-only `surface` and dual-channel `selection`
  foreground and background
- **AND** no root background is applied

### Requirement: Remembered UI Preferences

The runtime SHALL resolve remembered UI preferences from a
machine-written file at `ui-preferences.toml` under the state root. The
file is created only when an operator explicitly chooses to remember a
selection in the Configuration picker; ordinary picker use SHALL NOT
create or modify it. Its format is versioned TOML with optional per-axis
keys: `color-scheme` and `binding-presets` (an ordered list). Every
write (Remember or pin removal on Reset) SHALL serialize
read-modify-publish under an advisory lock beside the file: re-read the
current pins under the lock, apply only the changed axis onto them,
publish atomically (write-then-rename within the same directory), then
release. Concurrent updates to different axes SHALL both survive; the
last successful publisher SHALL win per axis — atomic rename without
the serialized re-read does not satisfy this requirement. A running TUI
SHALL NOT adopt another instance's pins live.

Effective selection precedence SHALL be: session selection, then
remembered pin, then configured `ui.toml` value, then built-in default.
Loading the remembered file SHALL fail soft per axis: an unparseable
file, an unsupported version, or an unknown scheme/preset name drops
that pin and resolves from configuration, with the fault surfaced in
status/pre-flight reporting rather than failing launch. Configured
`ui.toml` values SHALL be validated fail-fast even when a pin shadows
them. Removing the last pin SHALL remove the file or leave it pin-free;
a removal that cannot be persisted SHALL be reported as still active on
disk. One-shot commands SHALL ignore remembered pins.

#### Scenario: First Remember creates the file

- **WHEN** no remembered file exists
- **AND** the operator chooses Apply and Remember for a color scheme
- **THEN** the file is created naming that scheme
- **AND** the binding-presets axis remains unpinned

#### Scenario: A corrupt pin falls back to configured

- **WHEN** the remembered file cannot be parsed or names an unknown
  scheme
- **THEN** launch proceeds with the configured color scheme
- **AND** the fault is reported rather than silently swallowed

#### Scenario: Configured validation is not masked by a pin

- **WHEN** `ui.toml` names an unknown color scheme
- **AND** a valid remembered pin names a built-in scheme
- **THEN** TUI launch and pre-flight still refuse the configured value
  by name

#### Scenario: Pins are read at launch only

- **WHEN** the remembered file changes outside a running TUI
- **THEN** the running TUI does not adopt the change until its next
  launch

#### Scenario: Interleaved updates to different axes both survive

- **WHEN** two TUIs sharing a state root each read pins
  `{scheme: S0, presets: P0}`
- **AND** one remembers scheme `S1` while the other remembers presets
  `P1`
- **THEN** the published file names `S1` and `P1`
- **AND** neither successful update is discarded by the other's rename

#### Scenario: Concurrent same-axis updates resolve last-publisher-wins

- **WHEN** two TUIs concurrently remember different schemes
- **THEN** the scheme pin is whichever publisher completed last
- **AND** the binding-presets pin is unaffected

### Requirement: Effective Selection Provenance

`agentmux check configuration` SHALL report, per selection axis
(color scheme and binding presets), the effective value and its source
— session (TUI only), remembered (naming the preferences file path),
configured (naming the effective `ui.toml` path), or built-in default —
and SHALL name the shadowed configured value whenever a remembered pin
wins over it. The Configuration picker and help overlay SHALL present
the same provenance. Provenance reporting SHALL NOT make one-shot
commands consume remembered pins or color-scheme name validation.

#### Scenario: Pre-flight names a shadowing pin

- **WHEN** a remembered pin names a different color scheme than the
  effective `ui.toml`
- **THEN** `agentmux check configuration` reports the remembered scheme
  as effective, names the preferences file, and names the configured
  scheme it shadows

#### Scenario: No pin, no shadow

- **WHEN** no remembered pin exists for an axis
- **THEN** pre-flight reports the configured value and its `ui.toml`
  path, or the built-in default when unconfigured
