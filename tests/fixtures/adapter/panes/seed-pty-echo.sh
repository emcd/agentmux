#!/bin/sh
# Deterministic echo seed for the live-pty look transcript.
#
# The shared seed-pty.sh parks in an interactive shell whose
# rendered prompt was the look snapshot's third entry — an
# asynchronous, scheduling-dependent line (shell startup +
# prompt draw) that a capture can legitimately precede under
# load. This fixture instead prints its third line itself,
# synchronously with the markers, disables tty echo so nothing
# else can appear, and parks in cat: every expected entry is
# fixture output produced before the park, never rendering
# timing.
stty -echo || exit 1
printf 'SEED-PTY-1\nSEED-PTY-2\nSEED-PTY-READY\n'
exec cat
