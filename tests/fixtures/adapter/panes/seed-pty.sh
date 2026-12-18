#!/bin/sh
# Deterministic seed for live-pty adapter tests and conformance.
# Prints fixed markers, then parks in an interactive shell: the
# pty stays live and snapshots are reproducible.
printf 'SEED-PTY-1\nSEED-PTY-2\n'
exec /bin/sh
