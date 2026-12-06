# DCP Profile Library

`rawpicker` reads `.dcp` camera profiles from its own profile library directory and does not modify Adobe CameraRaw folders.

## Library Root & Environment Variable

The library root resolves in this priority order:

1. `RAWPICKER_PROFILES` environment variable, if set and non-empty.
2. Portable install folder (Windows/Linux only, excluded on macOS to preserve `.app` code signatures): `<exe_dir>/profiles`, **only if** `<exe_dir>/profiles/index.tsv` already exists.
3. Per-user standard OS data directory (`crate::triage::data_base_dir()/rawpicker/profiles`):
   - **Windows**: `%LOCALAPPDATA%\rawpicker\profiles`
   - **macOS**: `~/Library/Application Support/rawpicker/profiles`
   - **Linux**: `$XDG_DATA_HOME/rawpicker/profiles` or `~/.local/share/rawpicker/profiles`

## Directory Layout

```text
<root>/
  index.tsv
  <Vendor>/
    <Model>/
      <original file name>.dcp
```

- `<Vendor>` and `<Model>` are derived from each `.dcp` file's `UniqueCameraModel` tag (`0xC614`), sanitized for filesystem paths.
- `index.tsv` starts with a `#` header comment line followed by sorted `<UniqueCameraModel>\t<Vendor>/<Model>` entries.

## In-App Import (Recommended for Windows & macOS)

Open **Profile: Import...** (TopNavBar) or **··· → Manage DCP Profiles...** to launch the **Color Profiles (DCP)** manager:

- Automatically detects standard Adobe CameraRaw / Adobe DNG Converter profile locations on Windows and macOS (`%ProgramData%\Adobe\CameraRaw\CameraProfiles`, `%APPDATA%\Adobe\CameraRaw\CameraProfiles`, `/Library/Application Support/Adobe/CameraRaw/CameraProfiles`, `/Applications/Adobe DNG Converter.app/Contents/Resources/CameraProfiles`, `~/Library/Application Support/Adobe/CameraRaw/CameraProfiles`).
- Supports **Supported brands only (Nikon, Sony, Canon, OM System)** filtering for Adobe imports, plus **Import from Folder...** and **Import .dcp Files...** for custom third-party profiles.
- Rebuilds `index.tsv` atomically and hot-reloads the active viewport, EXIF resolver, and export caches without restarting.

## CLI Import (`dcp_import`)

You can also run `dcp_import` from the command line to populate or update the library:

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

- `--adobe <dir>`: Adobe CameraProfiles root (defaults to `C:\ProgramData\Adobe\CameraRaw\CameraProfiles` on Windows, `/Library/Application Support/Adobe/CameraRaw/CameraProfiles` on macOS, `/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles` on WSL/Unix).
- `--out <dir>`: Destination library root (defaults to `dcp_library_root()`).
- `--dry-run`: Scans and prints the summary without writing files or `index.tsv`.

Existing identical destination files are skipped (`unchanged`). Conflicting files with different bytes are never overwritten (`conflicts`). Re-running rebuilds `index.tsv` idempotently from all `.dcp` files in the library.
