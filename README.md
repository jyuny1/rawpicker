# rawpicker

Lightning-fast native Windows and macOS RAW viewer, GPU focus-culling workbench, and Nikon Z8/Z9 black-level fixer built in pure Rust + `wgpu`.

---

## Highlights & Key Features

- **Direct GPU 14-bit RAW Develop (`wgpu`)**
  - Decodes 45.7 MP lossless NEF files and develops directly on the GPU (no embedded JPEG stage on open; press `R` anytime to toggle Embedded JPEG).
  - Live `EV` exposure slider (`-3.0..+3.0 EV`) and 14-bit RAW highlight-clipping overlay (`C`).
  - Automatic **Adobe `.dcp` Camera Matching** (`ForwardMatrix` + 3D HSV `ProfileLookTable` + hue-preserving `ProfileToneCurve`) and **NX Studio `.cube` 3D LUT** support (matched automatically to NEF `PictureControlName` / `PictureControlBase`).
  - ACES-style C1 gamut compression and `sRGB` / `Display P3` / `Adobe RGB` output color management.

- **Quantitative v1.2 Linear Focus Analysis (`Order::G`)**
  - Noise-calibrated, contrast-invariant sharpness heatmap (`H`) and AF-region scoring (`af_lnR ± SE_tot`, precision-gated `af_p75_lnR`, `low_snr`, `af_clipped_warn`, `noise_model_suspect`).
  - Computed directly on linear 14-bit Bayer green pixels on the GPU (`~9.2 ms` on RTX 2070 SUPER) with transparent CPU fallback.

- **Nikon-Authentic AF Overlays**
  - Pure-Rust `src/meta/` TIFF/EXIF/MakerNote (`AFInfo2`) parser draws mode-specific Nikon AF reticles (`Single`, `Pinpoint`, `3D-tracking`, `Dynamic S/M/L`, `Wide S/L/Custom`, `Auto-area`).
  - Displays a clean amber `MF` badge without a box for manual-focus shots.

- **Instant Grid View & Zero-Latency Browsing**
  - Opens folders directly into a virtualized Grid View (`G`) with instant header-only (`384 KB`) thumbnail + EXIF tag extraction (`MF`, `OOF`, AF mode, aperture/shutter/ISO).
  - `Analyze All` background GPU folder scan populates live `lnR`, `CLIP`, `LOW SNR`, and `BL` badges on every Grid card.
  - Asymmetric `[-1, +2]` settle-delay (`250 ms`) background prefetch, instant thumbnail placeholder while developing, and farthest-first 8-slot cache eviction.
  - Continuous exponential wheel/pinch zoom with `100%` snap (`±3%`) and area-averaged CPU pyramid reduction.

- **Two-Key Triage & External Persistence**
  - `P` / `S` (Pick), `X` (Reject), `U` (Clear), optional `Auto-advance`, and filter bar (`All / Picked / Rejected / Unmarked`).
  - Persists triage state externally under `%LOCALAPPDATA%\rawpicker\triage\` on Windows, `~/Library/Application Support/rawpicker/triage/` on macOS (or `$XDG_DATA_HOME/rawpicker/triage/`), and `$XDG_DATA_HOME/rawpicker/triage/` / `~/.local/share/rawpicker/triage/` on Linux — **100% read-only on photo folders**.

- **DxO PureRAW 5 Batch Integration**
  - Auto-discovers `PureRAWv5.exe` and `ProcessingPresets.json` (defaulting to safe `DeepPRIME 3 - DNG`).
  - Supports headless `--batch-file` preset execution and chunked UI launch (`MAX_UI_CMD_CHARS = 28,000`).
  - Guards against multi-file `SmartObjectFormat` failures and warns/confirms on `ExportToApplicationActivatedValue` presets.
  - Supports optional pre-send Z8/Z9 black-level fixing (`Fix BL before PureRAW`) plus one-click `Copy Picked NEFs...`.

- **Nikon Z8 / Z9 Black-Level −1 LSB Fix & Bit-Exact NEF Export**
  - Automatic per-CFA-quadrant histogram notch detection (`c1008 * 3 < c1007`) and `+1` correction prior to focus analysis and RAW develop.
  - Verified bit-exact lossless `.NEF` export (`Export Fixed NEF...`) preserving 100% of original EXIF, MakerNotes, Picture Control, and embedded previews.

---

## Measured Performance

Measured on Windows native (NVIDIA GeForce RTX 2070 SUPER, Vulkan backend) with a 45.7 MP Nikon Z8 lossless `.NEF` (~47 MB):

| Stage | Measured Time | Notes |
| --- | --- | --- |
| Header-only thumbnail + EXIF extract | `~1–2 ms` / photo | `384 KB` header read |
| SSD NEF read (46.7 MB) | `13.2–13.6 ms` | Sequential file read |
| CPU 14-bit lossless RAW decode (`rawler`) | `~245 ms` | Full Bayer `u16` unpack |
| RAW upload to VRAM (91.4 MB) | `14.3–14.8 ms` | Reused GPU buffers |
| GPU v1.2 focus analysis (`Order::G`) | `9.2–10.5 ms` | Includes `0.30 ms` stats readback |
| End-to-end single-photo RAW + GPU focus analysis | `~326–366 ms` | Cold file open to display + scores |
| Live VRAM re-develop (`EV` / `Profile` / `Color` / `RAW Clip`) | `~6–8 ms` | Reuses cached Bayer data in VRAM |
| Bit-exact lossless fixed `.NEF` export | `~1.3 s` | Decode + fix + Huffman re-encode + verify |

---

## Keyboard Shortcuts

### Global (Grid & Single View)

| Shortcut | Action |
| --- | --- |
| `G` | Toggle between Grid View and Single View |
| `P` or `S` | Pick photo (or toggle Pick back to Unmarked) |
| `X` | Reject photo (or toggle Reject back to Unmarked) |
| `U` | Clear triage mark (Unmarked) |

### Grid View

| Shortcut | Action |
| --- | --- |
| `Enter` | Open selected photo in Single View |
| `←` / `→` / `↑` / `↓` | Move selection across grid cells |

### Single View

| Shortcut | Action |
| --- | --- |
| `←` / `A` | Previous visible photo |
| `→` / `D` | Next visible photo |
| `Space` or `Z` | Toggle Fit vs. `100%` zoom centered on AF box (or frame center) |
| `0` | Reset viewport to Fit |
| `Ctrl`/`Cmd` + `+`/`=` | Step up zoom preset (`6.25%` – `400%`) |
| `Ctrl`/`Cmd` + `-` | Step down zoom preset (`6.25%` – `400%`) |
| Wheel / Pinch | Continuous exponential zoom with `100%` snap (`±3%` band) |
| `H` | Toggle focus sharpness heatmap overlay |
| `F` | Toggle Nikon AF reticle / `MF` badge overlay |
| `R` | Toggle Direct GPU RAW vs. Embedded JPEG display source |
| `C` | Toggle 14-bit RAW highlight-clipping overlay |

---

## NX Studio HALD CLUT `.cube` & Adobe `.dcp` Workflow

### NX Studio `.cube` 3D LUTs

Use `clut_tool` to capture any Nikon NX Studio Picture Control (or custom Creative Picture Control) into a `.cube` 3D LUT (`LUT_3D_SIZE 33`, `35,937` patches, `shaper_gamma=2.2`):

1. **Generate a HALD CLUT `.NEF` from a template NEF:**
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. **Process in Nikon NX Studio:**
   Open `<hald.NEF>` in NX Studio, apply the target Picture Control, and export as an uncompressed 8-bit or 16-bit RGB `.tif`.
3. **Extract the `.cube` 3D LUT:**
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. **Install into `profiles/`:**
   Place `<PictureControlName>.cube` inside `profiles/` (searched next to the executable, `./profiles/`, or `E:\rawpicker\profiles`). `rawpicker_gui` automatically matches `.cube` filenames (case-insensitively) against each NEF's `PictureControlName` or `PictureControlBase`.

### Adobe `.dcp` Camera Profiles

Use `dcp_import` to import Adobe CameraRaw `.dcp` profiles into `rawpicker`'s indexed profile library (`RAWPICKER_PROFILES`, defaulting to `E:\rawpicker\profiles` on Windows or `/mnt/e/rawpicker/profiles` on WSL/Unix):

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

See [`docs/dcp-library.md`](docs/dcp-library.md) for the full `index.tsv` library specification.

---

## Google Drive Backup

Use `Backup to Google Drive...` (Grid toolbar or Inspector panel) to copy the current folder's RAW files to your own Google Drive.

- **Layout**
  - Files upload to `<backup folder name>/<year>/<YYYY-MM-DD>/<file>` in My Drive. The default name is `rawpicker-backup`.
  - The date comes from the NEF EXIF capture date. Without EXIF, rawpicker uses the file modified date (UTC). Without both, files go to `unknown-date/`.
  - Scope choices: all files in the folder, picked only, or all except rejected.
- **SHA-256 dedup**
  - `Scan & Check SHA-256` hashes each file and looks up its hash in Drive `appProperties` (`rp_sha256`). Matching files are skipped.
  - The `drive.file` scope only sees files that rawpicker uploaded. Files added by other tools or by hand are not found, so they can upload again.
  - After each upload, rawpicker compares the Drive `sha256Checksum` with the local hash. A mismatch is reported as failed. Drive does not always return a checksum. In that case rawpicker compares the size and reports the file as unverified.
- **Setup**
  1. In Google Cloud Console, create a project and enable the **Google Drive API**.
  2. Create an OAuth client of type **Desktop app** and download its JSON file.
  3. In the dialog, click `Import Client JSON...`, then `Sign in with Google`.
  4. If the dialog asks for `Re-authenticate`, sign in again to grant Drive access.
  - Sign-in opens your system default browser (Windows `rundll32 url.dll,FileProtocolHandler`, macOS `open`, Linux `xdg-open`). rawpicker listens on a `127.0.0.1` loopback port for the OAuth redirect.
- **Local data**
  - The token, the imported client JSON, and the SHA-256 hash cache are stored here:
    - Windows: `%LOCALAPPDATA%\rawpicker\gdrive\`
    - macOS: `~/Library/Application Support/rawpicker/gdrive/` (honors `XDG_DATA_HOME` if set)
    - Linux: `$XDG_DATA_HOME/rawpicker/gdrive/` or `~/.local/share/rawpicker/gdrive/`
  - The token file is private to your user (`0o600` on Unix).
  - rawpicker never writes files into your photo folders.

---

## Project Layout & Binaries

### Binaries

| Binary | Source | Purpose |
| --- | --- | --- |
| `rawpicker_gui` | `src/bin/rawpicker_gui.rs` | Native `eframe`/`egui` + `wgpu` RAW viewer & focus-culling GUI (accepts optional `[folder_or_nef_path]`) |
| `focus_map` | `src/bin/focus_map.rs` | Batch CLI focus analyzer (`--manifest`, `--out`, `--groups`, `--order L\|G`, `--gate-k`, `--gate-nmin`, `--force-equalize`, `--z-low`, `--sigma-scale`, `--gpu`, `--no-bl-fix`) |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` generator (`generate`) and `.cube` extractor (`extract`) |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` importer and `index.tsv` builder (`--adobe`, `--out`, `--dry-run`) |
| `focus_synth` | `src/bin/focus_synth.rs` | Synthetic validation suite (`T1`–`T7`, `T9`) for `focus_map` v1 |
| `synth_report` | `src/bin/synth_report.rs` | Synthetic CSV validation harness for the v1 CPU `sharpness` pipeline |
| `rawpicker` | `src/main.rs` | Single-NEF CPU/GPU decode & tile stats benchmark (`<nef_path> [--roi x,y,w,h] [--tiles-out <path>] [--no-gpu]`) |

### Core Modules (`src/`)

| Path | Responsibility |
| --- | --- |
| `src/focus.rs`, `src/focus_gpu.rs`, `src/focus_v12.wgsl` | v1/v1.2 linear Bayer focus analysis (CPU + `wgpu` compute) & direct GPU 14-bit RAW develop pipeline |
| `src/meta/` (`tiff.rs`, `exif.rs`, `preview.rs`, `frame.rs`, `model.rs`, `quirks.rs`, `nikon/`) | Pure-Rust TIFF/EXIF/MakerNote (`AFInfo2`) parser, header-only thumbnail extractor, and Nikon AF grid mapping |
| `src/dcp.rs`, `src/dcp_library.rs`, `src/cube_lut.rs`, `src/color.rs` | `.dcp` dual-illuminant parser/math, profile library index, `.cube` 3D LUT parser, and `sRGB / Display P3 / Adobe RGB` conversions |
| `src/black_level_fix.rs`, `src/nef_writer.rs` | Nikon Z8/Z9 `-1` LSB notch detector/fixer and bit-exact lossless NEF Huffman codec & exporter |
| `src/gdrive/` (`oauth.rs`, `api.rs`, `hash_cache.rs`, `plan.rs`, `worker.rs`) | Google Drive backup: `drive.file` OAuth, Drive v3 client, SHA-256 hash cache, backup planner, and upload worker |
| `src/triage.rs`, `src/pureraw.rs` | External folder-keyed triage JSON store and DxO PureRAW 5 preset discovery & launcher |
| `src/viewer/` (`zoom.rs`, `pyramid.rs`) | Continuous exponential zoom math, presets, and area-averaged CPU pyramid downsampling |
| `src/sharpness.rs`, `src/synth.rs`, `src/focus_synth.rs`, `src/gpu.rs`, `src/tiles.rs`, `src/shader.wgsl` | v1 sharpness reference, synthetic scene/validation generators, and CLI benchmark/tile utilities |

---

## macOS Support & Builds

- **GitHub Actions Builds & Releases**
  - Push and pull request workflows build native Apple Silicon (`aarch64-apple-darwin`) binaries on `macos-15` (`MACOSX_DEPLOYMENT_TARGET=11.0`) alongside Linux and Windows (`x86_64`) builds.
  - Version tags (`v*`) and manual `workflow_dispatch` runs build Universal2 (`aarch64` + `x86_64`) macOS bundles and CLI archives (`rawpicker-macos-*.tar.gz`, `rawpicker-macos-*.dmg`, and `rawpicker-cli-macos-*.tar.gz`).
  - Pushing a `v*` tag automatically creates a GitHub Release containing the Windows `x86_64` `.zip` (`rawpicker-windows-x86_64.zip`), macOS Universal2 `.dmg` / `.tar.gz` / CLI `.tar.gz`, and `SHA256SUMS.txt`.
- **Ad-Hoc Signature & Gatekeeper**
  - Release `.app` bundles and standalone macOS CLI binaries are ad-hoc signed (`codesign --force --sign -`). On first launch, allow the app in **System Settings → Privacy & Security → Open Anyway** or clear the quarantine attribute with `xattr -cr rawpicker.app`.
  - Do not add, edit, or delete files inside a signed `rawpicker.app` bundle, as doing so invalidates the code signature. Put custom `.cube` LUTs and `.dcp` profiles in the external profile directory instead.
- **macOS Paths**
  - Triage store: `~/Library/Application Support/rawpicker/triage/` (honors `XDG_DATA_HOME` if set).
  - Google Drive backup data: `~/Library/Application Support/rawpicker/gdrive/` (honors `XDG_DATA_HOME` if set).
  - DCP & `.cube` profile library: `~/Library/Application Support/rawpicker/profiles/` (overridden by `RAWPICKER_PROFILES` if set; `.cube` lookup also checks `<exe_dir>/profiles/`, `rawpicker.app/Contents/Resources/profiles/`, and `./profiles/`).
  - Default Adobe CameraRaw import source for `dcp_import`: `/Library/Application Support/Adobe/CameraRaw/CameraProfiles`.
- **DxO PureRAW 5 on macOS**
  - Discovers `/Applications/DxO PureRAW 5.app` and `~/Applications/DxO PureRAW 5.app`.
  - Use **Open in PureRAW UI** (launches via `/usr/bin/open -a`), which also supports **Fix BL before PureRAW** for affected Nikon Z8/Z9 files. Headless `--batch-file` CLI mode is disabled on macOS pending macOS CLI verification.
- **Metal GPU Note**
  - macOS builds run `wgpu` on the Metal backend. Because Metal enables fast-math by default, verify focus-metric numeric parity (`lnR`, `SE_tot`, heatmap values) against the CPU reference on real Apple Silicon hardware.

---

## Building from Source

### Native Windows

Requires the Rust toolchain (`cargo` / `rustc`) and a `wgpu`-compatible GPU driver (Vulkan / DX12):

```powershell
cargo build --release --bin rawpicker_gui
```

The compiled executable is at `target\release\rawpicker_gui.exe`. Note that `rawpicker_gui` enables `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`, so release builds suppress the Windows console window automatically.

### WSL2 / Linux Cross-Compilation to Windows

Install the `x86_64-pc-windows-gnu` Rust target and `mingw-w64`, then build the Windows binary from WSL2 or Linux:

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker_gui
```

The cross-compiled binary is written to `target/x86_64-pc-windows-gnu/release/rawpicker_gui.exe`.

---

## Acknowledgements & References

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO** (MIT) — Nikon Z8/Z9 per-CFA-quadrant black-level `-1` LSB notch detection and repair algorithm.
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)** (MIT) — Nikon lossless Huffman codec and NEF TIFF/SubIFD re-encoding architecture.
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` visualization and reticle design inspiration.
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — Two-key culling workflow and asymmetric prefetch inspiration.
- Built with [`rawler`](https://crates.io/crates/rawler), [`wgpu`](https://crates.io/crates/wgpu), [`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui), [`zune-jpeg`](https://crates.io/crates/zune-jpeg), [`rayon`](https://crates.io/crates/rayon), [`bytemuck`](https://crates.io/crates/bytemuck), [`pollster`](https://crates.io/crates/pollster), and [`rfd`](https://crates.io/crates/rfd).
