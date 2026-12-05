---
name: Obsidian Studio
colors:
  surface: '#111317'
  surface-dim: '#111317'
  surface-bright: '#37393d'
  surface-container-lowest: '#0c0e11'
  surface-container-low: '#1a1c1f'
  surface-container: '#1e2023'
  surface-container-high: '#282a2d'
  surface-container-highest: '#333538'
  on-surface: '#e2e2e6'
  on-surface-variant: '#bbcabf'
  inverse-surface: '#e2e2e6'
  inverse-on-surface: '#2f3034'
  outline: '#86948a'
  outline-variant: '#3c4a42'
  surface-tint: '#4edea3'
  primary: '#4edea3'
  on-primary: '#003824'
  primary-container: '#10b981'
  on-primary-container: '#00422b'
  inverse-primary: '#006c49'
  secondary: '#4fdbc8'
  on-secondary: '#003731'
  secondary-container: '#04b4a2'
  on-secondary-container: '#003f38'
  tertiary: '#ffb3af'
  on-tertiary: '#650911'
  tertiary-container: '#fc7c78'
  on-tertiary-container: '#711419'
  error: '#ffb4ab'
  on-error: '#690005'
  error-container: '#93000a'
  on-error-container: '#ffdad6'
  primary-fixed: '#6ffbbe'
  primary-fixed-dim: '#4edea3'
  on-primary-fixed: '#002113'
  on-primary-fixed-variant: '#005236'
  secondary-fixed: '#71f8e4'
  secondary-fixed-dim: '#4fdbc8'
  on-secondary-fixed: '#00201c'
  on-secondary-fixed-variant: '#005048'
  tertiary-fixed: '#ffdad7'
  tertiary-fixed-dim: '#ffb3af'
  on-tertiary-fixed: '#410005'
  on-tertiary-fixed-variant: '#842225'
  background: '#111317'
  on-background: '#e2e2e6'
  surface-variant: '#333538'
typography:
  headline-lg:
    fontFamily: Inter
    fontSize: 20px
    fontWeight: '600'
    lineHeight: 28px
    letterSpacing: -0.02em
  headline-md:
    fontFamily: Inter
    fontSize: 16px
    fontWeight: '600'
    lineHeight: 24px
    letterSpacing: -0.015em
  headline-sm:
    fontFamily: Inter
    fontSize: 14px
    fontWeight: '600'
    lineHeight: 20px
    letterSpacing: -0.01em
  body-md:
    fontFamily: Inter
    fontSize: 13px
    fontWeight: '400'
    lineHeight: 18px
  body-sm:
    fontFamily: Inter
    fontSize: 12px
    fontWeight: '400'
    lineHeight: 16px
  label-lg:
    fontFamily: Inter
    fontSize: 12px
    fontWeight: '500'
    lineHeight: 16px
    letterSpacing: 0.01em
  label-md:
    fontFamily: Inter
    fontSize: 11px
    fontWeight: '500'
    lineHeight: 14px
    letterSpacing: 0.02em
  label-sm:
    fontFamily: Inter
    fontSize: 10px
    fontWeight: '600'
    lineHeight: 12px
    letterSpacing: 0.05em
  mono-md:
    fontFamily: JetBrains Mono
    fontSize: 12px
    fontWeight: '500'
    lineHeight: 16px
    letterSpacing: 0em
  mono-sm:
    fontFamily: JetBrains Mono
    fontSize: 11px
    fontWeight: '400'
    lineHeight: 14px
    letterSpacing: 0em
rounded:
  sm: 0.125rem
  DEFAULT: 0.25rem
  md: 0.375rem
  lg: 0.5rem
  xl: 0.75rem
  full: 9999px
spacing:
  gutter: 0.5rem
  margin: 1rem
  space-xs: 0.25rem
  space-sm: 0.5rem
  space-md: 0.75rem
  space-lg: 1rem
  space-xl: 1.5rem
---

# rawpicker Design System — Obsidian Studio

> Canonical UI specification aligned from Google Stitch project `1692724346766791162` (Design System `dfe32900cb654e35acbfae1a4e7160e3` + 14 canonical desktop screens).
> Where the raw Stitch `designMd` prose differed from the YAML tokens and generated screens (legacy hex codes and left-side filmstrip), this document resolves all conflicts in favor of the **YAML tokens and the 14 canonical Stitch screens**.

## 1. Brand & Style

**Obsidian Studio** is designed for **rawpicker**, a desktop-native darkroom RAW culling and optical inspection workstation for underwater, macro, and wildlife photographers.

- **Emotional goal:** Calm, optical precision. The chrome recedes behind the photograph so subtle focus, diffraction, and exposure judgments remain unpolluted.
- **Visual grammar:** High-density minimalism built from tonal surface layers, crisp `1px` structural hairlines, tabular monospaced readouts, and surgical semantic accents.

## 2. Color System

### Surface & Neutral Hierarchy

| Token | Hex | `egui::Color32` | Usage |
| :--- | :--- | :--- | :--- |
| `surface-container-lowest` | `#0c0e11` | `from_rgb(12, 14, 17)` | Image viewport canvas, input wells, segmented pill tracks, metric sub-tiles |
| `surface` / `background` | `#111317` | `from_rgb(17, 19, 23)` | Root app background, bottom status bar (`border-top: #262930`) |
| `surface-container-low` | `#1a1c1f` | `from_rgb(26, 28, 31)` | Filmstrip bar, Grid sub-toolbar, Inspector cards, Modal body |
| `surface-container` | `#1e2023` | `from_rgb(30, 32, 35)` | TopNavBar, Right Inspector panel, Modal header/footer, inactive buttons |
| `surface-container-high` | `#282a2d` | `from_rgb(40, 42, 45)` | Active segmented tabs, hover surfaces, badge pills |
| `surface-container-highest` | `#333538` | `from_rgb(51, 53, 56)` | Progress bar tracks, optics gauge background |
| `outline-variant` | `#3c4a42` | `from_rgb(60, 74, 66)` | Primary `1px` structural hairlines, card borders, slider tracks |
| `outline` | `#86948a` | `from_rgb(134, 148, 138)` | Hover borders, muted icons, axis tick labels, separators (`·`) |
| `on-surface-variant` | `#bbcabf` | `from_rgb(187, 202, 191)` | Secondary labels, inactive nav items, EXIF captions |
| `on-surface` | `#e2e2e6` | `from_rgb(226, 226, 230)` | Primary text, filenames, active readouts, slider thumbs |

### Semantic & Vendor Accents

| Role | Token / Hex | `egui::Color32` | Usage |
| :--- | :--- | :--- | :--- |
| Primary Accent | `primary` `#4edea3` | `from_rgb(78, 222, 163)` | Active tab text, active filmstrip ring (`2px`), Sharpness `%`, optimal optics dot |
| Primary Action | `primary-container` `#10b981` | `from_rgb(16, 185, 129)` | Solid CTA fill (`on-primary: #003824`), Picked dot, Sharp badge, Sony/AF-S/Nikon 3D-Tracking (`Focus`) boxes |
| Reject / OOF | `tertiary-container` `#fc7c78` / `#ef4444` | `from_rgb(252, 124, 120)` / `from_rgb(239, 68, 68)` | Rejected dot, OOF badge (`0–54%`), Nikon AF-C & non-Focus 3D-Tracking boxes, diffraction red zone |
| Warning / BL Fix | Amber `#f59e0b` (tint `#451a03`) | `from_rgb(245, 158, 11)` | Soft sharpness (`55–79%`), Olympus M4/3 diffraction warning, Nikon Z8/Z9 Black Level Fix card |
| Canon AF | Blue `#3b82f6` | `from_rgb(59, 130, 246)` | Canon Servo AF / Tracking boxes and Inspector AF pill |
| Olympus AF | Cyan `#06b6d4` | `from_rgb(6, 182, 212)` | Olympus C-AF / C-AF+TR boxes and Inspector AF pill |

## 3. Typography & Iconography

- **UI Sans:** `Inter` (`400`, `500`, `600`, `700`) — navigation, section titles, buttons, captions.
- **Telemetry Mono:** `JetBrains Mono` (`400`, `500`, `600`) — filenames, EXIF strings, sharpness `%`, aperture ticks, slider readouts, file size estimates, `<kbd>` hints. Enforce tabular numerals to prevent jitter during slider scrubbing.
- **Type Scale:**
  - `headline-lg`: `20px / 28px` (600) — Single View filename (`text-xl`)
  - `headline-md`: `16px / 24px` (600) — Brand wordmark, Modal titles
  - `headline-sm`: `14px / 20px` (600) — Card headers (`Optics Performance`, `Tone`)
  - `body-md`: `13px / 18px` (400) — Default UI text
  - `body-sm`: `12px / 16px` (400) — Modal checkboxes, descriptions
  - `label-lg`: `12px / 16px` (500) — TopNavBar controls, primary buttons
  - `label-md`: `11px / 14px` (500) — Filter tabs, modal field labels, secondary buttons
  - `label-sm`: `10px / 12px` (600, `+0.05em`) — Micro-badges, pills, status indicators
  - `mono-md`: `12px / 16px` (500) — EXIF line, zoom `%`, folder name, metric values (`16px` for 3-tile metrics)
  - `mono-sm`: `11px / 14px` (400) — Slider readouts, tick labels, `<kbd>`, filmstrip captions (`10px`)
- **Icons:** `Material Symbols Outlined` (`14px–18px` optical size). Required glyph set: `folder_open`, `download`, `crop_free`, `gradient`, `fit_screen`, `expand_more`, `more_horiz`, `auto_awesome`, `sort`, `center_focus_strong`, `check`, `close`, `info`, `grid_view`, `zoom_in`.

## 4. Application Chrome & Layout

Desktop-first (`min 1280×720`, scales to 4K/5K). Three-band vertical shell:

### 4.1 TopNavBar (`h: 44px`, `bg: #1e2023`, `border-b: 1px #3c4a42`)
Single non-wrapping horizontal bar divided into three zones (`px: 16px`), with all interactive controls (buttons, segmented pill, toggles, and combo boxes) unified to exact `28px` outer height and vertically centered (`y: 8px..36px`):
1. **Left:** Brand `rawpicker` (`16px` semibold) + divider + standalone `Open` button (`folder_open` icon + `Open`; solid `#10b981` CTA when no folder is loaded, `studio_toggle_pill` when loaded; opens the native RAW folder/file dialog that displays RAW photos and allows clicking **Open** directly to load the whole folder or picking a specific RAW file) + folder status (`No folder loaded`, or `folder name` (`mono-md`, full path tooltip) + `N RAWs` readout + `Thumbs: i/N`).
2. **Center:** Horizontally centered recessed segmented pill (`bg: #0c0e11`, `border: 1px #3c4a42`, `rounded: 7px`, `h: 28px`, clamped with `12px` clearance between Left and Right zones): `Grid | Detail`. Active segment uses `bg: #282a2d`, `text: #4edea3`, semibold.
3. **Right:** `Color: sRGB ▾`, `Profile: Auto ▾`, `Heatmap` toggle, `AF Box` toggle (active: `border: #10b981` or `#4edea3/40`, `bg: #4edea3/10`, `text: #4edea3`), Zoom (`Fit` / `Fit (13%)` / `100%`), `Export JPG` button (icon `download`, primary accent), and `more_horiz` overflow button (`RAW | JPEG` and pipeline toggles live in the overflow popover).

### 4.2 Bottom Status Bar (`h: 36px`, `bg: #111317`, `border-t: 1px #262930`, `px: 20px`)
- **Left (`12px`):** `24 RAW files loaded (1.42 GB) · 6 Picked · 3 Rejected · 15 Unmarked · 2 Z8 BL Fixed` (Picked in `#4edea3`, Rejected in `#fc7c78`, BL Fixed in `#f59e0b` when present).
- **Right (`11px` mono):** `[P] Pick`, `[X] Reject`, `[U] Clear`, `[G] Grid View` (or `[Enter] Single View` in Grid).

## 5. Screen Specifications

### 5.1 Grid View (4-Vendor Grid)
- **Sub-toolbar (`bg: #1a1c1f`, `border-b: 1px #3c4a42`, `px: 16px`, `py: 8px`):**
  - Left: Triage filter tabs — `All (N)`, `Picked (N)` (green dot), `Rejected (N)` (coral dot), `Unmarked (N)`, plus conditional `BL Issue (N)` when present.
  - Right: `Sort: Capture Time ▾` (`Capture Time` / `Filename`) and conditional `Export Fixed NEF (N)` button when BL issues are present.
- **Photo Card (`bg: #1a1c1f`, `border: 1px #3c4a42`, `rounded: 8px`):**
  - **Thumbnail:** `3:2` aspect ratio (`object-cover` / cropped fill) on `#0c0e11` with optional `Picked`/`Rejected` triage badge, `BL Issue` / `✓ BL Fixed` / `MF` pills (focus sharpness is intentionally hidden on Grid cards).
  - **Hover Triage Actions:** Pick (`check`) and Reject (`close`) circular/rounded icon buttons revealed on card hover.
  - **Footer:** Monospace filename (`on-surface`) + compact EXIF line (`f/11 · 1/250s · ISO 64`, `on-surface-variant`). Active/selected card uses `2px` `#4edea3` border.

### 5.2 Single View + Bottom Filmstrip
- **Main Split:** Left Canvas + Filmstrip (`70%` width) | Right Inspector (`30%` width, `min-width: 350px`, `border-l: 1px #3c4a42`).
- **Viewport (`bg: #0c0e11`):** Centered RAW/JPEG canvas with `1px` `#3c4a42/60` frame, `rounded: 8px`, and toggleable vendor AF reticle overlay.
- **Bottom Filmstrip (`h: 96px`, `bg: #1a1c1f`, `border-t: 1px #3c4a42`, `px: 12px`, `py: 8px`, `gap: 10px`):**
  - Horizontal scroll of `112px`-wide (`w-28`) full-height cards (`rounded: 4px`, `object-cover`).
  - Active card: `2px solid #4edea3`; inactive: `1px solid #3c4a42` (hover `#86948a`).
  - Bottom overlay gradient (`rgba(0,0,0,0.85)` → transparent) carrying full-width `10px` mono filename (left) and top-left triage dot when marked (focus sharpness `%` is not shown on Filmstrip cards).

### 5.3 Right Inspector Panel (`bg: #1e2023`, `p: 16px`, `gap: 12px`)
Cards use `bg: #1a1c1f`, `border: 1px #3c4a42`, `rounded: 12px`, `p: 12px`, `gap: 8px`.
1. **Identity Header (no card):** Vertical header stack (`4px` gap between the 3 header lines). Row 1 has `18px` Inter semibold filename (single-line truncated, never colliding with the pill) + right-aligned `22px`-tall rounded-full (`11px` radius) AF/status pill (`11px` Inter medium + `12px` `info` icon). Neutral pill uses `bg-surface-container-high` (`#282a2d`) with `1px` `#3c4a42` border; semantic tints match Manual (amber) or vendor AF color (Canon `#3b82f6`, Olympus `#06b6d4`).
2. **EXIF Readout Lines (no card):** Two-line `11px` JetBrains Mono (`on-surface-variant`, single-line truncated, `4px` vertical gap) followed by conditional status pills and a bottom `1px` `#3c4a42/60` divider:
   - **Line 1 (Camera & Lens):** `Camera · Lens` (e.g. `EOS R5 · RF 100mm f/2.8L Macro IS USM`; falls back to focal length when lens model is absent), with hover tooltip showing untruncated camera, lens, and focal length.
   - **Line 2 (Pitch & Exposure):** `Pixel Pitch (µm) · Aperture · Shutter · ISO` (e.g. `4.39 µm · f/8.0 · 1/200s · ISO 100`).
3. **Card 1 — Optics Performance:**
   - **Row 1 (Header):** `Optics Performance` title + right-aligned `Wet` diopter selector (`None`, `+5D`, `+10D`, `+15D`, `+20D`).
   - **Row 2 (Readout):** `Effective Aperture` (or `Nominal Aperture` when `NominalOnly`) + right-aligned `f/{eff}` (`12.5px` `mono-md`, 3-zone semantic color when `body_thresholds` is present, `on-surface` otherwise) + muted `(est)` / `(nom)` source tag when applicable.
   - **Row 3 (Gauge — hidden when `body_thresholds` is `None`):** Body-diffraction-centered open-ended 3-zone log gauge over `[0.25..4.00] × onset_n_eff` (`h: 7px` track, `rounded: 4px`, `bg: #333538`; emerald `Clear` `[0..50%]` `<= onset_n_eff`, amber `Softening` `[50..75%]` `onset..soft_n_eff`, coral red `Soft` `[75..100%]` `> soft_n_eff`; `1px × 3px` boundary ticks at `onset_n_eff` and `soft_n_eff`; `12px` circular dot with `2px` `#0c0e11` stroke clamped by `7.0px` inset so its `14px` outer diameter stays inside the track).
   - **Row 4 (Ticks — hidden when `body_thresholds` is `None`):** 4 aligned `10px` mono ticks (`Clear` left, `f/{onset_n_eff}` at exact 50%, `f/{soft_n_eff}` at exact 75%, `Soft` right).
   - **Hover Tooltip (Rows 2–4):** Aligned multi-line readout (Nominal/Effective aperture + source tag, Airy disk `µm`/`px`, 3-zone `100% zones` thresholds, numeric `Diffraction limits: 100% ≤ f/{onset} · 4K ≤ f/{4k} · Web ≤ f/{web}` ceilings + out-of-scale note if `< 0.25×onset` or `> 4×onset`, and `4K` / `Phone/Web` output bands).
   - 3-column metric sub-tiles (`bg: #0c0e11`, `border: 1px #3c4a42/60`, `rounded: 8px`, `p: 6px`): `Focus Dist.`, `Magnification`, `Depth of Field` (`—` when unavailable; no inline sub-labels under any tile — extra model/CoC/wet-lens notes and `Flat-port UW (n=1.333)` assumption disclosure live in hover tooltips only).
4. **Conditional Card — Black Level Fix (-1 LSB) (Nikon Z8/Z9, only when BL Fix is triggered):**
   - Amber-themed card (`border: #f59e0b/40`, `bg: rgba(245,158,11,0.06)`, `rounded: 8px`, `p: 12px`).
   - Header: `Black Level Fix (-1 LSB)` + `BL Fixed` amber pill.
   - Detail row: `Black level fix: applied (<N> px, thresholds [...])`.
   - Full-width centered amber button: `↓ Export Fixed NEF` (no trailing ellipsis).
5. **Card 2 — Tone:**
   - Header: `Tone` + `Reset` ghost button (enabled when Exposure, Tone, or per-photo `Temp` override differs from default/As-Shot; clicking resets all Tone values and restores exact As-Shot WB).
   - 7 horizontal rows (`gap: 6px`), each with `64px` label + custom studio slider + `58×20px` right-aligned editable tabular mono numeric input (`bg: #0c0e11`, `1px #3c4a42` idle / `#4edea3` focused; commits on `Enter` or blur, cancels on `Escape`, clamps out-of-range values, and preserves exact As-Shot when blurred unedited):
     - `Temp`: `2000K .. 50000K` perceptual log-Kelvin slider (`50K` drag step, cool-to-warm track `#4ea8de → #8a939e → #e8a848`, subtle As-Shot tick, per-photo state defaulting to exact As-Shot WB; double-click slider or `Reset` restores exact As-Shot WB; preserves As-Shot CIE 1960 `Duv` tint; displays `—` and disables when As-Shot Kelvin is unavailable)
     - `Exposure`: `-5.00 .. +5.00` (step `0.05`, default `+0.00`, accepts optional `EV` suffix)
     - `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks`: `-100 .. +100` (step `1`, default `0`)
   - *Note:* The Right Inspector, Grid cards, and Filmstrip cards do not render Focus Sharpness badges or `Sharpness ≥ 80%` filters; single-photo 14-bit RAW focus analysis feeds the Detail view `Heatmap [H]` overlay. No separate Triage card at the bottom of the Inspector; triage is driven by keyboard shortcuts (`P`/`X`/`U`) and reflected in the Status Bar.

### 5.4 Modals (`Export JPG` & `Export Fixed NEF`)
Centered `480px` dialog (`bg: #1a1c1f`, `border: 1px #3c4a42`, `rounded: 12px`) over a full-viewport `rgba(0, 0, 0, 0.60)` dimmed scrim.
- **Header (`bg: #1e2023`, `px: 20px`, `py: 16px`, `border-b: 1px #3c4a42`):** Title (`headline-md`), mono subtitle (`6 Picked RAWs · FolderName` or `2 Z8 BL-Fixed RAWs · FolderName`), and `28×28` `close` button.
- **Footer (`bg: #1e2023`, `px: 20px`, `py: 14px`, `border-t: 1px #3c4a42`):** Left mono size estimate (`Est. ~48.5 MB · 6 files` / `Est. ~112.4 MB · 2 files`); right `Cancel` secondary button + solid `#10b981` (`text: #003824`) primary action button (`download` icon + `Export N JPGs` / `Export N NEFs`).
- **Export JPG body:** 3-col `Export Scope` (`Picked` / `Selected` / `All`), `Output Destination` + `Browse...` + subfolder/filename hint, 3-col `Color Space` (`sRGB` / `Adobe RGB` / `Display P3`), `JPEG Quality` slider (`1..100`) with badge (`95% · Maximum`), `Resize / Long Edge` dropdown (`Original Size`, `4K (3840px)`, `2048px Web`), and 3 checkboxes (`Include EXIF & GPS metadata`, `Apply Tone adjustments`, `Sharpen for Screen`).
- **Export Fixed NEF body:** `Output Destination` + `Browse...` + subfolder `/NEF_Fixed` & `Append _BLFixed suffix` hint, `Black-Level Fix` status pill (`-1 LSB Applied`), and 3 checkboxes (`Preserve original EXIF, MakerNote & GPS metadata`, `Embed XMP sidecar (Pick/Reject & Tone)`, `Verify checksum after write`).

### 5.5 Backup to Google Drive Dialog (Screen 9 · `274326b7a3324abda54daca5f78b2b8f`)
Centered `560px` modal (`<= 620px` height, zero vertical scroll, `bg: #1a1c1f`, `border: 1px #3c4a42`, `rounded: 12px`) over `rgba(0, 0, 0, 0.62)` scrim, separated into 4 hairline-divided sections:
1. **Account Row:** Emerald status dot + signed-in mono identity + secondary buttons `Import Client JSON...` and `Re-authenticate` (switches to amber warning banner when client JSON is missing or token expired).
2. **Target Folder & Scope:** Single-line root folder input (`bg: #0c0e11`), mono destination preview (`<Root>/<YYYY>/<YYYY-MM-DD>/`), and recessed 3-way scope control (`All in folder` | `Picked only` | `Exclude Rejected`).
3. **Pre-flight SHA-256 Deduplication:** `Scan & Check SHA-256` trigger + compact `2×3` `#0c0e11` metric tiles (`Total Selected`, `Already on Drive (Skipped)`, `New to Upload` in `#4edea3`, `Upload Size`, `Date Folders`, `Fallback Dates`).
4. **Active Upload Progress:** Mono status line (`Uploading <file> (i / N) · pct%`), `8px` `#333538` progress bar with `#10b981` fill, and inline `Cancel` button.

### 5.6 Pixel Peeping & Heatmap Overlay (Screen 10 · `7f0f7be7e0ba4bfdaeced2ef3e5ee200`)
- Activated from Single View via `100%` / `200%` zoom or `Heatmap [H]` toggle (emerald active state in TopNavBar).
- **Mutually exclusive viewport HUD pills** (`rgba(12,14,17,0.86)`, `border: 1px #3c4a42`):
  - Top-left: `100% · 1:1 Pixel Peep · Double-click to Fit` (or `200% · Pan Active`).
  - Bottom-center (when Heatmap ON): `Heatmap Opacity` studio slider (`0.00..1.00`, `#4edea3` thumb) + mono readout + compact `Low → Peak` color legend strip.

### 5.7 TopNavBar Overflow & RAW Pipeline Popover (Screen 11 · `38827c73b6ce475da12ab0347e68abce`)
Anchored `280px` floating popover (`bg: #1e2023`, `border: 1px #3c4a42`, `rounded: 10px`) below `more_horiz`, organized into 3 uppercase-labeled (`10px`) sections:
1. **RAW PIPELINE:** `Camera Matching DCP` toggle + active profile mono caption, `Picture Control LUT` (`Auto (NX)` | `Off`), and `Black Level Fix (-1 LSB)` amber toggle.
2. **INSPECTION:** `RAW Clipping Warning [C]` toggle (highlight red `#ef4444` / crushed-shadow blue `#3b82f6`). When active, a persistent dismissible top-left viewport pill `RAW Clip ON [C]` remains visible after the popover closes.
3. **CLOUD & TOOLS:** `Backup to Google Drive...` entry opening Screen 9.

### 5.8 Empty & Welcome State (Screen 12 · `256191117f764b44a462391b25683618`)
- On launch with no folder loaded, Right Inspector and Bottom Filmstrip are hidden; TopNavBar shows the solid `#10b981` `Open` CTA button beside muted `No folder loaded` status text, with view/export controls disabled.
- Centered `460px` Welcome Card (`bg: #1a1c1f`, `border: 1px #3c4a42`, `rounded: 12px`): emerald emblem, title `rawpicker`, 5 format pills (`.NEF` | `.ARW` | `.CR2` | `.CR3` | `.ORF`), solid `#10b981` `Open RAW Folder...` CTA (native dialog showing `.NEF`/`.ARW`/`.CR2`/`.CR3`/`.ORF` files with native folder navigation + an **Open This Folder** button on Windows to load the current directory directly, or picking a RAW file to open its folder at that file), and mono hint (`Drop a folder here, or run: rawpicker /path/to/raws`).
- **Folder Drag & Drop (Welcome & Grid views):** Dropping a folder (or supported RAW file) onto the Welcome or Grid view loads it directly (disabled in Single/Detail view and while any modal is open). No permanent dashed drag-and-drop frame at rest; while dragging over the window, a non-interactive full-viewport dark scrim (`rgba(0, 0, 0, 0.66)`) with a centered `#1a1c1f` / `2px #4edea3` drop card appears on `Order::Foreground`.

### 5.9 System States, Metrics, Thresholds & Badge Matrix (Screens 13 & 14)
Canonical reference sheets: **Screen 13** (`a7b32ac23a8d4443b6160da81687656e`, System States, Feedback & Overlays) and **Screen 14** (`9d33c5c941d54db48db83b97673745f5`, Metrics, Thresholds & Badge States).

- **Mutually Exclusive Viewport Overlays:** `RAW Clip [C]` (highlight red / shadow blue), `MF` amber badge, multi-point AF grid, and `200% · Pan Active` zoom HUD.
- **Loading, Progress & Error States:** Viewport bottom-left GPU develop spinner (`Developing 14-bit RAW on GPU...`), TopNavBar `Thumbs: i/N`, global dark Toast (`#fc7c78` error / `#4edea3` success), Drive OAuth warning banners (`OAuth client JSON not imported` / `Re-authentication required`), and Grid Filtered Empty State with `Reset Filters` button.
- **Optics `EffectiveApertureSource` & 6-Tier `SharpnessBand` (`src/optics.rs`):**
  - `EffectiveApertureSource` short tags: `NikonExif` / `SonyFNumber2` → `cam` (no suffix in header), `EstimatedFromMagnification` / `EstimatedFromBellowsRatio` → `est` (`(est)`), `NominalOnly` → `nom` (`(nom)`).
  - 6-tier `SharpnessBand`: `Clear`, `Slight softening`, `Starting to soften`, `Soft`, `Obviously soft`, `Severe`.
- **Focus Sharpness & EXIF `FocusResult` (`src/focus.rs`, Detail Heatmap):**
  - Heatmap spectrum & thresholds: 6-tier focus sharpness spectrum (`90+` Sky Blue → `0–29` Red) rendered exclusively in the Detail view `Heatmap [H]` overlay.
  - `RegionState`: `NoTexture` (`no texture`, neutral muted pill), `NotDetected` (`not detected`, dashed neutral pill), `Detected` (numeric value).
  - EXIF `FocusResult` pills: `Focus` (`#4edea3`), `OutOfFocus` (`OOF`, `#fc7c78`), `NotRecorded` (`n/a`, amber), `Unknown` (`?`, amber).
- **RAW Pipeline `raw_state_badge` & DCP Errors:**
  - Status pills: `RAW Ready` (`#4edea3`), `developing...` (amber spinner), `RAW fallback` (amber outline — showing embedded JPEG), `RAW unavailable` (`#fc7c78` outline).
  - Inline truncated error text: `DCP: <err>` (`#fc7c78`, max 26 chars + tooltip).
- **Black Level Fix Card & Grid Indicators:**
  - Inspector card (Nikon Z8/Z9 lossless NEF writer): hidden when `off`, `pending`, or `not needed`; displayed only when BL fix is triggered (`applied (<N> px, thresholds [...])`, amber `#f59e0b`).
  - Grid thumbnail badges: amber `BL Issue` / teal `✓ BL Fixed` / violet `BL` pill (when applied without issue flag) with double-border highlight when selected.
- **Tone Card — JPEG Mode Disabled State:**
  - When `JPEG` view is active, the 7-row Tone card (`Temp` + 6 tone sliders and numeric inputs) renders dimmed/disabled with the inline prompt `Switch to RAW [R] for live Tone adjustments`.

## 6. 4-Vendor AF Box Format Spec (`af_spec.html`)

| Vendor | AF-C | AF-S | Tracking |
| :--- | :--- | :--- | :--- |
| **Sony** (`E-Mount AF`) | `#10b981` — Sharp 90° corner brackets (`2.2px`) + center `+` crosshair (`1.6px`) | `#10b981` — Single solid sharp rectangle (`2px`) | `#10b981` — Outer corner brackets (`2px`) + inner dashed rectangle (`1.5px`, `4 3`) |
| **Canon** (`Dual Pixel CMOS AF`) | `#3b82f6` (`Servo AF`) — Rounded rectangle (`rx=6`, `2px`) + 4 inward mid-edge ticks | `#10b981` (`One-Shot`) — Solid rectangle (`rx=2`, `2px`) | `#3b82f6` — Outer rounded corner brackets (`2px`) + inner rounded rectangle (`rx=3`, `1.6px`) |
| **Nikon** (`Hybrid AF`) | `#ef4444` — Sharp 90° corner brackets (`2.2px`) | `#10b981` — Solid sharp rectangle (`2px`) + center filled dot (`r=2.5`) | `#10b981` (`Focus`) / `#ef4444` (non-Focus) — Single solid sharp rectangle (`2px`) + 4 inward mid-edge ticks (`1.8px`) |
| **Olympus** (`OM SYSTEM Fast AF`) | `#06b6d4` (`C-AF`) — Sharp corner brackets (`2px`) + 4 inward mid-edge ticks (`1.6px`) | `#10b981` (`S-AF`) — Solid sharp rectangle (`2px`) | `#06b6d4` (`C-AF+TR`) — Outer sharp corner brackets (`2px`) + inner solid rectangle (`1.6px`) |

## 7. `egui 0.33` Implementation Mapping

### 7.1 Font & Icon Bundling
- Disable reliance on stock `default_fonts` for primary UI; embed `Inter` (Regular/Medium/SemiBold) and `JetBrains Mono` (Regular/Medium) via `include_bytes!` into `egui::FontDefinitions` (`FontFamily::Proportional` and `FontFamily::Monospace`).
- Bundle a subsetted `Material Symbols Outlined` TTF (containing only the 15 required glyphs) as a named `FontFamily::Name("icons".into())`, or render crisp vector paths via `egui::Painter` for simple icons (`close`, `check`, `expand_more`).

### 7.2 CSS → `egui` Fidelity & Fallback Rules
- **No `backdrop-blur`:** Replace `backdrop-blur-md` / `backdrop-blur-sm` (Grid sharpness badges, Modal scrim) with high-opacity dark fills: `Color32::from_rgba_unmultiplied(12, 14, 17, 218)` for badges and `Color32::from_rgba_unmultiplied(0, 0, 0, 168)` for modal scrims.
- **No multi-layer CSS `box-shadow`:** Use `1px` `outline-variant` (`#3c4a42`) hairlines on docked panels/cards and a single `egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(150) }` on modals/popovers only.
- **Filmstrip bottom gradient:** Draw a vertical 2-stop `egui::Mesh` (transparent → `rgba(0,0,0,217)`) over the bottom `24px` of each filmstrip thumbnail.
- **Modal dialogs:** Replace `egui::Window` with a full-screen `egui::Area` (`Order::Foreground`) painting the dimmed scrim + click-block `Sense::click()`, hosting a centered `480px` `egui::Frame`.

### 7.3 Required Custom-Painted Widgets (`src/ui/widgets.rs`)
1. `studio_segmented_control`: Recessed `#0c0e11` container with `#282a2d` active pill and `#4edea3` text.
2. `studio_slider`: `2px` `#3c4a42` track, `10px` `#e2e2e6` circular thumb with `2px` `#0c0e11` stroke (hover `#4edea3`), double-click to reset to default.
3. `studio_kelvin_slider`: Perceptual log-Kelvin white-balance slider (`2000K..=50000K`, `50K` drag step), `2px` cool-to-warm gradient track (`#4ea8de → #8a939e → #e8a848`), subtle As-Shot tick, `10px` `#e2e2e6` circular thumb with `2px` `#0c0e11` stroke (hover `#4edea3`), double-click to reset to As-Shot Kelvin.
4. `optics_gauge`: Body-diffraction-centered log-scale bar (`[0.25..4.00] × onset_n_eff`), 3-zone diffraction overlays (`Clear` / `Softening` / `Soft`), `1px × 3px` boundary ticks, `7.0px`-inset `12px` dot marker, and `Clear / f/{onset} / f/{soft} / Soft` tick row (omitted when `body_thresholds` is `None`).
5. `af_reticle_overlay`: Painter implementation of all 12 geometries in Section 6.
