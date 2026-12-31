//! Adapter conformance suite: executable checks for the frozen agent-adapter
//! wire contract, driven through the harness-side supervisor double.
//!
//! Layout: `harness` plays supervisor over the reference adapter's stdio
//! pipe; `replay` runs contract-derived transcript fixtures from
//! per-adapter suite directories through the harness and asserts
//! the adapter's frames; `round_trip` (gated on `experimental-public-send`,
//! like the operations it invokes) promotes the submit and look drafts
//! to executable cases with explicitly limited claims: receipt-to-
//! rendered-frame plus adapter ack coverage for submit, and a
//! normalized fresh full-window projection for look. The choice draft
//! stays a draft until the canonical decide operation lands. The
//! citation lint lives with the replay driver and runs with the fixtures.
//! No MCP request/response shape appears in any case. The gate runs a
//! binary x suite matrix (`adapter_suites`): the reference oracle plus
//! one live suite per shipping transport adapter, each suite naming
//! its own fixture directory — no heuristic decides where a
//! transcript runs.

mod harness;
mod look_poll;
mod replay;
#[cfg(feature = "experimental-public-send")]
mod round_trip;

/// One wire-to-operation equivalence case: the wire payload traces to a
/// canonical operation input/output pair.
pub(crate) struct EquivalenceCase {
    pub(crate) name: &'static str,
    pub(crate) wire_method: &'static str,
    pub(crate) canonical_operation: &'static str,
}

/// The three `ideas/mcp/4` mappings. Draft status until the canonical
/// operations land; promotion turns each draft into an executable case.
pub(crate) const EQUIVALENCE_CASES: &[EquivalenceCase] = &[
    EquivalenceCase {
        name: "submit-content equivalence",
        wire_method: "adapter.submit",
        canonical_operation: "send",
    },
    EquivalenceCase {
        name: "choice round-trip equivalence",
        wire_method: "adapter.requestChoice",
        canonical_operation: "decide",
    },
    EquivalenceCase {
        name: "look-poll equivalence",
        wire_method: "relay.look",
        canonical_operation: "look",
    },
];

/// Equivalence drafts still awaiting their canonical operation: the
/// choice case stays here until the canonical decide body lands, and
/// any future case promotes through the same gate. The registry test
/// below pins that shape: submit and look promoted, choice held.
pub(crate) const PROMOTED_CASES: &[&str] =
    &["submit-content equivalence", "look-poll equivalence"];

/// One adapter program plus the transcript suite that gates it: the
/// binary to spawn and the fixture directory to replay through it.
/// Suites are explicit in this table — no heuristic decides where a
/// fixture runs. The reference suite carries the scripted oracle
/// fixtures; each live lane carries its own suite directory.
#[derive(Clone, Copy)]
pub(crate) struct AdapterSuite {
    pub(crate) name: &'static str,
    pub(crate) binary: &'static str,
    pub(crate) transcripts: &'static str,
    /// Whether this adapter may originate choices (ACP only today):
    /// the citation lint permits requestChoice expectations only in
    /// suites declaring it.
    pub(crate) originates_choice: bool,
}

/// The deterministic reference oracle's suite: scripted fixtures,
/// adopted by every other candidate's matrix runs as the frozen
/// expectation of record.
const REFERENCE_SUITE: AdapterSuite = AdapterSuite {
    name: "reference",
    binary: env!("CARGO_BIN_EXE_agentmux-adapter"),
    transcripts: "tests/fixtures/adapter/transcripts",
    originates_choice: false,
};

/// The live tmux adapter's suite: real-pane fixtures seeded through
/// spawn args.
const TMUX_SUITE: AdapterSuite = AdapterSuite {
    name: "tmux",
    binary: env!("CARGO_BIN_EXE_agentmux-adapter-tmux"),
    transcripts: "tests/fixtures/adapter/transcripts-tmux",
    originates_choice: false,
};

/// The live ACP adapter's suite: real agent-child fixtures seeded
/// through `--agent-command` (the scripted stub agent).
const ACP_SUITE: AdapterSuite = AdapterSuite {
    name: "acp",
    binary: env!("CARGO_BIN_EXE_agentmux-adapter-acp"),
    transcripts: "tests/fixtures/adapter/transcripts-acp",
    originates_choice: true,
};

/// The live pty adapter's suite. The binary requires the `pty`
/// feature, so its entry joins the matrix only under it.
#[cfg(feature = "pty")]
const PTY_SUITE: AdapterSuite = AdapterSuite {
    name: "pty",
    binary: env!("CARGO_BIN_EXE_agentmux-adapter-pty"),
    transcripts: "tests/fixtures/adapter/transcripts-pty",
    originates_choice: false,
};

/// The adapter suites the conformance gate runs right now.
/// Registering a lane means adding its line here; the ACP entry
/// joins the same way when its binary lands. Binary paths resolve
/// at compile time: each adapter ships as a bin target beside the
/// test, and feature-gated binaries contribute their entry only
/// under the matching feature.
pub(crate) fn adapter_suites() -> Vec<AdapterSuite> {
    #[allow(unused_mut)]
    let mut suites = vec![REFERENCE_SUITE, TMUX_SUITE, ACP_SUITE];
    #[cfg(feature = "pty")]
    suites.push(PTY_SUITE);
    suites
}

/// Fixture directories the suite loads, driven by the same matrix
/// the replay gate runs: every registered suite's transcripts. The
/// citation lint and the selection pin both load through this path,
/// so registering a live suite automatically extends replay and
/// lint together — no second selection to drift.
pub(crate) fn suite_transcript_dirs<'a>(
    suites: &'a [AdapterSuite],
) -> impl Iterator<Item = &'a str> + 'a {
    suites.iter().map(|suite| suite.transcripts)
}

/// Methods that must never appear as an operation counterpart: `help`
/// (adapter-native, no operation) and supervision-only or liveness methods
/// (no operation counterpart). Protocol-level fixtures for these remain
/// required outside the equivalence set.
pub(crate) const EXCLUDED_FROM_EQUIVALENCE: &[(&str, &str)] = &[
    ("help", "adapter-native handler with no operation"),
    ("adapter.handshakeHello", "supervision-only establishment"),
    ("adapter.persistState", "supervision-only custody"),
    ("adapter.lifecycleEvent", "supervision-only signal"),
    ("relay.supervisionSignal", "supervision-only signal"),
    ("relay.ping", "liveness probe with no operation counterpart"),
];

#[test]
fn equivalence_cases_name_no_excluded_method() {
    for case in EQUIVALENCE_CASES {
        for (excluded, reason) in EXCLUDED_FROM_EQUIVALENCE {
            assert_ne!(
                case.wire_method, *excluded,
                "case '{}' maps excluded method {excluded}: {reason}",
                case.name,
            );
            assert_ne!(
                case.canonical_operation, *excluded,
                "case '{}' claims excluded operation {excluded}: {reason}",
                case.name,
            );
        }
    }
}

#[test]
fn equivalence_registry_covers_the_three_planned_mappings() {
    let operations: Vec<&str> = EQUIVALENCE_CASES
        .iter()
        .map(|case| case.canonical_operation)
        .collect();
    for expected in ["send", "decide", "look"] {
        assert!(
            operations.contains(&expected),
            "registry is missing the {expected} mapping"
        );
    }
}

#[test]
fn equivalence_case_names_are_unique() {
    let mut names: Vec<&str> =
        EQUIVALENCE_CASES.iter().map(|case| case.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), EQUIVALENCE_CASES.len());
}

/// The promotion shape: submit and look are promoted to executable
/// cases; choice stays a draft until the canonical decide body lands.
/// Promoted names must exist in the registry; the choice case must NOT
/// be promoted. Landing decide flips this test deliberately, with the
/// leg-swap evidence.
#[test]
fn choice_stays_unpromoted_until_decide_lands() {
    for promoted in PROMOTED_CASES {
        assert!(
            EQUIVALENCE_CASES.iter().any(|case| case.name == *promoted),
            "promoted case '{promoted}' is missing from the registry",
        );
    }
    assert!(
        !PROMOTED_CASES.contains(&"choice round-trip equivalence"),
        "choice stays unpromoted until the canonical decide body lands",
    );
}
