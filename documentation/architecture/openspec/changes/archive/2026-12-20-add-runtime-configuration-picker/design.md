## Context

TUI theming v1 shipped two palette assignments (`default`, `contrast`) as
an exhaustive in-code match in `src/tui/theme.rs`, selected once at launch
from the `ui.toml` `theme` key and carried immutably on `AppState`
(`pub theme: Theme`, `src/tui/state/mod.rs:191`). Rendering already
resolves every color through `state.theme.style(Role::…)` per frame and no
`Style` values are cached in state, so a live scheme swap only needs the
next frame. The workbench retains the operator's validated
`BindingConfiguration` and rebuilds the effective table through one
method (`rebuild_bindings`, `src/tui/state/mod.rs:338`), so runtime
preset reselection reuses an existing seam. Shipped binding presets are
embedded TOML texts resolved by the configuration layer
(`src/configuration/bindings.rs:44`), and the TUI module deliberately
never imports the configuration module — the launch seam in
`src/commands/tui.rs` is where the two compose.

Constraints carried in: `ui.toml` is operator-owned and read-only to the
loader (never scaffolded beyond the starter template, never written by
this change); configuration layers replace whole files (first copy wins);
the default scheme must stay byte-identical named-ANSI emission; picker
behavior must not strand an operator whose configured bindings no longer
contain the chord that opened a surface.

External input: LitRPG frontend compares notes (no commitments either
side) converged the reduction semantics — squared-Euclidean distance,
named entries first in scan order, strict-less tie retention, exact-output
vectors pinned by their committed test — and the lesson that legibility
validation for a previewed scheme must happen at load/preview entry, not
be compensated during rendering. Advisor review settled the consent
model: ordinary confirmation must not imply persistence; write-back to
`ui.toml` is deferred (`todos/tui/74`), and fingerprint-based precedence
is rejected (change detection is not intent).

## Goals / Non-Goals

**Goals:**

- Establish theme vs color-scheme vocabulary in the live specs and rename
  the config key, clean-break, in the same change that first makes the
  distinction load-bearing.
- Ship a curated embedded scheme slate with sourced values, fail-closed
  validation, pairwise legibility floors, root backgrounds, and a
  quantized-then-cached resolution per (scheme, depth).
- One Configuration picker overlay (color scheme and keybinding-preset
  modes) with preview/commit/cancel semantics and per-axis
  Apply / Apply and Remember / Reset consent.
- Remembered pins in a machine-written state-root preferences file with
  explicit precedence (session > remembered > configured > built-in),
  fail-soft load, and provenance on picker, `check configuration`, and
  help surfaces.
- Runtime binding-preset selection that preserves operator rows, validates
  quit reachability, and swaps dispatch/help/hints atomically.

**Non-Goals:**

- Explicit Save/write-back to `ui.toml` (`todos/tui/74`); fingerprint
  precedence; operator scheme files from config roots and scheme
  export/regurgitation (`todos/tui/73`).
- True presentation themes (glyph sets, borders, assets) — vocabulary is
  reserved, no glyph-set machinery is built.
- Live terminal queries (color-depth or palette detection), perceptual
  distance metrics, alpha/RGBA compositing, multiple-preset picker
  selection (single-select v1), hot reload of `ui.toml` outside the
  picker's Reset action.
- Extended color-name databases (X11/CSS-style or proprietary alias
  registries). The v1 alias grammar is hex plus the closed ANSI slot
  names only; database aliases are an additive extension seam (D2), not
  ruled out and not built.

## Decisions

### D1. Vocabulary and the clean-break rename

A **color scheme** is the role-to-color assignment plus its optional
root background and optional per-depth alternates. A **theme** (future)
is a presentation
bundle that names a preferred scheme; the scheme remains independently
selectable, so the axes compose rather than nest. The `ui.toml` key
becomes `color-scheme`; `theme` is removed from `RawUiFile`, so an
existing v1 file fails with serde's unknown-field diagnostic naming the
expected fields. No alias: the project is alpha, the installed base for
the key is days old, and a permanent synonym would re-encode the
conflation this change exists to remove. Internal types follow:
`Theme`/`ThemeName` become the scheme types (`ColorScheme` naming);
`Role` names are unchanged.

### D2. Data-driven embedded registry, explicit `include_str!`

Scheme artifacts live in `data/configuration/color-schemes/*.toml`
alongside the shipped binding artifacts, each carrying provenance
(source palette and version) in header comments. A static catalog in the
scheme module lists `(name, text)` pairs via explicit `include_str!`,
following the shipped-presets pattern — no `include_dir!` dependency,
deterministic order and names, and a conformance test that parses every
artifact. Each artifact declares `name`, an optional `background` entry,
and exactly one entry per `Role`.

Entry grammar is closed and canonical and is per color channel.
Styles in force carry independent foreground and background channels
(the legacy `surface` is background-only; `selection` is a foreground
on a background), so a role entry declares channels, not a single
color. A channel entry is either a shorthand string — a lowercase
`#rrggbb` hex triplet or a named ANSI color from a fixed kebab-case
list (`black`, `red`, …, `light-cyan`, `gray`, `dark-gray`, `white`) —
or a table with a required `rgb` hex primary and optional authored
alternates: `ansi-256` (an index 0-255 or a named alias) and `ansi-16`
(a named alias). A role entry is a shorthand string (its foreground
channel) or a table with `fg` and/or `bg` channel entries:

```toml
[roles]
accent = "#7dcfff"
surface = { bg = "dark-gray" }
selection = { fg = "#ffffff", bg = { rgb = "#0000ff", ansi-256 = 21, ansi-16 = "blue" } }
```

The scheme-level `background` is a background-channel entry only.
Completeness is per channel: foreground-required roles (`accent`,
`attention`, `muted`, `disabled`, `text`, `ok`, `warning`, `danger`,
`user`, `agent`, `cognition`, `tool`, `result`, `update`) SHALL declare
`fg` and no `bg`; `surface`
SHALL declare `bg` and no `fg`; `selection` SHALL declare both. Gap,
duplicate, unknown role or channel, non-canonical value, or
out-of-range alternate refuses the artifact — at test time for shipped
artifacts (our defect), never silently at runtime.

Alias extension seam (deferred, not built): the closed alias set in this
change is exactly the ANSI slot names, and those names are slot
references, not fixed triplets. A future change may widen the `rgb`
field (and hex shorthand positions) to admit namespaced database
aliases — for example an X11/CSS-style registry — that resolve to fixed
triplets before quantization. Such aliases would require a namespace
distinct from the bare ANSI slot names (the two sets collide: X11
`cyan` is `#00ffff`, the ANSI slot is the terminal's own cyan) and a
licensing decision per database; proprietary registries are excluded
unless licensed. Widening `rgb` that way changes no resolution rule in
D3/D4, which is why the seam is recorded here rather than foreclosed in
the grammar.

### D3. Unified entries, no scheme classes

There is no scheme-level class fork. Resolution is per channel entry by
decided depth, in this order: an authored alternate for that depth; else
the primary, where a named alias emits that named color at every depth
and a hex primary resolves through the ladder (D4). `default` and
`contrast` are all-alias schemes declaring no root background, so their
resolved styles remain byte-identical named-ANSI emission on every
terminal — including the background-only `surface` and the dual-channel
`selection` (white on blue in `default`, black on light-blue in
`contrast`). A
scheme carrying any hex primary SHALL declare a root background (D5);
authored alternates let scheme authors pin the 256/16 renditions
curated upstream (for example Vim `cterm` values) instead of accepting
whatever nearest-neighbor quantization lands on, with quantization as
the fallback only where no alternate exists.

### D4. Startup depth decision, quantize-then-cache

`ColorDepth { TrueColor, Color256, Color16 }` is decided once in the
launch seam from the environment (conservative v1): `COLORTERM` of
`truecolor`/`24bit` → TrueColor; else `TERM` containing `256color` →
Color256; else Color16. It is stored on `AppState`; the picker annotates
the resolution path for the current depth (authored alternate, alias, or
quantized) but cannot change depth in this change. No terminal
query is issued — a lying environment degrades to a more capable terminal
approximating hex schemes through the ladder, and alias-primary entries
are depth-invariant and always safe.

Resolution is computed once per (scheme, depth) and cached in app state:
a resolved scheme is the full role→`Style` table plus optional root
background color. Reduction follows the converged LitRPG semantics
exactly: parse `#rrggbb`; scan named 0-15 over the VGA reference table,
then the 6×6×6 cube (levels 0/95/135/175/215/255), then the gray ramp
(8+10·step); squared-Euclidean integer distance; strict-less comparison
so first-seen wins ties. The 256 path includes indices 0-15 (no ≥16
assumption); the 16 path uses the same fixed VGA reference values, not
any terminal-reported palette. The 12 pinned vectors (including
`#ffffff` → 15 over cube 231 and `#4fc3f7` → 75 over equidistant 81)
become exact-output tests. Squared-Euclidean is adopted knowingly over a
perceptual metric: convergence with a tested external implementation
outweighs marginal light-scheme fidelity in v1, and values may be
hand-tuned per scheme.

### D5. Root background and legibility floors

A scheme's root background is applied to the full frame buffer before
widgets render when present; schemes without one leave the terminal
background untouched. Light schemes do not ship without one.

Validation runs at load and preview entry against the resolved table for
the current depth — the palette swapped in while deciding is already
validated; there is no render-time compensation swap. Floors are
pairwise, not just coverage: body/content text against root background,
muted and disabled text against background and surface, selection
foreground against selection background, and accent/attention/status
roles against background, each with a per-pairing minimum contrast ratio
(WCAG relative-luminance formula), computed on resolved reference
values (hex as written; named slots at their VGA reference triplets;
256 indices at their palette reference values) — claims are about those
reference values, never about an arbitrary terminal's actual palette.
Floors apply only where both sides of the pairing are
scheme-determined: against a declared root background, the `surface`
background, or the `selection` background. Canvas pairings against an
inherited terminal background are not floor-evaluated, because the
scheme cannot know that background; schemes declaring a root background
get canvas pairings evaluated against it. Two explicit exemptions,
scoped to the preserved legacy styles: `default` and `contrast` are
exempt from the legibility floors (their preserved styles include
`muted`/`disabled` foregrounds equal to the `surface` background in
`default` — a 1:1 collision the byte-identical mandate forbids fixing),
while completeness, canonical-grammar, and resolution validation apply
to them in full. No other scheme is exempt, so a new scheme whose
muted foreground equals its surface background is refused at load.
Every non-exempt shipped scheme must pass at every depth in conformance
tests; a scheme that cannot pass at 16 colors is hand-tuned or held from
the slate, never special-cased in the renderer. Exact floor values are
pinned in the implementation tasks and reviewed with the scheme data.

### D6. One Configuration picker overlay

One overlay, opened by a global action, with a mode enum
(`ColorScheme`, `Keybindings`) switched without committing. Opening it
dismisses the picker/help/events overlays (the existing mutual-exclusion
pattern); it renders over the active screen mode and never changes it.
Correctness invariants: color navigation previews by swapping the
resolved scheme (cancel restores the pre-preview snapshot, including its
source); switching modes cancels an uncommitted color preview; binding
navigation never applies — the confirming event is resolved once under
the old map, then effective bindings, help presentation, and hint strips
swap together before the next event is read.

New actions enter the macro-declared vocabulary in a new
`configuration-picker` context (open, next/previous, mode switch, apply,
apply-and-remember, reset, close) under the existing `Picker` display
section, so operator configuration names, generated help, and the
generated bindings documentation stay in agreement by construction.
Default chords must be reachable on both terminal capability classes —
modified-`Enter` forms are not acceptable as the sole binding for any
picker action; function-key defaults are preferred, with enhanced-only
convenience chords allowed only as additions. Exact defaults are pinned
in tasks with a capability-neutrality test.

### D7. Consent: Apply / Apply and Remember / Reset per axis

Each mode commits through the same three actions:

- **Apply** — session override only. Previewed color becomes effective;
  binding candidate becomes the effective preset selection after
  validation; picker closes.
- **Apply and Remember** — Apply, plus write that axis's pin to the
  remembered preferences file (create on first use, atomic rewrite after).
  A write failure leaves the session selection applied and reports
  "applied for this session; remembering failed" with the path — applied
  and remembered are never conflated in status output.
- **Reset** — clear the session override and the axis pin, then resolve
  the configured baseline (below). When a pin exists the row/chord labels
  the durable consequence. With nothing to clear it announces the
  baseline and its source.

Provenance is state, not inference: app state tracks configured,
remembered, and session selections separately per axis, and the picker,
help reference material, and `check configuration` each render effective
value + source (+ shadowed configured value and its path when a pin or
session override wins).

### D8. Remembered preferences file: placement, format, failure split

`<state-root>/ui-preferences.toml`, via a new path helper beside the
relay runtime paths. Format is versioned TOML with optional per-axis
keys (`color-scheme`, `binding-presets` as an ordered list):

```toml
version = 1
color-scheme = "catppuccin-mocha"
binding-presets = ["enter-newline-primary-enter-sends"]
```

Load is fail-soft per axis: unparseable file, wrong version, or an
unknown scheme/preset name drops that pin (configured wins) with a status
note; it never fails launch. Operator configuration is the opposite:
`ui.toml` color-scheme and binding-group validation stay fail-fast at
launch and pre-flight even when a pin shadows them.

Concurrent updates are axis-preserving. Every Remember/Reset write
serializes read-modify-publish on an advisory lock beside the
preferences file: acquire the lock, re-read the current pins, apply this
axis's change onto them (preserving the other axis), write a temp file,
rename over the target, release the lock. Atomic rename alone only
protects readers from partial files — without the lock, two TUIs that
each staged an update against the same base pins would let the last
rename silently discard the other's unrelated axis. Under the lock,
concurrent updates to different axes both survive; concurrent updates
to the same axis resolve as last successful publisher wins for that
axis. Clearing the last pin removes the file under the same lock. A
running TUI does not adopt another instance's pins live; pins are read
once at launch (no file watching in v1) and each takes effect in its
publisher at publish time. Reset ordering against the lock and memory
is specified in D9.

### D9. Reset resolves the current configured baseline

The TUI layer must not import the configuration layer, so the launch
seam injects a baseline reloader into launch options: a closure over the
resolved `ConfigurationRoots` returning the freshly validated
`(color-scheme name, binding configuration)` pair through the existing
loaders. Reset is validate-before-publish, in this order: (1) invoke the
reloader and construct the reset axis's candidate effective value from
its half of the pair (resolved scheme, or rebuilt binding group with
quit validation per D10); any failure here changes neither memory nor
disk and reports the fault with the current effective state kept.
(2) Persist the axis pin removal under the D8 lock; if that fails, the
in-memory Reset still applies and the status reports the pin remains on
disk and will return next launch. (3) Swap memory: install the returned
configured snapshot and the candidate effective value for the reset axis
only. The reloader returns both axes, but publishing is per-axis: the
non-reset axis keeps its effective selection, session override, and pin
exactly as they were; at most its stored configured snapshot refreshes
for provenance display. At launch the same loaders produce the initial
configured snapshot, so Reset and startup can never disagree about what
"configured" means. This is a deliberate, picker-scoped reload — not
general hot-reload of `ui.toml`.

### D10. Runtime binding-preset selection

The picker lists single-select options: Configured (the loaded `ui.toml`
preset list), Base (no presets), and each shipped preset. Choosing one
builds a candidate `BindingConfiguration` — candidate preset names and
rows from the launch-time shipped catalog, operator rows and macOS
primary-modifier selection carried over unchanged — validates that at
least one quit action remains reachable on each capability class (not
that every quit chord survives), and only then swaps. The
resulting ordered list is displayed before confirmation. Catalog
resolution stays in the configuration/launch layers: launch options gain
the resolved shipped-preset catalog (name + rows per preset), keeping the
module dependency direction (configuration reads TUI vocabulary; the
launch seam composes both). Reset (D9) replaces the whole configured
group reload rather than only the preset tier, and says so.

### D11. `check configuration` provenance

Pre-flight additionally reports, per axis, the effective selection and
its source, naming the remembered file path when a pin shadows the
configured value, e.g. `color-scheme: catppuccin-mocha (remembered:
<state-root>/ui-preferences.toml; configured: contrast in
<path>/ui.toml)`. One-shot commands continue to ignore both the
color-scheme key's name validation and remembered pins, exactly as they
ignore the key today.

## Risks / Trade-offs

- [Environment misreports depth; a hex scheme renders muddy or
  ignored on a 16-color terminal misdetected as capable] → Conservative
  env ordering (truecolor only on explicit `COLORTERM`), resolution-path
  annotation in the picker, authored alternates where upstream provides
  them, alias-primary schemes always available, no query in v1.
- [Light schemes fail legibility floors at 16 colors under squared-
  Euclidean reduction] → Conformance tests require passing at every
  depth; hand-tune values or hold the scheme. Perceptual metrics are a
  follow-on, not a silent renderer patch.
- [Picker chords stranded by operator-configured bindings] → Picker
  context defaults capability-neutral and function-key based; quit
  reachability validated before binding swaps; global quit chord remains
  the recovery path. Operator-unbinding picker actions is their declared
  choice, visible in generated help.
- [Remembered pin silently shadows a hand edit] → Provenance on picker,
  check, and help; Reset re-reads the file so the edit is one action away
  from taking effect; pins are opt-in per axis, never inferred.
- [Scope size: registry + quantization + picker + persistence + binding
  reselection in one change] → Tasks slice in that dependency order;
  each slice compiles and tests independently (registry/quantization,
  then picker with Apply/Reset, then Remember persistence, then binding
  preset mode).
- [Downgrade friction: an older binary sees `color-scheme` as unknown and
  a newer remembered file it ignores] → Accepted under the alpha
  no-shim posture; the remembered file is inert to older builds.

## Migration Plan

1. Land the rename and registry with the two existing schemes converted
   to artifacts first; default-scheme conformance test proves
   byte-identical resolved styles before any new scheme is added.
2. Add quantization, depth decision, and the curated slate behind the
   registry with provenance sourced per scheme (official palette
   definitions or Vim-shipped values; no hand-derived hex).
3. Add the picker with Apply/Reset, then remembered persistence, then
   binding-preset mode; update usage docs and `check configuration`
   reporting in the same stack.
4. Rollback is a plain revert before release. After release the rename is
   a clean break by design; operator migration is renaming one key,
   called out in the changelog.

## Open Questions

- Exact legibility floor values per pairing (to pin in tasks/specs during
  implementation review with the scheme data in hand).
- Exact default chords for Apply-and-Remember and Reset (constrained:
  reachable on both capability classes; function-key leaning).
- Tokyo Night flavor selection for the slate (`night` vs `storm`) once
  official values are sourced.
