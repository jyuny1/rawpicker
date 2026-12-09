# rawpicker

[繁體中文](README.md) | [简体中文](README.zh-CN.md) | **English** | [日本語](README.ja.md)

### Pre-Lightroom GPU RAW Culling for High-Volume Dive Trips

Back from a dive trip with 300+ RAWs a day—or 3,300+ across a liveaboard? Without Lightroom, it's hard to tell if the eye is tack sharp or whether dark shadows will recover. Yet importing every frame bogs down your laptop and bloats your catalog. `rawpicker` lets you **skip the import and keep original folders 100% untouched**, spot tack-sharp frames and salvageable underwater RAWs on the spot, and send only your keepers to Lightroom.

**Native Windows & macOS** · **Nikon / Sony / Canon / OM SYSTEM** · **100% Read-Only on Original Folders**

**[Download Latest Release (Windows / macOS)](https://github.com/jyuny1/rawpicker/releases/latest)** · [Benchmarks](#performance-benchmarks) · [Is My Camera Supported?](#is-my-camera-supported) · [Keyboard Shortcuts](#keyboard-shortcuts)

> [!IMPORTANT]
> **First-Launch Note (v1.3.3+ · Windows / macOS)**  
> `rawpicker` is free open-source software built publicly on GitHub Actions, but release binaries are not yet commercially code-signed/notarized. You will see an OS security prompt **on the first run only** (once allowed, subsequent launches open normally):
> - **Windows (SmartScreen)**: When "Windows protected your PC" appears, click **More info → Run anyway** (or right-click `rawpicker.exe` → **Properties** → check **Unblock** → **Apply**).
> - **macOS (Gatekeeper)**: After dragging `rawpicker.app` into Applications and attempting to open it once, go to **System Settings → Privacy & Security** and click **Open Anyway**, or run `xattr -cr /Applications/rawpicker.app` in Terminal.

![rawpicker Detail View](docs/images/detail-view.png)

## From Thousands of RAWs to Keepers in 4 Steps

### 1. Browse Without Importing—Drop Your Folder, Zero Risk to Originals

![Welcome screen—open or drop a RAW folder](docs/images/welcome.png)

![Grid View](docs/images/grid-view.png)

- **Browse Straight Off the Card or Drive**: Drop your dive folder into the window to scan thumbnails and exposure settings directly from file headers—no waiting on a Lightroom import bar.
- **Stay Focused on Undecided Shots**: Sort by `Capture Time` or `Filename` and filter by `All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue` so you can pick up right where you left off.
- **100% Read-Only Safety**: All `Pick` and `Reject` marks are stored in an external app data folder, so `rawpicker` **never writes stray files to your memory card or original folders**.

---

### 2. Nail the Sharpest Frame in Any Burst: One-Key 100% Focus Zoom & Sharpness Heatmap

![100% focus-point pixel peep with Pick and Reject marks](docs/images/focus-zoom-100.png)

![Focus Sharpness Heatmap](docs/images/focus-heatmap.png)

When shooting macro in surge with less than 1 mm of depth of field, 20 consecutive frames look identical as thumbnails—yet only 1 or 2 actually nailed the eye:

- **See Exactly Where the Camera Focused**: Overlays native Nikon / Sony / Canon / OM SYSTEM AF boxes along with `MF` and `OOF` indicators.
- **One Tap to Check Focus, Two Keys to Cull**: Stop zooming and panning around every frame—hit `Space` or `Z` to snap straight to `100%` on the AF box, step through the burst auto-centered at 100%, and press `P` to Pick or `X` to Reject.
- **Sharpness Heatmap (`[H]`) Ends the Guesswork**: Torn between two nearly identical frames? Press `H` to toggle the sharpness heatmap and see right away whether peak focus landed on the critter's eye or the coral behind it.
- **Underwater Macro Optics & Diffraction Check (`Optics Performance`)**:
  - Automatically computes **Effective Aperture**, **Focus Distance**, **Magnification**, and **Depth of Field** for underwater refraction (`n = 1.333`), with built-in wet-lens `Diopter` presets (`+5` / `+10` / `+15` / `+20`).
  - A green / amber / red 3-zone diffraction gauge maps your `Effective Aperture` to `Clear`, `Softening`, or `Soft` at `100%` view based on the camera's pixel pitch; hover over the gauge to see the Airy disk size plus diffraction limits and sharpness status for `100%`, `4K`, and `Phone/Web` output—helping you diagnose soft frames and adjust aperture before the next dive.

![Underwater macro optics card and 3-zone diffraction gauge tooltip](docs/images/optics-diffraction.png)

---

### 3. Check Shadow Recovery, White Balance & Camera Color on Real RAWs

![Pipeline & Color Menu](docs/images/pipeline-menu.png)

Straight-out-of-camera underwater RAWs often look cyan, dark, or hot on white sand and bright nudibranchs—so it's easy to hang on to hundreds of "maybe" shots just in case:

- **Quick Live Recoverability Check**: The `Tone` panel adjusts `Temp` (`2000K`–`50000K`), `Exposure`, `Contrast`, `Highlights`, `Shadows`, `Whites`, and `Blacks` live on the full RAW data. Nudge a slider to verify shadow detail and color recovery on the spot, then hit `P` or `X` with confidence.
- **Highlight & Shadow Clipping Alert (`[C]`)**: Press `C` to flag blown highlights (red) and crushed blacks (blue) so you never have to guess.
- **Quick Camera JPEG Comparison (`[R]`)**: Press `R` anytime to flip between live RAW rendering and the camera's embedded JPEG.
- **Optional Camera Profiles (`.dcp`) & Custom 3D LUTs (`.cube`, Both Off by Default)**: Both `Camera Matching DCP` and `3D LUT` are **disabled by default**—culling and focus checking work smoothly without them. If you want colors to match Lightroom or preview custom grades across any camera brand, import `.dcp` camera profiles (auto-matched from each RAW file's EXIF camera profile) and pick custom creative sRGB `.cube` LUTs (all cameras, stacking cleanly as `DCP + sRGB LUT`) or camera-calibrated `[RAW]` `.cube` LUTs right from the top bar; your selected LUT is remembered across restarts (see below).

> **How it hands off to Lightroom**: `Tone` adjustments are live previews for culling (and optional for `Export JPG`). `rawpicker` **never modifies original RAWs and does not write Lightroom `.xmp` ratings or Develop settings**—your files enter Lightroom completely clean.

---

### 4. Finish Cleanly: Send Only Keepers to Lightroom, or Share JPGs From the Boat

![Move Picked RAWs into _Picked_RAWs/](docs/images/move-picked.png)

- **Turn Thousands into One Clean Keeper Folder (`Move Picked...`)**:
  - Gather all `Picked` RAWs into `_Picked_RAWs/` so **Lightroom imports only your keepers**, cutting import time and keeping your catalog lean.
  - Supports **Move** (with one-click `Undo Move` safety) or **Copy**, and optionally brings along existing `.xmp`/`.dop` sidecars and paired `.jpg` files.

![Export JPG](docs/images/export-jpg.png)

- **Share Favorites Without Opening Lightroom (`Export JPG`)**:
  - Want to share a few favorites with dive buddies or post from the resort? Batch-export `Picked` photos with your live `Tone` tweaks applied.
  - Choose `sRGB`, `Display P3`, or `Adobe RGB` (with embedded ICC v2 profile), long-edge resize (`Original` / `3840` / `2560` / `2048` / `1920`), and screen sharpening—while preserving full EXIF and GPS metadata.

---

## Why Not Cull in Finder, File Explorer, or Lightroom?

Three or four dives a day easily fill a card with 300+ RAWs, and a full liveaboard pushes past 3,300 files fast. What slows culling down isn't clicking—it's **second-guessing dozens of look-alike frames because you can't tell which ones are actually worth keeping**:

- **In Finder / File Explorer**: Flipping through RAWs lags, there's no AF point overlay, and you're stuck with compressed blue-green camera previews—so you can't tell if the eye is tack sharp or if the shadows will hold up. You either delete a keeper by mistake or hoard everything just in case.
- **Importing Everything into Lightroom First**: You wait for thousands of files to import and build previews before you can even start deciding, and thousands of soft/backscatter rejects clog your catalog until you go back and purge them.

`rawpicker` removes the friction on both sides so you can **make fast, confident Keep/Reject calls before Lightroom**:

| Where Culling Gets Stuck | OS File Browser<br>(Finder / File Explorer) | Import Everything into Lightroom First | Cull in `rawpicker` First,<br>Import Only Keepers to Lightroom |
| --- | --- | --- | --- |
| **Opening hundreds or thousands of RAWs** | Missing RAW codecs or sluggish thumbnails; stutters when flipping through bursts | Must create a catalog, import every file, and wait for previews | Drop a folder to browse without importing—reads file headers only (< 0.3 ms/file warm) for thumbnails & EXIF |
| **Dozens of near-identical burst frames—which one nailed focus?** | No camera AF box; manual zoom & pan on every frame to find the eye | Doesn't show native multi-brand AF boxes or sharpness heatmaps by default | Shows native AF boxes across 4 brands; `Space` snaps to 100% on the focus point; `H` toggles the sharpness heatmap |
| **Dark, cyan underwater shots—are they salvageable?** | Usually shows embedded JPEG only—hard to judge shadows or blown sand | Must wait for full import before testing sliders in Develop | Real-time GPU RAW rendering: test WB and exposure on the spot, press `C` for clipping alerts |
| **Messy file moves & bloated catalogs** | Manual copy/paste easily misses paired JPGs or sidecars | Thousands of soft and backscatter rejects bloat your catalog until purged | Marks are saved externally—original folders stay untouched; `Move Picked` (with Undo) gathers keepers |
| **Best role in your workflow** | Quick look at a single file | Fine editing, color grading, and final delivery | **First stop after every dive: turn thousands of RAWs into a clean keeper set** |

---

## Built-In Dive-Trip Tools

### Match Lightroom Color & Apply Custom 3D LUTs: Import `.dcp` & `.cube` In-App (Both Off by Default)

> **Why are DCP and 3D LUT off by default?**  
> `rawpicker` keeps both **`Camera Matching DCP` and `3D LUT` disabled by default** (and does not bundle third-party `.dcp` or `.cube` files), because neither is required for fast culling—you can browse, check focus, and evaluate exposure and white balance right out of the box. If you want to reproduce Lightroom colors or preview custom underwater/creative 3D LUTs, simply import them in-app (importing enables them automatically, and you can toggle either anytime from the top bar or the top-right `···` menu).

No command line required—import and switch profiles directly inside the app:

![Color Profiles (DCP) Manager](docs/images/dcp-import-modal.png)

1. **Open the DCP Profile Manager**: Before profiles are imported, the top bar displays **`DCP: Import...`**—click it to open `Color Profiles (DCP)` (you can also reopen it anytime from **`··· → Manage DCP Profiles...`**).
2. **Import `.dcp` profiles for your setup** (hot-reloads live without restarting, and never modifies original Adobe folders):
   - **Already have Lightroom / Adobe Camera Raw**: `rawpicker` auto-detects your local Adobe profile folder—just click **`Import from Adobe`** (optionally check `Supported brands only` to keep things lean).
   - **No Lightroom on your travel laptop**: Click **`Download Adobe DNG Converter`** right inside the dialog (free from Adobe, no Creative Cloud subscription required), then click `Re-scan` → `Import from Adobe`. You can uninstall DNG Converter afterward.
   - **Custom or third-party `.dcp` profiles** (such as ColorChecker or custom underwater profiles): Click **`Import from Folder...`** or **`Import .dcp Files...`** to load them directly.

![Switching Camera DCP Profiles from Top Bar](docs/images/dcp-profile-picker.png)

3. **Switch camera DCP profiles live while culling**: Once imported, the **`DCP`** dropdown automatically matches the camera profile recorded in each RAW file's EXIF (Nikon Picture Control / Sony Creative Style / Canon Picture Style / Olympus & OM System Picture Mode) and shows the active matched profile name right in the top bar (e.g., `DCP: Standard`, `DCP: FL`, `DCP: Natural`), with `Off`, `Match Camera EXIF`, and per-camera manual overrides.

![Importing and switching .cube 3D LUTs from Top Bar](docs/images/lut-picker.png)

4. **Stack creative sRGB `.cube` LUTs or apply camera `[RAW]` LUTs**: Click **`LUT: Off`** → **`Import .cube LUT...`** in the top bar (or drop files via **`Open LUT Folder...`** and click **`Rescan LUTs`**) to load any standard 3D `.cube` LUT (all camera brands, stacking after DCP or Linear Matrix and reflected identically in `Export JPG`) or camera-calibrated `[RAW]` `.cube` LUT (e.g., Nikon Z8 `NX_Studio.cube`, safely bypassed when viewing photos from another camera). LUTs start off with no vague `Auto` mode, and your selection is remembered across restarts.
   - **What happens when both `DCP` and `LUT` are selected?**
     - **DCP + Creative sRGB LUT (`profiles/luts/*.cube`) → Two-stage stacking**: Stage 1 applies the camera DCP color matrices and tone curve into sRGB, and Stage 2 applies the 3D LUT on top (identical in live viewport and `Export JPG`). Both **`DCP:`** and **`LUT:`** stay active in the top bar and can be switched independently.

       ![Stacking Camera Matching DCP with a standard sRGB 3D LUT](docs/images/dcp-lut-stack.png)

     - **DCP + Camera-calibrated `[RAW]` LUT (`profiles/luts/<Vendor>/<Model>/*.cube`) → `[RAW]` LUT takes over and bypasses DCP**: Because a `[RAW]` LUT maps white-balanced camera sensor RGB directly to sRGB, Stage 1 DCP is temporarily bypassed (**`DCP:`** dims in the top bar with a hover explanation while keeping your DCP toggle intact). Switching to another camera body automatically bypasses the `[RAW]` LUT so your DCP takes over seamlessly, and selecting any DCP profile while a `[RAW]` LUT is active automatically switches `LUT` to `Off` so your DCP takes effect immediately.

       ![Camera-calibrated RAW LUT active while DCP is temporarily bypassed](docs/images/dcp-lut-raw-bypass.png)

---

### Nikon Z8 / Z9: Auto-Fix Shadow Color Casts (Black-Level Issue)

![Nikon Z8 Black Level Fix](docs/images/nikon-bl-fix.png)

- **What is the Z8 / Z9 "black-level" issue?**
  At certain ISOs, Nikon Z8 and Z9 RAW files can show a subtle `-1` offset in the shadow black-level baseline across individual RGB pixels. You won't notice it in bright scenes, but in **blackwater, night dives, or dark-background shots**, lifting shadows or denoising in Lightroom can expose **unnatural green/magenta shadow casts, tonal banding, or blotchy shadow noise**.
- **How `rawpicker` handles it automatically**:
  - Automatically flags affected files in Grid View with an amber `Z8 BL` badge—no hunting through frames by eye.
  - Applies live repair while viewing, and exports **bit-exact, losslessly repaired `.NEF` files** (single, batch, or automatically during `Move Picked`) while leaving originals untouched and preserving 100% of original EXIF, Picture Control, and previews.

---

### Dive-Trip Cloud Backup (Google Drive)

Once you're back on resort or boat Wi-Fi, open `··· → Backup to Google Drive...` to back up either the full folder or just your keepers to your personal Google Drive:

- Automatically organizes files by EXIF capture date (`<backup folder>/<year>/<YYYY-MM-DD>/<file>`).
- Built-in SHA-256 deduplication and post-upload verification so interrupted uploads safely resume without duplicates.
- Uses least-privilege `drive.file` access and never writes to your local photo folders.

---

## Performance Benchmarks

`rawpicker` keeps culling responsive through four architectural choices rather than relying on low-res previews alone:

- **Header-Only Grid Scanning**: Opening a folder skips catalog creation and full RAW decoding, reading only embedded previews and EXIF metadata from file headers.
- **Custom Pure-Rust RAW Decoders**: Dedicated lossless and tiled decoders for Nikon, Sony, Canon, and OM SYSTEM cut decode time by roughly 20%–37% compared to the generic `rawler` path (with multi-core Rayon tile decoding on Sony `.ARW`).
- **Direction-Adaptive Prefetch & Tiered Caching**: Background workers prefetch adjacent frames (`+1` / `+2` / `-1`) into a Tier 1 GPU VRAM slot ring and Tier 2 CPU LRU cache, so stepping through prefetched bursts renders directly from VRAM without re-decoding.
- **Zero-Readback GPU Pipeline & Lazy Heatmaps**: 16-bit Bayer data uploads once to build `Rgba16Float` mipmaps; zoom, pan, and `Tone` sliders run entirely in GPU shaders, while the sharpness heatmap computes on demand only when `[H]` is enabled.

### Measured Timings

Test machine: Windows (x86_64), AMD Ryzen 7 3700X (8C/16T), NVIDIA GeForce RTX 2070 SUPER (Vulkan), local drive (warm OS page cache). Header extraction, RAW decode, and GPU upload/mipmap are medians of 5 runs; GPU focus heatmap is the median of 3 runs.

| Camera & Test File | Resolution / Size | Header Thumb + EXIF | `rawpicker` Decode<br>(vs. `rawler`) | GPU Upload + Mipmap | GPU Sharpness Heatmap<br>(on `[H]` only) |
| --- | --- | ---: | ---: | ---: | ---: |
| **Sony A7R V** (`DSC09047.ARW`) | 61.2 MP / 61.5 MB | 0.09 ms | 44.9 ms (`53.9 ms`, 1.20×) | 24.3 ms | 42.0 ms |
| **Sony A7S III** (`DSC01381.ARW`) | 12.2 MP / 12.8 MB | 0.07 ms | 13.2 ms (`12.1 ms`, 0.91×*) | 6.6 ms | 11.3 ms |
| **Nikon Z 8** (`_UMA1196` / `_BWD1286.NEF`) | 45.7 MP / 51–53 MB | 0.07 ms | 180–187 ms (`280–298 ms`, 1.56–1.59×) | 18.7–19.1 ms | 32.3–35.5 ms |
| **Canon EOS 5D IV** (`5F1A6868.CR2`) | 31.3 MP / 35.7 MB | 0.07 ms | 152.0 ms (`228.3 ms`, 1.50×) | 14.0 ms | 24.5 ms |
| **Nikon D300S** (`DSC_3485` / `DSC_3504.NEF`) | 12.5 MP / 8.9–9.3 MB | 0.26–0.29 ms | 44.2–44.8 ms (`68.5–69.1 ms`, 1.54–1.55×) | 5.5–5.6 ms | 10.0–11.0 ms |

> **Methodology & Caveats**:
> - `*` `rawpicker` decode timings include full EXIF/MakerNote AF-box parsing, color matrix setup, and black-level prep, whereas the `rawler` baseline measures pixel decoding only—accounting for the ~1 ms difference on the 12.2 MP file.
> - **Cold Reads & Card Readers**: Numbers above reflect a warm local-drive cache. Cold reads off slower SD card readers or external drives remain bounded by storage I/O.
> - **Outrunning Prefetch**: Rapidly tapping arrow keys beyond the prefetch window (`+1` / `+2` / `-1`) on 45 MP single-strip lossless RAWs (such as Z8 NEF) still incurs ~180–200 ms of decode wait.
> - **Hardware & Format Limits**: Without a hardware GPU (falling back to software rasterizers), GPU rendering and heatmap times increase substantially. Nikon `HE`/`HE*` and Canon `C-RAW` bypass the custom fast decoders and fall back to the built-in decoder or embedded JPEG preview.
> - **No Cross-App Benchmark Claims**: The table compares `rawpicker`'s custom decoders against `rawler`'s default path only—it does not claim measured speedups over Lightroom, Photo Mechanic, or FastRawViewer.

---

## Is My Camera Supported?

`rawpicker` scans and opens `.NEF`, `.ARW`, `.CR2`, `.CR3`, and `.ORF` files. Most lossless and compressed RAWs render directly through the fast GPU pipeline; other supported models decode seamlessly via the built-in fallback engine; unsupported compression formats fall back cleanly to the embedded JPEG preview so you can keep browsing and culling without interruption.

| Brand & Format | Representative Models | Culling Experience & Native Support | Known Limitations & Fallback |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z Mirrorless**: `Z 8`, `Z 9`, `Z 6_2`, `Zf`, `Zfc`, `Z30`, `Z50`, `ZR`, etc.<br>**DSLR**: `D850`, `D750`, `D500`, `Df`, `D7000`–`D7500`, `D3`/`D700`/`D300`, etc. | Fast 12/14-bit lossless & lossy decode, native Z/DSLR AF boxes & focus state, automatic `.dcp` via `Picture Control`, NX Studio `[RAW]` `.cube` LUT support, Z8/Z9 shadow black-level detection & lossless repair, built-in macro specs (`Z MC 50`/`105`, etc.) | High-Efficiency RAW (`HE` / `HE*`) bypasses the fast decoder and uses the fallback engine or embedded JPEG preview |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**: `ILCE-7RM5`, `7SM3`, `7M4`, `6xxx`, `ZV-*`, `FX3`, `FX30`, `NEX-*`, etc.<br>**DSLR / SLT**: `SLT-*`, `DSLR-*` | Fast lossless tiled, uncompressed 16-bit & ARW2 decode; exact AF box & effective aperture; automatic `.dcp` via `CreativeStyle`; built-in `FE 90mm`/`50mm` macro specs | Legacy `DSC-R1` uses the built-in fallback decoder instead of the fast uncompressed path |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M Mirrorless**: `R1`, `R3`, `R5`, `R6`, `R7`, `R8`, `R10`, `R50`, `R100`, `RP`, `R`, `M*`<br>**EOS DSLR**: `1D X`, `5D`, `6D`, `7D`, `70D`–`90D`, Rebel / Kiss, etc. | Fast CR2 & CR3 lossless decode, merged multi-point AF box, automatic `.dcp` via `PictureStyle`, built-in `RF 100mm`/`EF 100mm` macro specs | `C-RAW` (lossy) bypasses the fast decoder and uses the fallback engine or embedded JPEG preview |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT Mirrorless**: `OM-1`, `OM-5`, `E-M1*`, `E-M5*`, `E-P*`, `PEN-F`, etc.<br>**Four Thirds DSLR**: `E-1`, `E-3`, `E-5`, `E-30`, `E-300` | Fast 12/14-bit lossless & 12-bit Packed decode, native AF target, automatic `.dcp` via `Picture Mode`, macro effective-aperture estimation, built-in `M.Zuiko 90mm`/`60mm`/`30mm` macro specs | Non-2×2 Bayer or unsupported formats safely fall back to embedded JPEG preview |

---

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `P` or `S` | Mark as **Pick** (press again to clear) |
| `X` | Mark as **Reject** (press again to clear) |
| `U` | Clear mark (Unmarked) |
| `G` / `Enter` | Switch between Grid View and Detail View |
| `←` / `→` (or `A` / `D`) | Previous / next photo |
| `Space` or `Z` | Toggle Fit vs. `100%` centered on the AF box |
| `H` | Toggle focus sharpness heatmap |
| `F` | Toggle native AF reticle / `MF` badge |
| `C` | Toggle RAW highlight & shadow clipping warning |
| `R` | Toggle between live GPU RAW and embedded JPEG |
| `0` / Scroll / Pinch | Reset to Fit / smooth zoom (snaps at `100%`) |

<details>
<summary>Full keyboard shortcuts (zoom steps & grid navigation)</summary>

- **Grid View**: `←` / `→` / `↑` / `↓` move grid selection; `Enter` opens Detail View.
- **Detail View Zoom Presets**: `Ctrl`/`Cmd` + `+`/`=` zoom in one step, `Ctrl`/`Cmd` + `-` zoom out one step (`6.25%`–`400%`); scroll wheel / trackpad pinch zooms smoothly with a `100% ±3%` snap band.

</details>

---

## Download & Install

Download prebuilt binaries from **[GitHub Releases (Latest)](https://github.com/jyuny1/rawpicker/releases/latest)**—ready to run out of the box:

- **Windows (64-bit)**: Download and extract `rawpicker-win-x86_64-vX.Y.Z.zip`, then run `rawpicker.exe`. Requires a GPU driver with Vulkan or DirectX 12 support.
- **macOS**: For Apple Silicon (M1–M4 / arm64), download the smaller `rawpicker-macos-apple-silicon-vX.Y.Z.dmg` (recommended); for Intel Macs or Universal compatibility, download `rawpicker-macos-universal-vX.Y.Z.dmg` (Apple Silicon & Intel Universal). Open the `.dmg` and drag `rawpicker.app` to Applications.
  - **First-launch note**: If macOS Gatekeeper prompts on first launch, allow it in **System Settings → Privacy & Security → Open Anyway**, or run `xattr -cr /Applications/rawpicker.app`. Do not modify files inside `rawpicker.app` (doing so breaks the code signature).
- **Linux**: Build from source via the developer section below.

---

## Advanced Setup & Developer Info

<details>
<summary>Color Profiles & 3D LUTs: Import Adobe `.dcp`, Standard sRGB `.cube` & Nikon NX Studio RAW LUTs</summary>

### Import Adobe `.dcp` Camera Profiles
- **In-App Import (Recommended)**: Click `DCP: Import...` or `··· → Manage DCP Profiles...` to automatically detect local Adobe Camera Raw / Adobe DNG Converter folders (or pick custom `.dcp` files/folders) with live hot-reload.
- **CLI Import**:
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
See [`docs/dcp-library.md`](docs/dcp-library.md) for library layout and `RAWPICKER_PROFILES` details.

### Import & Create `.cube` 3D LUTs (Standard sRGB LUTs & Camera-Calibrated RAW LUTs)
- **Standard sRGB Creative `.cube` LUTs (all camera brands, off by default)**: Click **`LUT: Off` → `Import .cube LUT...`** in the top bar to import any standard 3D `.cube` file (saved to `<profiles>/luts/`, or use `Open LUT Folder...` + `Rescan LUTs`). Standard LUTs stack in a two-stage pipeline (`DCP or Linear Matrix → sRGB 3D LUT`), are honored identically in live preview and `Export JPG`, and are remembered across restarts.
- **Camera-Calibrated `[RAW]` `.cube` LUTs (e.g., Nikon NX Studio Picture Controls)**: Use `clut_tool` to capture a camera-specific `.cube` 3D LUT (`LUT_3D_SIZE 33`, `35,937` patches, `shaper_gamma=2.2`, `wb_applied_cam_rgb`):
1. Generate a HALD CLUT `.NEF` from a template NEF:
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. Open `<hald.NEF>` in Nikon NX Studio, apply your Picture Control, and export as an uncompressed 8-bit or 16-bit RGB `.tif`.
3. Extract the `.cube` file (pass `--camera-model` to tag the camera model):
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>] [--camera-model "Nikon Z 8"]
   ```
4. Import via **`LUT` → `Import .cube LUT...`** (stored under `<profiles>/luts/<Vendor>/<Model>/<name>.cube`), then pick `<name> [RAW]` from the `LUT` menu. Your selection persists across restarts and is automatically bypassed when viewing photos from a different camera model.

</details>

<details>
<summary>Google Drive Personal OAuth Setup & Local Storage Paths</summary>

### Google Drive OAuth Setup
1. Create a project in Google Cloud Console and enable the **Google Drive API**.
2. Create an OAuth client of type **Desktop app** and download its JSON file.
3. In the backup dialog, click `Import Client JSON...`, then `Sign in with Google` to authenticate via your default browser and a `127.0.0.1` loopback redirect.
4. Uses least-privilege `drive.file` scope (only files uploaded by `rawpicker` are visible to SHA-256 deduplication).

### Local Data Directories (Never Writes Inside Photo Folders)
- **Triage store**:
  - Windows: `%LOCALAPPDATA%\rawpicker\triage\`
  - macOS: `~/Library/Application Support/rawpicker/triage/` (honors `XDG_DATA_HOME` if set)
  - Linux: `$XDG_DATA_HOME/rawpicker/triage/` or `~/.local/share/rawpicker/triage/`
- **Google Drive token & hash cache** (`0o600` token permissions on Unix):
  - Windows: `%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS: `~/Library/Application Support/rawpicker/gdrive/`
  - Linux: `$XDG_DATA_HOME/rawpicker/gdrive/` or `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>For Developers: Pure-Rust Architecture, CLI Tools & Building from Source</summary>

### Pure-Rust Fast Decoders & GPU Pipeline
- **Decoders (`src/decode/`)**: Custom `fast_nef.rs` (12/14-bit lossless single/contiguous multi-strip & lossy), `fast_arw.rs` (512×512 Rayon parallel tiled LJPEG, 16-bit uncompressed, ARW2), `fast_cr2.rs` (64-bit SWAR unstuffing LJPEG), `fast_cr3.rs` (zero-copy ISOBMFF + 64-bit Rice parallel CRX), and `fast_orf.rs` (12/14-bit lossless & 12-bit Packed MSB32), with `rawler 0.8` fallback.
- **GPU Rendering Pipeline (`src/gpu_raw/`)**: Pure Rust + `wgpu` shared-device zero-readback pipeline with Tier 1 VRAM Slot Ring (16-bit Bayer + `Rgba16Float` mipmaps `L1..L5`), Tier 2 CPU decoded-RAW LRU with direction-adaptive prefetch, on-demand 1:1 5×5 MHC ROI demosaic, `Order::G` linear Bayer GPU focus heatmap (`src/focus_gpu.rs`), and CIE 1960 UCS (Robertson) WB math (`src/wb.rs`).
- **Metadata (`src/meta/`)**: Pure-Rust TIFF/EXIF/ISOBMFF/MakerNote parsers (Nikon `AFInfo2` + Multi-CAM 3500DX/FX 51-point grids, Sony `0x2027`/`0x2037`/`0x202A` & `FNumber2`/`FocusPosition2`, Canon `AFInfo2`/`AFInfo3`, Olympus sub-IFDs & `FocalPlaneDiagonal`).

### Binaries

| Binary | Source | Purpose |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | Native `eframe`/`egui` + `wgpu` RAW viewer & culling GUI (default binary, optional `[folder_or_raw_path]`) |
| `focus_map` | `src/bin/focus_map.rs` | Batch CLI focus analyzer (`--manifest`, `--order L\|G`, `--gpu`, `--no-bl-fix`, etc.) |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` generator (`generate`) & `.cube` extractor (`extract`) |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe Camera Raw `.dcp` importer & `index.tsv` builder |

### Building from Source (Windows / macOS / Linux)

Requires the Rust toolchain (`cargo` / `rustc`) and a `wgpu`-compatible GPU driver (Vulkan / DX12 / Metal):

```bash
cargo build --release --bin rawpicker
```

- Output binary: `target/release/rawpicker` (or `target\release\rawpicker.exe` on Windows).
- Pass `--features mcp` to enable the optional `egui_mcp` inspection interface.
- **WSL2 / Linux cross-compilation to Windows**:
  ```bash
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
  cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker
  ```

</details>

---

## Acknowledgments & References

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO** (MIT): Nikon Z8/Z9 per-CFA-quadrant black-level `-1 LSB` notch detection and repair algorithm.
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)** (MIT): Nikon lossless Huffman codec and NEF TIFF/SubIFD re-encoding architecture.
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)**: Nikon `AFInfo2` visualization and reticle design inspiration.
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)**: Two-key culling workflow and asymmetric prefetch inspiration.
- Built with [`rawler`](https://crates.io/crates/rawler), [`wgpu`](https://crates.io/crates/wgpu), [`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui), [`zune-jpeg`](https://crates.io/crates/zune-jpeg), [`jpeg-encoder`](https://crates.io/crates/jpeg-encoder), [`rayon`](https://crates.io/crates/rayon), [`bytemuck`](https://crates.io/crates/bytemuck), [`pollster`](https://crates.io/crates/pollster), and [`rfd`](https://crates.io/crates/rfd).

---

## License

Licensed under the GNU General Public License v3.0 or later (`GPL-3.0-or-later`). See [`LICENSE`](LICENSE) and [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).
