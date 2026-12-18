#!/bin/sh
# HUP/TERM-resistant payload WITHOUT exec: the shell stays as the
# direct child and the sleep below it is a grandchild. Both ignore
# HUP and TERM, so only SIGKILL (or the sleep's own expiry) ends
# them. A supervisor that only signals the adapter's process group
# cannot observe cessation while either survives.
trap "" HUP TERM
sleep 121
