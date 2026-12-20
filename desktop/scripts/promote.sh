#!/bin/sh
# Build the checked-out tree and install it as the app, in one run (see
# promote.ps1 for the options; they are the same). It never stops a running
# copy of the app; it waits for it to close.
set -e
exec node "$(dirname "$0")/channels.mjs" promote "$@"
