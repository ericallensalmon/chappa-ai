# Build the checked-out tree and install it as the app, in one run:
#   .\promote.ps1                       build now, wait for the app to close,
#                                       back up its state, install silently
#   .\promote.ps1 --launch               ...and start it afterwards
#   .\promote.ps1 --installer <file>    install an installer already built
#   .\promote.ps1 --tested              install the build made with the newest
#                                       test build (channel.ps1 build-test)
# Other options: --build <id>, --keep <n>, --allow-dirty, --timeout <s>.
# It never stops a running copy of the app; it waits for it to close.
$ErrorActionPreference = "Stop"
& node (Join-Path $PSScriptRoot "channels.mjs") promote @args
exit $LASTEXITCODE
