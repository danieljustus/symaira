#!/bin/sh
# Fake guard variant: sleeps past the daemon's 5 s guard timeout, so the
# daemon must kill the process group and deny with a "timed out" reason rather
# than hanging the session.
set -eu
cat >/dev/null
sleep 30
printf '%s\n' '{"decision":"allow","reason":"too late"}'
