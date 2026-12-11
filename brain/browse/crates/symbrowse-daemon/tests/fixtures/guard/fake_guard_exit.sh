#!/bin/sh
# Fake guard variant: refuses with a non-zero exit and a stderr reason, so the
# daemon must fall back to the documented deny-on-guard-failure decision.
set -eu
cat >/dev/null
printf '%s\n' 'fake guard refused (exit 7)' >&2
exit 7
