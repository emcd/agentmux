#!/bin/sh
# Deterministic seed for live-tmux adapter tests and conformance.
# Prints fixed markers, then parks: snapshots are reproducible,
# and the child stays live for the run.
printf 'SEED-TMUX-1\nSEED-TMUX-2\n'
exec sleep 300
