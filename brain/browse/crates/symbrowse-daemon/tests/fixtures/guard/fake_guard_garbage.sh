#!/bin/sh
# Fake guard variant: answers with something that is not a verdict, so the
# daemon must deny with an "unparseable verdict" fallback reason.
set -eu
cat >/dev/null
printf '%s\n' 'not a verdict'
