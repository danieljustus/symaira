#!/bin/sh
# Fake external risk decider for the daemon integration tests (#1562).
#
# The daemon spawns this as `<path> decide` and writes one JSON guard request
# to stdin (`{"command":...,"risk_class":...,"domain":...}`). The verdict is
# chosen by the request's domain so a single checked-in fixture covers the
# allow, confirm and deny paths without a Brain install or any network access.
set -eu
request=$(cat)
case "$request" in
*'"domain":"confirm.test"'*)
    printf '%s\n' '{"decision":"confirm","reason":"fake guard asks the person"}'
    ;;
*'"domain":"deny.test"'*)
    printf '%s\n' '{"decision":"deny","reason":"fake guard denies"}'
    ;;
*)
    printf '%s\n' '{"decision":"allow","reason":"fake guard allows"}'
    ;;
esac
