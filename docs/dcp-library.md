# DCP Profile & 3D LUT Library

`rawpicker` reads `.dcp` camera profiles and `.cube` 3D LUTs from its own profile library directory and does not modify Adobe CameraRaw folders.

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
  luts/
    <creative_look>.cube        # Global standard sRGB 3D LUTs (all camera brands)
    <Vendor>/
      <Model>/
        <picture_control>.cube  # Camera-calibrated RAW 3D LUTs (optional)
  <Vendor>/
    <Model>/
      <original file name>.dcp  # Camera Matching DCP profiles
```

- `<Vendor>` and `<Model>` are derived from each `.dcp` file's `UniqueCameraModel` tag (`0xC614`), sanitized for filesystem paths.
- `index.tsv` starts with a `#` header comment line followed by sorted `<UniqueCameraModel>\t<Vendor>/<Model>` entries.
- `<root>/luts/*.cube` stores standard display-referred sRGB 3D LUTs (Stage 2 creative looks stacked after `DCP` or `Linear Matrix`).
- `<root>/luts/<Vendor>/<Model>/*.cube` stores camera-calibrated `CameraRaw` 3D LUTs (identified by `wb_applied_cam_rgb` / `shaper_gamma` headers from `clut_tool`, bypassing Stage 1 DCP). Legacy `<root>/<Vendor>/<Model>/*.cube` and flat `<root>/*.cube` files with `# camera_model=` or strict `TITLE` model tokens are also recognized as read-only fallbacks.

## In-App Import (Recommended for Windows & macOS)

### Camera Matching DCP Profiles

Open **DCP: Import...** (TopNavBar; becomes **DCP: Off** / **DCP: `<Profile>`** after import) or **··· → Manage DCP Profiles...** to launch the **Color Profiles (DCP)** manager:

- Automatically detects standard Adobe CameraRaw / Adobe DNG Converter profile locations on Windows and macOS (`%ProgramData%\Adobe\CameraRaw\CameraProfiles`, `%APPDATA%\Adobe\CameraRaw\CameraProfiles`, `/Library/Application Support/Adobe/CameraRaw/CameraProfiles`, `/Applications/Adobe DNG Converter.app/Contents/Resources/CameraProfiles`, `~/Library/Application Support/Adobe/CameraRaw/CameraProfiles`).
- Supports **Supported brands only (Nikon, Sony, Canon, OM System)** filtering for Adobe imports, plus **Import from Folder...** and **Import .dcp Files...** for custom third-party profiles.
- Rebuilds `index.tsv` atomically and hot-reloads the active viewport, EXIF resolver, and export caches without restarting.
- In the TopNavBar **DCP** dropdown, choose **Off**, **Match Camera EXIF** (automatically matches Nikon Picture Control, Sony Creative Style, Canon Picture Style, or Olympus/OM System Picture Mode and displays the compact active profile name such as `DCP: Standard` or `DCP: FL`), or a per-camera **Manual Override**.

### 3D LUTs (`.cube`)

Open the TopNavBar **LUT:** dropdown (`LUT: Off` by default):

- **Import .cube LUT...**: Copies a standard sRGB `.cube` file into `<root>/luts/` (or a `CameraRaw` `.cube` file into `<root>/luts/<Vendor>/<Model>/`), selects and enables it immediately, and hot-reloads the viewport.
- **Open LUT Folder...**: Creates and opens `<root>/luts/` in your system file manager so you can drop multiple `.cube` files in bulk.
- **Rescan LUTs**: Refreshes the LUT dropdown and active viewport after adding or removing `.cube` files manually.
- LUTs are strictly user-selected (no automatic `Auto` mode) and remembered across restarts: **Creative LUTs (sRGB)** stack cleanly after Stage 1 (`DCP` or `Linear Matrix`) across all camera brands (both **`DCP:`** and **`LUT:`** stay active), while **Camera RAW LUTs** (`<stem> [RAW]`) take over and temporarily bypass Stage 1 DCP on their calibrated camera model (**`DCP:`** dims with a bypass tooltip, selecting any DCP switches `LUT` to `Off`, and viewing another camera body automatically bypasses the `[RAW]` LUT back to DCP).

## CLI Import (`dcp_import`)

You can also run `dcp_import` from the command line to populate or update the DCP library:

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

- `--adobe <dir>`: Adobe CameraProfiles root (defaults to `C:\ProgramData\Adobe\CameraRaw\CameraProfiles` on Windows, `/Library/Application Support/Adobe/CameraRaw/CameraProfiles` on macOS, `/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles` on WSL/Unix).
- `--out <dir>`: Destination library root (defaults to `dcp_library_root()`).
- `--dry-run`: Scans and prints the summary without writing files or `index.tsv`.

Existing identical destination files are skipped (`unchanged`). Conflicting files with different bytes are never overwritten (`conflicts`). Re-running rebuilds `index.tsv` idempotently from all `.dcp` files in the library.
