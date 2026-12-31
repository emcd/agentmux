#!/bin/sh
# Deterministic echoing seed for the live-tmux look conformance
# transcript. Terminal echo is disabled BEFORE the markers
# print, so the markers' visibility proves echo setup is done;
# the submitted line can then appear in snapshots only when the
# pane program (cat) consumes and writes it, never from tty
# echo racing the capture.
stty -echo || exit 1
printf 'SEED-TMUX-1\nSEED-TMUX-2\n'
exec cat
