# Test builds beside the installed app, and promoting a tested build:
#   .\channel.ps1 build-test [--install]
#   .\channel.ps1 copy-state-to-test
#   .\channel.ps1 promote
#   .\channel.ps1 rollback
#   .\channel.ps1 status
# See channels.mjs for every option.
$ErrorActionPreference = "Stop"
& node (Join-Path $PSScriptRoot "channels.mjs") @args
exit $LASTEXITCODE
