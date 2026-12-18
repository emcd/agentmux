#!/bin/sh
# Delayed-output seed: stays silent for two seconds, then prints a
# marker and parks. Lets a poll observe the not-yet → fresh
# transition instead of an immediately-available snapshot.
sleep 2
printf 'LATE-LINE-1\n'
exec sleep 300
