## 1. Scheme registry and the `color-scheme` rename

- [x] 1.1 Rename the `ui.toml` key `theme` to `color-scheme` in the raw and typed configuration structs, the loader validation, TUI launch, pre-flight, and the starter `ui.toml` template; no alias is retained
- [x] 1.2 Add the `data/configuration/color-schemes/` artifacts for `default` and `contrast` converted from the current in-code values as named-alias entries with no root background, preserving background-only `surface` and dual-channel `selection`, with the resolved styles pinned byte-identical by test before any further change
- [x] 1.3 Replace the exhaustive in-code scheme match with the data-driven registry (explicit `include_str!` catalog; shorthand hex/alias entries and table entries with required `rgb` plus optional `ansi-256`/`ansi-16` alternates; complete-role validation) in the TUI theme module; configuration-side name validation reads the same registry
- [x] 1.4 Add the unknown-key diagnostic scenario coverage: a `ui.toml` still carrying `theme` fails loading naming `color-scheme`, and one-shot neighboring-key readers keep ignoring color-scheme *name* validation

## 2. Depth, quantization, legibility, and the curated slate

- [ ] 2.1 Implement the startup color-depth decision (conservative `COLORTERM`/`TERM` env resolution) stored on app state, and annotate per-scheme resolution path (authored alternate, alias, or quantized) against it
- [ ] 2.2 Implement quantize-then-cache resolution per (scheme, depth): named-inclusive 256 scan, VGA reference table, squared-Euclidean distance, strict-less first-seen ties; pin the 12 converged vectors as exact-output tests at every depth
- [ ] 2.3 Implement pairwise legibility floors (text/content, muted, disabled, selection, emphasis/status against scheme-determined backgrounds) evaluated on resolved reference values, with the inherited-background non-evaluation rule and the legacy-only exemption for `default`/`contrast`; pin the floor values in code with tests, including refusal of a new scheme whose muted foreground equals its surface background
- [ ] 2.4 Source official or Vim-shipped values (with per-scheme provenance and license recorded in each artifact header) for `solarized-dark`, `solarized-light`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `monokai`, `gruvbox-dark`, and `gruvbox-light`, including upstream-authored `ansi-256`/`ansi-16` alternates (for example Vim `cterm` values) where the source provides them; decide the Tokyo Night flavor from the official definitions; no hand-derived hex
- [ ] 2.5 Tune or hold any slate scheme that cannot pass the legibility floors at every depth; record the outcome per scheme in its artifact header
- [ ] 2.6 Apply scheme root backgrounds to the full frame when declared, leaving schemes without one untouched

## 3. Selection state, launch resolution, and remembered preferences

- [ ] 3.1 Add the `ui-preferences.toml` path helper under the state root and the fail-soft per-axis remembered loader (parse, version, unknown-name drops reported, never a launch fault)
- [ ] 3.2 Extend the launch seam to resolve configured + remembered selections per axis into launch options, keeping configured validation fail-fast even under a pin
- [ ] 3.3 Carry configured, remembered, and session selections separately in app state with provenance computation (effective value + source + shadowed configured value), and inject the configured-baseline reloader used by Reset
- [ ] 3.4 Add the serialized remembered-pin writer/remover: advisory lock beside the preferences file, re-read current pins under the lock, apply only the changed axis, atomic rename publish (file created on first Remember; last pin removal removes it); concurrent different-axis updates both survive and same-axis resolves last-publisher-wins per axis; applied-vs-remembered failure reporting

## 4. Configuration picker overlay and actions

- [ ] 4.1 Add the picker actions and `configuration-picker` binding context to the vocabulary, with capability-neutral default chords (every action reachable on both classes; no sole modified-`Enter` bindings) in the embedded base table
- [ ] 4.2 Add picker overlay state (mode, per-mode index, pre-preview snapshot) with mutual exclusion against picker/help/events overlays and no screen-mode change
- [ ] 4.3 Implement color-scheme mode: live preview on navigation through the validated resolved cache, cancel restoring the pre-picker effective scheme and source, mode switch discarding an uncommitted preview
- [ ] 4.4 Implement keybinding mode: option list (Configured / Base / each shipped preset) with the resulting ordered preset list displayed, enhanced-only annotation on standard terminals, and no table change on navigation
- [ ] 4.5 Regenerate the bindings documentation and help presentation from the effective table; verify generated-docs lint passes

## 5. Consent actions and runtime binding reselection

- [ ] 5.1 Wire Apply (session override only) and Apply and Remember (session + persist that axis's pin) for both modes, with distinct applied/remembered status reporting on write failure
- [ ] 5.2 Wire Reset validate-before-publish: re-read the configured baseline through the injected reloader and construct+validate the axis candidate first (no memory or disk change on failure, current effective state kept and fault reported), then persist pin removal under the writer lock, then swap memory for that axis only (other axis effective state untouched); a failed pin removal after validation still applies the in-memory Reset and reports the pin remains on disk
- [ ] 5.3 Implement binding candidate construction (selected preset rows from the launch-time catalog; operator rows and macOS primary selection unchanged), validation that at least one quit action remains reachable on each capability class, and the confirming-event-under-old-map atomic swap of dispatch/help/hints
- [ ] 5.4 Preserve explicit-unbinding fall-through semantics end to end: remembered/session selections introduce no row-level unbinds and operator unbinds behave exactly as at launch

## 6. Provenance surfaces and documentation

- [ ] 6.1 Report effective color scheme and binding presets with source (and shadowed configured values with paths) in `agentmux check configuration`
- [ ] 6.2 Show effective selections, sources, and startup depth in the help overlay reference material
- [ ] 6.3 Update usage docs (`tui.md`, maintainer configuration guide, CLI surface) for the rename, picker, consent actions, precedence, remembered file, and the deferred Save/custom-scheme non-goals; sweep README binary/scheme mentions for consistency

## 7. Validation

- [ ] 7.1 Run the full test suite and fix regressions, including default/contrast byte-identity including dual-channel selection and background-only surface, quantization vectors, legibility floors at all depths with legacy exemption and new-scheme collision refusal, interleaved concurrent remembered updates on different axes, picker preview/cancel, consent persistence, Reset onto invalid baseline, binding reselection, and capability-neutral picker defaults
- [ ] 7.2 Run `openspec validate --all --strict`, clippy (including pty), formatting, and the generated-bindings lint on the final stack
- [ ] 7.3 Self-review the cumulative diff against the delta specs (rename completeness, no `theme` key acceptance anywhere, no write-back to `ui.toml`, no fingerprint precedence) before requesting review
