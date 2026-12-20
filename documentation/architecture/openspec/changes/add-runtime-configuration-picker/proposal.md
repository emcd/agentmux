## Why

TUI theming v1 conflated two distinct concepts under the word "theme": the
palette assignment (what ships today as `default`/`contrast`) and a future
presentation bundle (glyph sets, pane borders, recommended scheme class).
Selection is launch-time only, via a hand-edited `ui.toml` key, with no
runtime switching and only two schemes.

The operator wants a live, consent-respecting selection surface: one
Configuration picker that switches color schemes and keybinding presets
without a restart, persists a choice only on explicit say-so, and keeps the
configured baseline visible and recoverable — on a foundation vocabulary
that does not bake today's conflation into new surfaces.

## What Changes

- **BREAKING**: rename the `ui.toml` key `theme` to `color-scheme`. The old
  key is an unknown field and is diagnosed as such; no alias and no implicit
  migration.
- Establish the vocabulary in the UI-surface specifications: a **theme** is
  a presentation bundle (glyph sets/borders/assets, naming a preferred
  scheme); a **color scheme** is the independently selectable role-to-color
  assignment. True presentation themes are reserved vocabulary in this
  change, not built.
- Replace the in-code scheme match with an embedded, data-driven scheme
  registry (TOML artifacts with per-channel role entries, parsed by the
  same validation that reads
  operator configuration). Ship a curated slate sourced from official or
  Vim-shipped palette values with per-scheme provenance — never guessed
  values: `default` and `contrast` (named-alias primaries),
  `solarized-dark`,
  `solarized-light`, `catppuccin-mocha`, `catppuccin-latte`,
  `tokyo-night`, `monokai`, `gruvbox-dark`, `gruvbox-light`.
- Every scheme entry starts from a canonical primary — an opaque
  lowercase `#rrggbb` triplet or a named ANSI alias — optionally with
  authored `ansi-256`/`ansi-16` alternates beside a required `rgb`
  primary. Entries resolve per depth (authored alternate, named alias,
  or quantized hex) and are cached per (scheme, depth) at load.
  Reduction semantics converge with the LitRPG-pinned ladder:
  squared-Euclidean distance, scan order named 0-15 (VGA reference
  values) then cube then gray ramp, strict-less first-seen tie
  retention, exact-output vectors pinned by test. Named-alias primaries
  emit the named color at every depth, so `default`/`contrast` remain
  byte-identical to the pre-change look with no scheme-class fork.
- Decide terminal color depth once at startup (conservative env-based v1:
  `COLORTERM`/`TERM`) and store it in app state. The picker annotates
  how the current depth resolves the scheme (authored alternate, alias,
  or quantized). No live terminal query in this change.
- Schemes declare a root background applied to the whole frame. No light
  scheme ships without one. Scheme validation is fail-closed on coverage
  and adds pairwise legibility floors (text/muted/disabled against
  background/surface/selection) at load/preview entry.
- Add one Configuration picker overlay with modes for color scheme and
  keybinding presets (general settings modes may follow). Color selection
  previews live on navigation with cancel restoring the prior effective
  scheme; binding-preset selection commits on confirmation only, resolving
  the confirming event under the old map before atomically swapping
  dispatch, help, and hints.
- Per-axis selection consent, harness-style: **Apply** (session only),
  **Apply and Remember** (explicit remembered pin), **Reset** (clear
  session override and pin, return to the configured baseline re-read from
  `ui.toml`, or the baked-in default when absent). Precedence is
  session > remembered > configured > built-in.
- Remembered pins live in a machine-written preferences file under the
  state root, created on first Remember and atomically updated after that.
  The file fails soft at load (corrupt/unknown pin ignored; configured
  wins) while operator configuration still validates fail-fast even under
  a pin. Effective value and source are shown in the picker, in
  `agentmux check configuration`, and in help.
- Runtime binding-preset selection rebuilds the effective binding table,
  preserves operator-configured rows above the preset tier, shows the
  resulting ordered preset list, and validates quit reachability across
  capability classes before applying. Reset reloads the configured binding
  group; an invalid file keeps the current effective table and reports the
  fault instead of stranding the operator.
- Non-goals, recorded rather than built: explicit Save/write-back to
  `ui.toml` (`todos/tui/74`), fingerprint-based precedence (rejected:
  change detection is not intent), operator scheme files from config roots
  and scheme export/regurgitation (`todos/tui/73`), terminal palette
  queries or live depth detection, and true presentation themes/glyph sets.

## Capabilities

### New Capabilities

- None. The picker is governed as an overlay under `tui-surface`;
  selection, precedence, and scheme registry behavior under
  `ui-surface-configuration`.

### Modified Capabilities

- `ui-surface-configuration`: `theme` renamed to `color-scheme`;
  theme/color-scheme vocabulary; embedded scheme registry, validation, and
  legibility floors; remembered-pins resolution, precedence, fail-soft
  load, and provenance reporting.
- `tui-surface`: Configuration picker overlay (modes, preview/commit/
  cancel semantics, Apply/Apply-and-Remember/Reset, provenance display)
  available across screen modes without changing the active mode.
- `tui-binding-configuration`: runtime binding-preset selection, effective
  table rebuild and validation, Reset as configured reload.
- `tui-action-bindings`: Configuration picker actions and contexts, in the
  named action vocabulary with capability-neutral default chords and
  generated help/documentation.

## Impact

- Configuration: `src/configuration/raw.rs` and `types.rs` (`theme` →
  `color-scheme`), `src/configuration/loaders.rs` (scheme name validation
  against the registry, remembered-pin resolution), new remembered
  preferences loading under the state root (`src/runtime/paths.rs`).
- TUI: `src/tui/theme.rs` becomes the scheme registry, validation,
  quantization, and caching surface; `src/tui/state` carries configured,
  remembered, session, and depth state; new picker overlay under
  `src/tui/render/overlays/` plus root-background application in
  `src/tui/render/frame.rs`; new actions/contexts in
  `src/tui/actions/` with the embedded base binding table and generated
  binding documentation updated.
- Commands: `src/commands/tui.rs` launch seam resolves configured +
  remembered + depth into launch options; `src/commands/check.rs` reports
  effective scheme/preset provenance.
- Data: new embedded scheme artifacts under
  `data/configuration/color-schemes/`, each with source provenance.
- Docs: `documentation/usage/tui.md`, `maintainer-configuration-guide.md`,
  and `cli-surface.md` updated for the rename, picker, precedence, and
  provenance reporting.
- No new dependencies: the registry uses explicit `include_str!` entries
  following the shipped binding-presets pattern, parsed with the existing
  TOML/serde stack.
