#!/bin/sh
# Non-reading raw-mode child: stdin is never read, so master
# writes park once the tty input queue fills. Used to prove
# teardown unblocks a parked writer without releasing it.
stty raw -echo || exit 1
printf 'RAW-READY\n'
# Optional fixture receipt: callers that need portable
# liveness for this child set AGENTMUX_SEED_PIDFILE; the pid
# recorded here is the script's, which exec preserves.
if [ -n "$AGENTMUX_SEED_PIDFILE" ]; then printf '%s' "$$" > "$AGENTMUX_SEED_PIDFILE"; fi
exec sleep 289
