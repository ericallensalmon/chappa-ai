# Test channel icons

The test build's icons: the app's mark (`../source/chappa-icon.svg` and
`chappa-icon-tile-dark.svg`) with its rings in cool teals and an orange
"TEST" ribbon across the foot, so a test build is never taken for the
installed app in a taskbar, dock or start menu.

- `chappa-icon-test.svg`: the mark on a transparent background; `icon.ico`
  and the PNGs are made from it.
- `chappa-icon-test-tile-dark.svg`: on the macOS rounded tile; `icon.icns`
  is made from it.

Regenerate with the Tauri CLI from `desktop/`, as for the app's own icons:

    npx tauri icon src-tauri/icons/test/chappa-icon-test.svg -o <tmp>/bare
    npx tauri icon src-tauri/icons/test/chappa-icon-test-tile-dark.svg -o <tmp>/tile

then copy `32x32.png`, `128x128.png`, `128x128@2x.png` and `icon.ico` from
`<tmp>/bare`, and `icon.icns` from `<tmp>/tile`, into this folder.
`tauri.test.conf.json` names these files.
