# Live-adapter transcript shape sample

Unexecuted documentation-by-example for the per-adapter suite
directories the conformance gate runs (`ADAPTER_SUITES` in the suite
root). Live suites replay these fixtures through the harness double
against their own binaries; the reference TOML-script seeding does
not apply — live adapters seed through spawn args (for example a
pane seed script via `--initial-command`) and leave `adapter_script`
absent.

Shape rules (enforced by the suite-selection pin test): no
`--script` in spawn args, no step expecting an adapter-originated
`adapter.requestChoice`. Citation fields follow the same convention
as the reference transcripts (real requirement title plus
capability), so the citation lint covers live suites unchanged when
their binaries land and these fixtures move into lane-owned suite
directories.
