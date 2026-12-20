#!/bin/sh
# Test builds beside the installed app, and promoting a tested build:
#   ./channel.sh build-test [--install]
#   ./channel.sh copy-state-to-test
#   ./channel.sh promote
#   ./channel.sh rollback
#   ./channel.sh status
# See channels.mjs for every option.
set -e
exec node "$(dirname "$0")/channels.mjs" "$@"
