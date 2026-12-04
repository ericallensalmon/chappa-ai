# App icon sources

- `chappa-icon.svg`: the mark on a transparent background. Windows (`icon.ico`), Linux (PNGs) and the Windows store logos are made from it.
- `chappa-icon-tile-pale.svg`: the mark on the macOS rounded tile; `icon.icns` is made from it.
- `chappa-icon-tile-dark.svg`: the same on a dark tile, kept as the alternative for macOS.

Regenerate with the Tauri CLI from `desktop/`:

    npx tauri icon src-tauri/icons/source/chappa-icon.svg -o <tmp>/bare
    npx tauri icon src-tauri/icons/source/chappa-icon-tile-pale.svg -o <tmp>/tile

then copy every file from `<tmp>/bare` except `icon.icns` (and the android/ios folders) into `src-tauri/icons/`, and `icon.icns` from `<tmp>/tile`.
