# TUI Guide

`agentmux tui` is an interactive terminal surface for recipient discovery,
messaging, session inspection, and pane snapshots.

## Launch

```bash
agentmux tui
```

Optional session selector:

```bash
agentmux tui --as-session user@GLOBAL
```

Startup behavior:

- `agentmux tui` attempts relay auto-start when the resolved relay socket is
  unavailable.
- Auto-start uses the same resolved runtime roots as the active TUI launch
  (`--configuration-directory`, `--state-directory`, `--inscriptions-directory`).

Relay lifecycle:

- If the TUI auto-spawns a relay, it stops that relay when the TUI exits (any
  exit path: quit key or terminal signal). Shutdown is graceful and active — it
  prunes the tmux sessions the relay owns and reaps the tmux server — so the
  coder sessions that relay is hosting are torn down with it.
- A TUI-auto-spawned relay is therefore an ad hoc, single-operator convenience,
  not a durable or shared relay. For a relay that must outlive any single TUI
  (or be shared across clients), run it under a service manager (e.g. systemd)
  or via `agentmux host relay` directly. A relay that is already running when
  the TUI starts is left untouched on TUI exit.

Session claim:

- The TUI holds a persistent identity claim on its session for the life
  of the run.
- CLI one-shot commands under the same identity connect transiently (no
  claim), so they run concurrently with a live TUI instead of timing out
  on an identity-claim conflict.
- A second persistent claimant on one identity — two live TUIs as the
  same session — is refused with an error naming the holding identity.

## Screen Modes

The TUI has two co-equal top-level screen modes. Exactly one is active at a
time, and the footer shows which. Per-mode cursor, draft, and scroll state is
preserved across switches.

- **Communication** (default) — chat history and compose (`To` + `Message`)
  for send/receive workflows.
- **Interaction** — an interaction-target header, the look snapshot, a Write
  input, and choice decisioning for operator-driven session inspection.

When Interaction mode has no target, the header shows a placeholder hint:
open the picker and choose a session.

## Keybindings

### Terminal keyboard capability

Terminals differ in whether they can report a modified `Enter` as something
other than a bare `Enter`. Without the Kitty keyboard protocol, `Enter`,
`Shift+Enter`, and `Ctrl+Enter` arrive as the same bytes, and nothing
downstream can tell them apart. Inserting a newline therefore has a chord of
its own rather than a modified `Enter`: it is the one editing action that would
otherwise be unreachable on a terminal without the protocol.
[Default bindings](#default-bindings) names it.

At startup the TUI probes for that protocol once and enables key
disambiguation when the terminal advertises it. The help overlay reports the
outcome under "Keyboard Capability":

- `Kitty keyboard protocol: active` — the terminal advertised the protocol, so
  modified keys arrive distinctly.
- `Kitty keyboard protocol: unsupported` — the terminal answered the probe
  without advertising the protocol, so they arrive collapsed.
- `Kitty keyboard protocol: probe failed` — the probe could not complete: no
  controlling terminal, an I/O failure, or no reply before the query timeout.
  This says nothing about the terminal; it may well support the protocol, and
  the TUI simply could not determine it.

Which terminals and multiplexers land in which bucket has not been measured
yet; that survey is tracked as `todos/tui/62`.

#### What the outcome tells you

What the TUI determined about your terminal, and nothing more. It is not a
statement that your terminal is limited, and it does not predict a difference
in what the TUI will do.

The default bindings are deliberately arranged so that it cannot. Wherever
`Enter` does something, the modified forms do the same thing; where `Enter`
does nothing, none of them do. So whether your terminal reports the three
distinctly or as one is invisible in the defaults, on every surface.

That neutrality is a choice about where terminal differences belong, not a
verdict that the distinction is worthless. Disambiguation is exactly what makes
a modified chord bindable at all, and it is what a configuration can act on: a
terminal reporting the three distinctly can do three different things with
them, because you asked it to in a configuration you control rather than
because the TUI guessed from a probe. [Configuring bindings](#configuring-bindings)
is where that is written, and the capability columns are how a row says which
terminals it speaks for.

#### The macOS delivery question

Unmeasured, and worth knowing before you write `primary+enter` into a
configuration. macOS terminals vary in whether `Cmd`-modified keys reach the
process at all, rather than being consumed by the terminal or the window
manager, and no survey has been run. Which terminals and multiplexers land in
which capability bucket is tracked as `todos/tui/62`; this question is a
separate one about `Cmd` specifically.

The symbolic `primary` modifier therefore resolves to `Ctrl` on macOS by
default, the same as everywhere else, and `primary-modifier-on-macos =
"command"` is opt-in. That default stands on the absence of evidence rather
than on evidence of absence: it is the resolution that is reachable whatever a
given macOS terminal does with `Cmd`, so it cannot strand a chord. If a survey
later shows `Cmd` chords arriving reliably, the default is worth revisiting;
until one exists, flipping it would move every symbolic chord onto a modifier
we have not confirmed can be delivered.

A related caution that applies on every platform: a terminal may bind a chord
for itself and never forward it. Ghostty, for instance, takes `Ctrl+Shift+C`
for copy and `Ctrl+Shift+J` for its screen-file action, so those never reach the
TUI regardless of what a configuration says about them. If a chord you
configured appears to do nothing, check your terminal's own keybindings before
concluding the TUI ignored it.

### Default bindings

<!-- BEGIN GENERATED BINDINGS -->
<!-- Generated from the binding table in src/tui/actions/bindings.rs.
     Regenerate with: scripts/lint-tui-binding-documentation.sh --fix
     Do not edit between these markers; the pre-commit lint rejects drift. -->

These are the defaults. A `[bindings]` group in `ui.toml` supersedes them, and
the help overlay inside a running TUI presents whatever is in force there.

The modified `Enter` forms are folded into the bare one they always match; see
[Terminal keyboard capability](#terminal-keyboard-capability).

#### Modes

- `Ctrl+C` — Quit from anywhere
- `F1` / `Esc` — Toggle help
- `F6` — Open configuration picker
- `F2` — Open picker (sessions)
- `F3` / `Esc` — Toggle events overlay
- `F4` — Switch Communication / Interaction
- `F5` — Open picker (bundles)
- `Ctrl+R` — Refresh recipients

#### Communication Mode

- `Ctrl+A` / `Home` — To: field start
- `Ctrl+E` / `End` — To: field end
- `Ctrl+U` — To: clear field
- `Ctrl+Space` — To: trigger completion
- `Tab` — Focus next field
- `Shift+Tab` — Focus previous field
- `Enter` — To: accept completion
- `Up` — To: previous completion
- `Down` — To: next completion
- `Left` — To: cursor left
- `Right` — To: cursor right
- `Backspace` — Delete before cursor
- `PgUp` — Scroll chat history up
- `PgDn` — Scroll chat history down
- `Type` — Insert into focused field
- `Ctrl+A` / `Home` — Message: line start
- `Ctrl+E` / `End` — Message: line end
- `Ctrl+J` — Message: insert newline
- `Enter` — Message: send
- `Esc` — Message: snap history
- `Up` — Message: cursor up a line
- `Down` — Message: cursor down a line
- `Left` — Message: cursor left
- `Right` — Message: cursor right

#### Interaction Mode

- `Ctrl+J` — Write: insert newline
- `Enter` — Write: dispatch to active target
- `Left` — Write: cursor left
- `Right` — Write: cursor right
- `Up` — Write: cursor up / scroll
- `Down` — Write: cursor down / scroll
- `Home` — Write: line start
- `End` — Write: line end
- `Backspace` — Write: delete before cursor
- `PgUp` — Scroll look snapshot up
- `PgDn` — Scroll look snapshot down
- `Type` — Insert into write input
- `Enter` — Choice: resolve selected option
- `Left` — Choice: previous request
- `Right` — Choice: next request
- `Up` — Choice: previous ACP option
- `Down` — Choice: next ACP option
- `c` / `C` — Choice: resolve as cancelled

#### Picker

- `Esc` / `F2` / `F5` — Close picker
- `Enter` — Bundle col: switch bundle
- `Tab` / `Shift+Tab` / `Left` / `Right` — Switch column
- `Down` — Next entry in column
- `Up` — Previous entry in column
- `Backspace` — Delete from column filter
- `Type` — Filter focused column
- `Enter` — Session col: insert or open look
- `Esc` — Close configuration picker (cancel preview)
- `Enter` — Apply selection (this session)
- `F8` — Apply and remember selection
- `F9` — Reset selection to configured
- `Tab` / `Shift+Tab` — Switch color scheme / keybindings
- `Down` — Next option
- `Up` — Previous option

#### Help Overlay

- `Up` — Scroll up
- `Down` — Scroll down
- `PgUp` — Scroll up a page
- `PgDn` — Scroll down a page
- `Home` — Jump to start
- `End` — Jump to end

<!-- END GENERATED BINDINGS -->

### Configuring bindings

The defaults above are superseded row by row from a `[bindings]` group in
`ui.toml`. Nothing is replaced wholesale: a row you do not mention keeps
whatever the build ships, so a configuration is a list of departures rather
than a table you have to maintain.

The whole group is accepted or refused together. A single unreadable chord or
unknown action name refuses the file, rather than applying the rows that
happened to parse — a configuration half in force is one you cannot reason
about, since which half survived would depend on where the mistake sat.

#### The shape

```toml
[bindings]
# Binding sets applied before individually configured rows, in the order named.
presets = ["enter-newline-primary-enter-sends"]
# Which literal modifier the symbolic `primary` resolves to on macOS.
primary-modifier-on-macos = "control"

# One sub-table per binding context, keyed by the context's operator name.
[bindings.compose-message]
# A chord mapped to one action applies on both terminal capability classes.
"ctrl+w" = "send-message"
# A chord mapped to a class-qualified table applies only where stated; the
# omitted class keeps its compiled default.
"shift+enter" = { enhanced = "insert-message-newline" }
# An explicitly unbound chord is inert, and does not fall through.
"ctrl+j" = "none"

[bindings.picker-sessions]
"primary+enter" = "commit-picker-session"
```

#### Contexts

A sub-table is keyed by the surface its rows apply to: `global`,
`compose-to`, `compose-message`, `interaction-write`, `interaction-choice`,
`picker-bundles`, `picker-sessions`, `events-overlay`, `help-overlay`.

`global` rows are consulted before the active surface's, so a chord bound there
holds wherever you are. Every other context binds only while that surface is
what you are acting on.

A context accepts only the actions it can actually perform. Binding a compose
action under `interaction-write` is refused by name rather than accepted and
left inert, since a row that does nothing is one the help overlay would still
advertise.

#### Chords

A chord is zero or more modifiers and then a key, joined by `+`:
`ctrl+w`, `shift+enter`, `alt+f4`, `esc`, `c`. Modifier names are read without
regard to case and accept the spellings `ctrl`/`control`, `alt`/`option`,
`shift`, `cmd`/`command`/`super`, and the symbolic `primary`. A key naming a
single character *is* case-sensitive: `c` and `C` are different bindings.

Every chord matches exactly the keystrokes it is written as, and no others.
`ctrl+j` is `Ctrl+J` alone — `Ctrl+Shift+J` is a different keystroke and
reaches it no longer. If you want a modified variant to do something, bind it.

The one exception is a bare single character, which matches that character both
bare and carrying `Shift`. A terminal's report of a typed character is not a
function of the key alone — `Shift` and `Caps Lock` each alter both which
character arrives and which modifiers come with it — so admitting only the bare
arrival would refuse a keystroke you produced by typing. Between them, `c` and
`C` cover every way either letter can arrive, and binding `c` claims both of its
forms rather than leaving the shifted one behind.

Chords are written the way the help overlay prints them, so a chord read off the
overlay can be pasted into a configuration and mean what it showed.

#### Capability columns

A chord mapped to a bare action name applies on every terminal. A chord mapped
to a table applies only on the classes it names:

```toml
"shift+enter" = { enhanced = "insert-message-newline" }
```

`enhanced` is a terminal that reports modified keys distinctly; `standard` is
one that does not, where a modified `Enter` arrives as a bare `Enter`. An
omitted class keeps its compiled default rather than being emptied. Use this
when a chord is only deliverable on one kind of terminal — which, today, means
the modified `Enter` forms and nothing else. See
[Terminal keyboard capability](#terminal-keyboard-capability) for which class
you are in.

#### Presets

A preset is a binding set built into the binary, applied before your own rows
and in the order you name it, so a later preset supersedes an earlier one and
your own rows supersede both.

- `enter-newline-shift-enter-sends` — `Enter` inserts a newline in the compose
  `Message` field, `Shift+Enter` sends.
- `enter-newline-primary-enter-sends` — `Enter` inserts a newline, and the
  symbolic `primary` modifier with `Enter` sends.

Both speak only for the `enhanced` class, because the chords they move sending
onto cannot arrive on a terminal that collapses a modified `Enter`. On a
standard terminal they contribute nothing rather than stranding your send.

#### The symbolic modifier

`primary` resolves to `Ctrl` everywhere except macOS, where
`primary-modifier-on-macos` selects between `control` and `command` and
defaults to `control`. Writing `primary+enter` therefore gives you one chord
that is reachable on every platform, with the macOS meaning left to the
operator reading it. See
[The macOS delivery question](#the-macos-delivery-question) before choosing
`command`.

#### Unbinding

`"ctrl+j" = "none"` makes the chord inert in that context. It does not fall
through to the compiled default — that is the difference between emptying a
chord and never having mentioned it — and it does not silence the key
everywhere: a global chord you empty uncovers whatever the surface binds.

Losing a behavior does not require unbinding it. Binding a chord that already
carried something displaces it, so `agentmux check configuration` reports what
your file leaves unreachable, per capability class, and the run still succeeds
because you may well have meant it.

The one exception is quitting. A configuration that leaves no chord quitting is
refused rather than reported, because it is the one loss you cannot recover
from inside a running TUI.

### Reading the help overlay

`F1` opens the same list on screen, laid out in three columns: two of bindings
and one of reference material, led by the keyboard-capability report.

The whole overlay needs a 58-row terminal to render at once, which is taller
than most windows open at, so each column is a window onto its content and the
`Help Overlay` chords above move it. Nothing is dropped at a smaller size — it
is off screen rather than missing.

A column with more content than it can show ends with a line like:

```
… 12 above, 7 below (PgUp/PgDn)
```

Those are rows of that column lying outside the window, and the chords in
brackets are the ones that reach them. A column without that line is showing
everything it has, so on a tall enough terminal the line is absent everywhere.
The columns move together but each stops at its own end, so a short column
stays put while a long one is still scrolling.

### What the bindings do not say

The section above is the whole of the default chords. These are the surrounding
facts a binding row cannot carry:

- The mouse wheel scrolls chat history.
- `To` takes recipients by grammar: `session` routes within the active bundle,
  `session@bundle` to a named bundle, and `session@GLOBAL` to a relay-wide
  user. A single leading `@` is an autocomplete trigger and is stripped. A
  bare `session` from a relay-wide sender is rejected
  (`validation_unqualified_target`). A relay-qualified
  `session@bundle!relay` passes through verbatim to relay `Send` routing for
  cross-relay delivery; the TUI parses no `!` form itself, and cross-relay
  `Look` is unsupported (Interaction targets come from the picker only).
  Comma-separate multiple recipients; accepting a completion commits the
  `, ` delimiter for you.
- Which Interaction pane a chord reaches depends on state. The Write input is
  live when it holds text, or when the target has no pending choice requests;
  the choice pane is live when the Write input is empty and a request is
  pending. With an empty Write input and nothing pending, the vertical cursor
  keys scroll the look snapshot rather than moving a cursor.
- Entering Interaction mode without an active session auto-opens the picker on
  the session column, so a target can be chosen immediately. Close the picker,
  or choose a session, to reach the Write input.
- A resolved choice carries `outcome=selected` with the chosen option, or
  `outcome=cancelled` with no option.
- Filtering a picker column narrows it to case-insensitive matches on name or
  display name and resets the selection to the first match. Switching columns
  clears the filter.

## Theming

Colors are named roles, not literals: every colored element asks the active
color scheme what its role looks like. Call sites never name a terminal
color, so a scheme re-skins the whole surface without touching rendering
code.

```toml
# ui.toml — omit for the default scheme.
color-scheme = "contrast"
```

Built-in color schemes ship: `default` (the long-standing look,
byte-identical to before theming existed), `contrast` (brighter accents
for separation on sixteen-color terminals), `solarized-dark`,
`solarized-light`, `catppuccin-latte`, `catppuccin-mocha`, `tokyo-night`,
`monokai`, `gruvbox-dark`, and `gruvbox-light`. An unknown name fails at
TUI launch and at `agentmux check configuration` with the built-ins
listed, as does a blank value — absence is spelled by omitting the key.
(A non-string value never reaches that check: TOML typing rejects it
first as malformed `ui.toml`, consistent with every other key.) Custom
palette files are not supported in this release: a scheme is a named,
complete role assignment built into the binary, so a scheme cannot leave
a role unstyled. Hex-based schemes declare a root background and are
quantized to the terminal's starting depth (decided from `COLORTERM` /
`TERM` at launch), with authored 256-color and 16-color alternates where
the source palette provides them. Switch schemes live with the
[Configuration picker](#configuration-picker) (`F6`) instead of editing
this file and restarting.

| Role | What wears it |
|---|---|
| `accent` | Brand, headings, active items, focused markers |
| `attention` | Prompts, hint keys, the focused field, filter text |
| `muted` | De-emphasized text, placeholders, unfocused chrome |
| `disabled` | Unavailable items |
| `text` | Ordinary body text |
| `surface` | Flat backgrounds behind chrome bars and unfocused selections |
| `selection` | The focused selection |
| `ok` / `warning` / `danger` | Healthy, degraded, and failed states |

The rows above are the shared vocabulary: presentation-agnostic names a
future web client can adopt without sharing any code with the TUI's
rendering. The row below is TUI-local — snapshot content labels with no
cross-client promise — kept in the same enum so every scheme still defines
every role or fails validation:

| `user` / `agent` / `cognition` / `tool` / `result` / `update` | Snapshot content labels by author kind |

## Configuration picker

`F6` opens one Configuration overlay with two modes — **Color scheme**
and **Keybindings** (binding presets) — switched with `Tab`. The header
shows the effective selection and where it came from (this session,
remembered on this machine, `ui.toml`, or the built-in default), plus the
configured value it may be shadowing. In color-scheme mode, moving the
selection previews the scheme live across the whole surface; `Esc`
cancels and restores what was in force before the picker opened. In
keybinding mode, moving only displays the resulting preset list —
nothing is applied until you confirm.

Each mode offers the same three commitments (chords are shown in the
picker footer and in help):

- **Apply** (`Enter`) — change the selection for this TUI session only.
  Nothing is written anywhere; a restart returns to the remembered or
  configured value.
- **Apply and Remember** (`F8`) — additionally pin the selection in
  `<state-root>/ui-preferences.toml`, a machine-written file created on
  first use. The pin wins over `ui.toml` at the next launch until you
  reset it.
- **Reset** (`F9`) — clear the session selection and the pin for that
  axis only, and return to the configured baseline re-read from
  `ui.toml` (or the built-in default when unconfigured). If `ui.toml`
  currently fails validation, Reset changes nothing and reports the
  fault.

Precedence is session > remembered > configured > built-in.
`ui.toml` itself is never written by the picker — pins live in the state
root so the operator's file stays portable and hand-editable. A corrupt
or stale remembered pin is ignored at launch (configured wins) with a
status note, while an invalid `ui.toml` still fails launch and
`agentmux check configuration` even when a pin exists;
`agentmux check configuration` reports the effective selections and
their sources. Keybinding options are the configured preset list, the
embedded base with no presets, and each shipped preset singly; your own
`[bindings]` rows always stay in force above presets.

## The Picker

The picker is a single window with two side-by-side columns: **Bundles** (left)
and **Sessions** (right, the active bundle's recipients). It opens focused on
one column or the other depending on which chord opened it. The focused column
is marked with a `▶` and a highlighted title.

The picker header surfaces a one-line bundle status in CLI-style key=value
format (`bundle=NAME hosted=yes|no state=up|down ...`) and color-codes it:

- green: hosted and healthy,
- yellow: hosted and degraded,
- red (bold): hosted but `state=down` (sessions failed to start),
- gray: not hosted (never started or shut down).

This distinguishes `hosted=true, state=down` (bundle is up but every session
failed startup) from `hosted=false, state=down` (bundle has not been started).

Each session row reflects the session's per-session readiness from the relay
list payload. Sessions that are not yet ready render dimmed and gain a
trailing `[not ready]` marker so the state is legible even without color.

Committing a bundle selection keeps the picker open and hands focus to the
re-enumerated session column; committing the already-active bundle is a no-op.
Committing a session selection means different things per mode: in
Communication mode it inserts the selected recipient into `To`, and in
Interaction mode it opens the Interaction screen for the selected identity —
the relay `Look` runs synchronously, so the look pane is populated with recent
session history before the Write input takes focus.

The active bundle is highlighted and labeled `[active]`. Switching to a
different bundle:

- replaces the active bundle context (header `Bundle:` indicator reflects the
  new bundle),
- rebuilds the relay stream session with the new bundle,
- clears bundle-scoped state (recipients, last-selected recipient, bundle
  status, look snapshot, pending choices, chat history, delivery state,
  write draft),
- triggers a recipient refresh against the new bundle; if the new bundle is
  unhosted/unreachable, the refresh fails fast and surfaces a relay error in
  the status pane (the bundle context stays switched).

The picker remembers the most recently committed session by name across
close/reopen and across recipient list refreshes. When the prior target is no
longer present in the current list, the session selection falls back
deterministically to the first available session.

The picker lists one bundle's sessions at a time (the active bundle).
The `To` completion pool additionally offers relay-wide `session@bundle`
candidates from the other bundles visible to the operator; bundles the
operator cannot enumerate are omitted silently. Scope is enforced by the
relay on the subsequent send, which denies insufficient scope with
`authorization_forbidden`.

## Status and Outcome Vocabulary

Connection state labels:

- `relay_unavailable`: relay socket not reachable
- `relay_timeout`: relay reachable but request timed out

Delivery outcomes:

- `accepted`: locally accepted and pending terminal completion
- `success`: terminal success
- `failed`: terminal failure with reason/reason_code when available
- `not_submitted`: the target stayed unreachable past the relay's dwell bound
- `submission_unknown`: terminal state could not be determined

## Usage Notes

- Successful send clears `To` and `Message`.
- Recipient completion supports both `@`-triggered suggestions and the manual
  completion trigger.
- Completion candidates span every bundle visible to the operator, not just the
  active one: the active bundle's recipients are offered alongside relay-wide
  `session@bundle` candidates from the other available bundles. These are
  refreshed on the same cycle as the recipient list; bundles the operator lacks
  scope to enumerate are simply omitted from the suggestions.
- Look snapshot rendering is transport-aware:
  - tmux look snapshots render line payloads directly.
  - ACP look snapshots render structured entries by kind:
    `user`, `agent`, `cognition`, `invocation`, `result`, `update`.
  - Pty look snapshots render worker-published terminal tails (fresh
    snapshots under the requested `lines` bound). `offset` is ACP-only
    and rejected for pty targets with `validation_offset_unsupported`.
- Write dispatch from Interaction mode routes through relay `raww`; delivery is
  asynchronous. The write is acknowledged immediately as `queued`, and its
  terminal outcome arrives later as a `delivery_outcome` stream event.
- Terminal outcomes are sourced from relay completion updates keyed by
  `message_id`, and `raww` writes are tracked and deduped the same way as chat
  sends.
- Choice requests are rendered from relay `choices.snapshot`,
  `choices.requested`, and `choices.resolved` events.
- Replay is at-least-once; the TUI deduplicates pending choice rows by
  `choice_request_id`.
- Pending choice rows are ordered FIFO by `enqueued_at` (rows without one sort
  last), with ties broken deterministically by `choice_request_id`, so
  choice-request navigation visits a session's requests oldest-first regardless
  of the order events arrive or replay.
- Choice decisions are ACP-native and explicit: selected option ids are
  forwarded verbatim via `choices.pick`; cancelled decisions omit
  `option_id`.
