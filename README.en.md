# rawpicker

[繁體中文](README.md) | **English** | [日本語](README.ja.md)

A fast, native cross-platform (Windows / macOS / Linux) RAW viewer and culling workbench built in pure Rust + `wgpu`. Features pure-Rust multi-brand fast RAW decoders, zero-readback GPU develop, underwater macro optics analysis, linear Bayer focus sharpness heatmaps, batch GPU JPEG export, and Nikon Z8 / Z9 `-1 LSB` black-level lossless repair.

![rawpicker Detail View](docs/images/detail-view.png)

---

## Supported Brands, Cameras & RAW Formats

`rawpicker_gui` scans and opens five RAW extensions (`.NEF`, `.ARW`, `.CR2`, `.CR3`, `.ORF`). Direct GPU RAW develop uses a three-tier pipeline: **pure-Rust fast decoders → `rawler 0.8` fallback → Embedded JPEG fallback**. Standard 2×2 Bayer CFA (`cpp == 1`) integer RAW files enter GPU develop; unsupported compression variants or non-Bayer layouts safely fall back to their embedded JPEG preview.

| Brand | RAW Format | Supported Camera Families | Pure-Rust Fast Decoders (`src/decode/`) | AF Overlays & Metadata (`src/meta/`) | Color Profiles & Brand-Specific Features |
| --- | --- | --- | --- | --- | --- |
| **Nikon** | `.NEF` | **Z Mirrorless**: `Z 8`, `Z 9`, `Z 6_2`, `Zf`, `Zfc`, `Z30`, `Z50`, `ZR`, etc.<br>**DSLR**: `D850`, `D750`, `D500`, `Df`, `D7000`–`D7500`, `D3` / `D3S` / `D3X` / `D700`, `D300` / `D300S`, etc. | `fast_nef.rs`:<br>• 12/14-bit Lossless (single-strip & contiguous multi-strip, e.g. `D500`)<br>• 12/14-bit Lossy Compressed<br>• Other variants fall back to `rawler` or Embedded JPEG (High-Efficiency `HE`/`HE*` is outside `fast_nef` scope) | • Z series `AFInfo2 v0400` exact AF boxes & modes (`Single-point`, `Pinpoint`, `Dynamic S/M/L`, `Wide S/L/C1/C2`, `Auto-area`, `3D-tracking`), camera focus state (`Focus` / `OOF`), `MF` badge<br>• DSLR `AFInfo2` (`0100`/`0101`) & Multi-CAM 3500DX (`D300`/`D300S`) / 3500FX (`D3`/`D3S`/`D3X`/`D700`) 51-point reference grids | • Adobe `.dcp` auto-matching<br>• **NX Studio `.cube` 3D LUT** auto-matched to `PictureControlName` / `PictureControlBase`<br>• **Z 8 / Z 9 exclusive**: `-1 LSB` black-level notch detection, live GPU repair & verified bit-exact lossless `.NEF` export<br>• Built-in macro lens specs: `Z MC 50`, `Z MC 105`, `Micro-NIKKOR 105mm f/2.8G`, `Micro 60mm f/2.8G` |
| **Sony** | `.ARW` | **Alpha / ZV / Cinema / NEX Mirrorless**: `ILCE-*` (e.g. `ILCE-7RM5`, `ILCE-7SM3`, `ILCE-7M4`, `ILCE-6*`), `ZV-*`, `ILME-*` (`FX3`, `FX30`), `NEX-*`<br>**DSLR / SLT**: `SLT-*`, `DSLR-*` | `fast_arw.rs`:<br>• Lossless Tiled LJPEG (512×512 Rayon parallel tiles)<br>• Uncompressed 16-bit LE (except `DSC-R1`)<br>• ARW2 8-bit lossy compressed (`compression == 32767`) | • `FocusLocation` (`0x2027`) + `FocusFrameSize` (`0x2037`) exact AF box<br>• Legacy `Tag 0x202A` PDAF fallback<br>• AF modes (`Wide`, `Zone`, `Flexible Spot`, etc.) & `MF` badge<br>• Reads camera-reported `FNumber2` effective aperture & `FocusPosition2` | • Adobe `.dcp` auto-matched via `CreativeStyle` (`0xB020`)<br>• Built-in macro lens specs: `FE 90mm F2.8 Macro G OSS`, `FE 50mm F2.8 Macro` |
| **Canon** | `.CR2`<br>`.CR3` | **EOS R / EOS M Mirrorless**: `EOS R1`, `R3`, `R5`, `R6`, `R7`, `R8`, `R10`, `R50`, `R100`, `RP`, `R`, `EOS M*`<br>**EOS DSLR**: `1D X`, `5D`, `6D`, `7D`, `70D`–`90D`, `Rebel` / `Kiss`, `100D`–`850D` | • `fast_cr2.rs`: CR2 Lossless LJPEG (64-bit SWAR unstuffing & fused vertical-slice write)<br>• `fast_cr3.rs`: CR3 Lossless CRX (zero-copy ISOBMFF scanner & 64-bit Rice parallel decode)<br>• Other variants (e.g. C-RAW lossy) fall back to `rawler` or Embedded JPEG | • Parses both TIFF/EXIF (`.CR2`) and ISOBMFF UUID boxes (`.CR3`)<br>• `CanonAFInfo2` / `AFInfo3` (`0x0026` / `0x003C`) merges multi-point in-focus regions into a clean primary box + `MF` badge<br>• Reads `FocusDistanceUpper` / `Lower` from `ShotInfo` | • Adobe `.dcp` auto-matched via `PictureStyle`<br>• Automatic Full-Frame (36.0 mm) & APS-C (22.3 mm) sensor inference<br>• Built-in macro lens specs: `RF 100mm`, `EF 100mm` |
| **Olympus /<br>OM SYSTEM** | `.ORF` | **Micro Four Thirds Mirrorless**: `OM-1`, `OM-5`, `E-M1*`, `E-M5*`, `E-P*`, `PEN-F`, etc.<br>**Four Thirds DSLR**: `E-1`, `E-3`, `E-5`, `E-30`, `E-300` | `fast_orf.rs`:<br>• 12/14-bit Lossless Compressed (branchless `leading_zeros`)<br>• 12-bit Packed MSB32 (Rayon parallel) | • MakerNote sub-IFDs (`Equipment`, `CameraSettings`, `FocusInfo`)<br>• AF target/point decoding & `MF` badge<br>• Exact sensor width from `FocalPlaneDiagonal` (17.3 mm MFT) & `FocusDistance` | • Adobe `.dcp` library support<br>• Bellows-ratio effective aperture estimation for macro<br>• Built-in macro lens specs: `M.Zuiko 90mm f/3.5` (2:1), `60mm f/2.8`, `30mm f/3.5` |

> **Note**: Models with these five extensions supported by `rawler 0.8` outside the fast-decoder paths automatically fall back to `rawler` and use the same GPU develop pipeline. Non-2×2 Bayer or unsupported compression formats display the embedded JPEG preview.

---

## Feature Walkthrough

### 1. Instant Grid View, Multi-Brand Triage & Move Picked

![Grid View](docs/images/grid-view.png)

- **Header-Only Fast Loading**: Open a folder (or drag and drop files/folders) directly into a virtualized Grid View. Only file headers are read to extract thumbnails, EXIF metadata, and Nikon Z8/Z9 black-level issue badges (`Z8 BL` amber border & filter).
- **Filtering & Sorting**: Filter by `All`, `Picked`, `Rejected`, `Unmarked`, or `BL Issue`, and sort by `Capture Time` or `Filename`.
- **Read-Only External Triage Persistence**: Two-key triage flags (`P`/`S` Pick, `X` Reject, `U` Clear) are persisted outside your photo folders—**photo directories are never modified during culling**:
  - Windows: `%LOCALAPPDATA%\rawpicker\triage\`
  - macOS: `~/Library/Application Support/rawpicker/triage/` (honors `XDG_DATA_HOME` if set)
  - Linux: `$XDG_DATA_HOME/rawpicker/triage/` or `~/.local/share/rawpicker/triage/`

![Move Picked RAWs](docs/images/move-picked.png)

- **Organize Picked RAWs (`Move Picked...`)**: Move or copy `Picked` RAWs into `_Picked_RAWs/`:
  - Supports **Move** (with one-click `Undo Move`) and **Copy** modes.
  - Collision handling: `Skip existing` or `Auto-rename (_1)`.
  - Optional companion `.xmp`/`.dop` sidecar transfer (with shared-stem guard) and paired `.jpg`/`.jpeg` files.
  - Optional **Auto Z8/Z9 BL-Fix**, writing repaired `{stem}_BLFixed.NEF` files while leaving originals untouched.

---

### 2. Direct GPU RAW Develop, Live Tone & Underwater Macro Optics (Detail View)

![Detail View](docs/images/detail-view.png)

- **Shared-Device Zero-Readback GPU Pipeline (`src/gpu_raw/`)**:
  - Two-tier cache: Tier 1 GPU VRAM Slot Ring (packed 16-bit Bayer + `Rgba16Float` linear mipmaps `L1..L5`) paired with Tier 2 CPU decoded-RAW LRU and an isolated `DecodePool`.
  - Direction-adaptive prefetch (`[+1, +2, -1]` forward, `[-1, -2, +1]` backward) with atomic mid-decode cancellation when scrubbing quickly.
  - On-demand 1:1 5×5 MHC (Malvar-He-Cutler) ROI demosaic with spatial hysteresis when zoomed in, rendered directly to the swapchain with zero CPU readback.
  - Press `R` anytime to compare **Direct GPU RAW** against the **Embedded JPEG**.
- **Live Tone & White Balance (`Tone` Card)**:
  - **Temp**: CIE 1960 UCS (Robertson) `2000K`–`50000K` perceptual log white-balance slider (per-photo override).
  - **Exposure** (`-5.0..+5.0 EV`), **Contrast** (`-100..+100`), **Highlights**, **Shadows**, **Whites**, and **Blacks** re-develop directly in VRAM.
  - Every control supports direct numeric text input, double-click reset, and a one-click `Reset` button.
- **Optics Performance & Underwater Macro Diffraction (`Optics Performance`)**:
  - Designed for underwater (`n = 1.333`) and macro photography: computes `Effective Aperture`, `Focus Dist.`, `Magnification`, and `Depth of Field`.
  - Features a 3-zone log diffraction gauge with `100%` (pixel pitch) / `4K` / `Phone/Web` sharpness verdicts.
  - Built-in wet-lens `Diopter` selector (`None`, `+5`, `+10`, `+15`, `+20`).

---

### 3. GPU Focus Sharpness Heatmap & Vendor AF Overlays

![Focus Sharpness Heatmap](docs/images/focus-heatmap.png)

- **On-Demand Linear Bayer Sharpness Heatmap (`[H]`)**: Computes a noise-calibrated, contrast-invariant sharpness heatmap directly on linear 14-bit Bayer green pixels (`Order::G`) on the GPU, with a floating `Heatmap Opacity` slider and color scale.
- **Multi-Brand Native AF Overlays (`[F]`)**: Renders camera-authentic AF boxes, AF modes (e.g. Nikon `AF-C | Single-point AF | Focus`, Sony `AF-C | Flexible Spot` / `Wide`, Canon merged focus regions, Olympus AF target), and amber `MF` badges.
- **Instant 100% Focus Check**: Press `Space` or `Z` to toggle between Fit and `100%` centered on the AF box (or frame center).

---

### 4. Nikon Z8 / Z9 Black-Level `-1 LSB` Fix & Bit-Exact NEF Export

![Nikon Z8 Black Level Fix](docs/images/nikon-bl-fix.png)

- **Automatic Detection & Live Repair**: Detects per-CFA-quadrant black-level histogram notches (`c1008 * 3 < c1007`) on affected Nikon Z8 / Z9 files and applies live `+1 LSB` repair before develop and focus analysis, displaying `BL Fixed` status, affected pixel count, and per-channel thresholds in the Inspector.
- **Verified Bit-Exact Lossless `.NEF` Export**: Export single files (`↓ Export Fixed NEF` in Detail View) or batches (`Export Fixed NEF (N)` in Grid View). Re-encodes lossless Huffman strips with pixel-level verification while preserving 100% of original EXIF, MakerNotes, Picture Control, and embedded previews.

---

### 5. Batch GPU Export JPG

![Export JPG Modal](docs/images/export-jpg.png)

- **Full GPU Develop Export (`src/export_jpg.rs`, `src/gpu_raw/export.rs`)**: Exports JPEGs using the same GPU RAW develop pipeline as the viewer.
- **Export Options**:
  - Scope: `Picked`, `Selected`, or `All`.
  - Color Space: `sRGB`, `Adobe RGB`, or `Display P3` with embedded ICC v2 profile.
  - JPEG Quality (`1–100%`) and Resize Long Edge (`Original`, `3840`, `2560`, `2048`, `1920`).
  - Optional rebuilt RAW EXIF & GPS metadata, `Apply Tone adjustments`, and `Sharpen for Screen`.

---

### 6. Color Pipeline & Cloud Tools Menu

![Pipeline Menu Popover](docs/images/pipeline-menu.png)

Open the top-right `···` popover for live pipeline controls and cloud tools:

- **Camera Matching DCP**: Toggle Adobe `.dcp` camera profiles (dual-illuminant matrix, `ForwardMatrix`, 3D HSV `ProfileLookTable`, and hue-preserving `ProfileToneCurve`).
- **Picture Control LUT**: Switch Nikon NX Studio `.cube` 3D LUT matching (`Auto (NX)` / `Off`).
- **Black Level Fix (-1 LSB)**: Toggle live Z8/Z9 black-level repair for before/after inspection.
- **RAW Clipping Warning (`[C]`)**: 14-bit RAW highlight (red) and shadow (blue) clipping overlay.
- **Backup to Google Drive...**: Launch the Google Drive backup dialog.

---

## Keyboard Shortcuts

### Global (Grid & Detail View)

| Shortcut | Action |
| --- | --- |
| `G` | Toggle between Grid View and Detail View |
| `P` or `S` | Pick photo (or toggle Pick back to Unmarked) |
| `X` | Reject photo (or toggle Reject back to Unmarked) |
| `U` | Clear triage mark (Unmarked) |

### Grid View

| Shortcut | Action |
| --- | --- |
| `Enter` | Open selected photo in Detail View |
| `←` / `→` / `↑` / `↓` | Move selection across grid cells |

### Detail View

| Shortcut | Action |
| --- | --- |
| `←` / `A` | Previous visible photo |
| `→` / `D` | Next visible photo |
| `Space` or `Z` | Toggle Fit vs. `100%` zoom centered on AF box (or frame center) |
| `0` | Reset viewport to Fit |
| `Ctrl`/`Cmd` + `+`/`=` | Step up zoom preset (`6.25%` – `400%`) |
| `Ctrl`/`Cmd` + `-` | Step down zoom preset (`6.25%` – `400%`) |
| Wheel / Pinch | Continuous exponential zoom with `100%` snap (`±3%` band) |
| `H` | Toggle GPU focus sharpness heatmap overlay |
| `F` | Toggle AF reticle / `MF` badge overlay |
| `R` | Toggle Direct GPU RAW vs. Embedded JPEG display source |
| `C` | Toggle 14-bit RAW highlight/shadow clipping overlay |

---

## NX Studio `.cube` & Adobe `.dcp` Workflow

### NX Studio `.cube` 3D LUTs

Use `clut_tool` to capture any Nikon NX Studio Picture Control (or custom Creative Picture Control) as a `.cube` 3D LUT (`LUT_3D_SIZE 33`, `35,937` patches, `shaper_gamma=2.2`):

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
4. **Place into `profiles/`:**
   Put `<PictureControlName>.cube` in the profile directory (searched in `<exe_dir>/profiles/`, `./profiles/`, `RAWPICKER_PROFILES`, or platform default). `rawpicker_gui` matches filenames case-insensitively against each NEF's `PictureControlName` or `PictureControlBase`.

### Adobe `.dcp` Camera Profiles

Use `dcp_import` to import Adobe CameraRaw `.dcp` profiles and build `index.tsv`:

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

Override the profile library root via `RAWPICKER_PROFILES`. See [`docs/dcp-library.md`](docs/dcp-library.md) for the full specification.

---

## Google Drive Backup

Open `Backup to Google Drive...` from the `···` menu or Grid toolbar to back up RAW files from the current folder to your Google Drive:

- **Folder Layout**: Uploads to `<backup folder name>/<year>/<YYYY-MM-DD>/<file>` in My Drive (default root: `rawpicker-backup`). Date is read from EXIF capture time (falling back to file UTC mtime, or `unknown-date/`).
- **Scope**: All files in folder, Picked only, or All except Rejected.
- **SHA-256 Deduplication & Verification**:
  - `Scan & Check SHA-256` hashes local files and queries Drive `appProperties` (`rp_sha256`), skipping existing matches.
  - Uses least-privilege `drive.file` scope (only sees files uploaded by `rawpicker`; manually uploaded files are not visible to dedup).
  - Verifies Drive's returned `sha256Checksum` after upload (falling back to file-size comparison marked unverified if Drive omits the checksum).
- **Setup**:
  1. Create a Google Cloud Console project and enable the **Google Drive API**.
  2. Create a **Desktop app** OAuth client and download its JSON file.
  3. Click `Import Client JSON...`, then `Sign in with Google` to authorize via your default browser and a `127.0.0.1` loopback redirect.
- **Local Storage** (`0o600` token permissions on Unix; never writes to photo folders):
  - Windows: `%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS: `~/Library/Application Support/rawpicker/gdrive/`
  - Linux: `$XDG_DATA_HOME/rawpicker/gdrive/` or `~/.local/share/rawpicker/gdrive/`

---

## Project Layout & Binaries

### Binaries

| Binary | Source | Purpose |
| --- | --- | --- |
| `rawpicker_gui` | `src/bin/rawpicker_gui.rs` | Native `eframe`/`egui` + `wgpu` RAW viewer & culling GUI (accepts optional `[folder_or_raw_path]`) |
| `focus_map` | `src/bin/focus_map.rs` | Batch CLI focus analyzer (`--manifest`, `--order L\|G`, `--gpu`, `--no-bl-fix`, etc.) |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` generator (`generate`) and `.cube` extractor (`extract`) |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` importer and `index.tsv` builder |
| `focus_synth` | `src/bin/focus_synth.rs` | Synthetic validation suite (`T1`–`T7`, `T9`) for `focus_map` v1 |
| `synth_report` | `src/bin/synth_report.rs` | Synthetic CSV validation harness for the v1 CPU `sharpness` pipeline |
| `rawpicker` | `src/main.rs` | Single-file CPU/GPU decode & tile stats benchmark CLI |

### Core Modules (`src/`)

| Path | Responsibility |
| --- | --- |
| `src/decode/` (`fast_nef.rs`, `fast_arw.rs`, `fast_cr2.rs`, `fast_cr3.rs`, `fast_orf.rs`, `fast_ljpeg.rs`, `mod.rs`) | Multi-brand pure-Rust fast RAW decoders and `rawler` fallback dispatcher |
| `src/gpu_raw/` (`mod.rs`, `shaders.wgsl`, `export.rs`, `export.wgsl`) | Shared-device zero-readback GPU RAW develop, VRAM Slot Ring, MHC ROI demosaic, and GPU Export JPG pipeline |
| `src/focus.rs`, `src/focus_gpu.rs`, `src/focus_v12.wgsl` | v1/v1.2 linear Bayer focus analysis (CPU + `wgpu` compute) and heatmap generation |
| `src/meta/` (`tiff.rs`, `exif.rs`, `preview.rs`, `cr3.rs`, `canon.rs`, `olympus.rs`, `nikon/`, `sony/`, `af_policy.rs`, `quirks.rs`) | Pure-Rust TIFF/EXIF/ISOBMFF/MakerNote parsers, header-only thumbnail extraction, and 4-brand AF overlay policies |
| `src/optics.rs`, `src/wb.rs` | Underwater macro optics / diffraction / DoF engine, macro lens database, and CIE 1960 UCS (Robertson) WB math |
| `src/dcp.rs`, `src/dcp_library.rs`, `src/cube_lut.rs`, `src/color.rs` | Dual-illuminant `.dcp` math, profile library index, `.cube` 3D LUTs, and `sRGB / Display P3 / Adobe RGB` color management |
| `src/black_level_fix.rs`, `src/nef_writer.rs` | Nikon Z8/Z9 `-1 LSB` notch detector/fixer and bit-exact lossless NEF Huffman codec & exporter |
| `src/export_jpg.rs`, `src/move_picked.rs`, `src/triage.rs`, `src/prefs.rs` | Batch JPEG export with EXIF/ICC embedding, Move/Copy Picked (with Undo), external triage store, and user preferences |
| `src/gdrive/` (`oauth.rs`, `api.rs`, `hash_cache.rs`, `plan.rs`, `worker.rs`) | Google Drive `drive.file` OAuth, Drive v3 client, SHA-256 hash cache, and upload worker |
| `src/ui/`, `src/viewer/` | Custom widgets, icons, theme, native file dialogs, continuous exponential zoom, and image pyramid |
| `src/pureraw.rs` | DxO PureRAW 5 preset discovery and launcher (currently library-only; not wired into `rawpicker_gui`) |

---

## Platform Support & Building from Source

### GitHub Actions Builds & Releases

- **CI (Push / Pull Request)**: Builds Linux `x86_64`, Windows `x86_64`, and macOS Apple Silicon (`aarch64-apple-darwin`, `MACOSX_DEPLOYMENT_TARGET=11.0`).
- **Releases (`v*` tags)**: Publishes Windows `x86_64` `.zip`, macOS Universal2 (`aarch64` + `x86_64`) `.dmg` / `.tar.gz` / CLI `.tar.gz`, and `SHA256SUMS.txt`.
- **macOS Gatekeeper Note**: Release `.app` bundles and CLI binaries are ad-hoc signed (`codesign --force --sign -`). On first launch, allow via **System Settings → Privacy & Security → Open Anyway** or run `xattr -cr rawpicker.app`. Do not modify files inside `rawpicker.app`; place custom `.cube` / `.dcp` profiles in `~/Library/Application Support/rawpicker/profiles/` (or `RAWPICKER_PROFILES`).

### Native Build (Windows / macOS / Linux)

Requires the Rust toolchain (`cargo` / `rustc`) and a `wgpu`-compatible GPU driver (Vulkan / DX12 / Metal):

```bash
cargo build --release --bin rawpicker_gui
```

- Output binary: `target/release/rawpicker_gui` (or `target\release\rawpicker_gui.exe` on Windows, where `windows_subsystem = "windows"` hides the console window in release builds).
- Add `--features mcp` to enable the optional `egui_mcp` automation/inspection interface.

### WSL2 / Linux Cross-Compilation to Windows

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker_gui
```

Output binary: `target/x86_64-pc-windows-gnu/release/rawpicker_gui.exe`.

---

## Acknowledgements & References

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO** (MIT) — Nikon Z8/Z9 per-CFA-quadrant black-level `-1 LSB` notch detection and repair algorithm.
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)** (MIT) — Nikon lossless Huffman codec and NEF TIFF/SubIFD re-encoding architecture.
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` visualization and reticle design inspiration.
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — Two-key culling workflow and asymmetric prefetch inspiration.
- Built with [`rawler`](https://crates.io/crates/rawler), [`wgpu`](https://crates.io/crates/wgpu), [`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui), [`zune-jpeg`](https://crates.io/crates/zune-jpeg), [`jpeg-encoder`](https://crates.io/crates/jpeg-encoder), [`rayon`](https://crates.io/crates/rayon), [`bytemuck`](https://crates.io/crates/bytemuck), [`pollster`](https://crates.io/crates/pollster), and [`rfd`](https://crates.io/crates/rfd).
