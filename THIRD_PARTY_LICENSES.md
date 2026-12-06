# Third-Party Licenses & Notices

`rawpicker` is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** — see [`LICENSE`](LICENSE).

This repository and its binary distributions include or statically link third-party components under their respective open-source licenses:

---

## Bundled Fonts (`assets/fonts/`)

### Inter (v4.001)
- **Copyright**: Copyright 2016 The Inter Project Authors
- **License**: SIL Open Font License, Version 1.1 (`OFL-1.1`)
- **Files**: `assets/fonts/Inter-Regular.ttf`, `assets/fonts/Inter-Medium.ttf`, `assets/fonts/Inter-SemiBold.ttf`
- **URL**: https://rsms.me/inter/ / http://scripts.sil.org/OFL

### JetBrains Mono (v2.305)
- **Copyright**: Copyright 2020 The JetBrains Mono Project Authors
- **License**: SIL Open Font License, Version 1.1 (`OFL-1.1`)
- **Files**: `assets/fonts/JetBrainsMono-Regular.ttf`, `assets/fonts/JetBrainsMono-Medium.ttf`
- **URL**: https://github.com/JetBrains/JetBrainsMono / https://openfontlicense.org

---

## Key Rust Crate Dependencies

### `rawler` (0.8.0)
- **License**: GNU Lesser General Public License v2.1 (`LGPL-2.1`)
- **Authors**: Daniel Vogelbacher, Pedro Côrte-Real
- **Repository**: https://github.com/dnglab/dnglab
- **Note**: Under `LGPL-2.1` Section 3, `rawler` is compatible with distribution under `GPL-3.0-or-later` as part of `rawpicker`.

### `jpeg-encoder` (0.6.1)
- **License**: `(MIT OR Apache-2.0) AND IJG`
- **Note**: Includes Independent JPEG Group (`IJG`) derived components; notice preserved per IJG license terms.

### Other Direct Cargo Dependencies
All other direct Cargo dependencies in [`Cargo.toml`](Cargo.toml) (`wgpu`, `eframe`, `egui`, `rayon`, `zune-jpeg`, `bytemuck`, `pollster`, `rfd`, `ureq`, `serde`, `serde_json`, `sha2`, `windows`, `windows-core`, and optional `mcp` feature crates) are licensed under permissive licenses (`MIT`, `Apache-2.0`, `Zlib`, or dual/triple combinations thereof). Run `cargo metadata --format-version 1 --locked` for the complete transitive license inventory.

---

## Referenced Open-Source Algorithms

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO** — MIT License (Nikon Z8/Z9 per-CFA-quadrant `-1 LSB` black-level notch detection and repair algorithm).
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)** — MIT License (Nikon lossless Huffman codec and NEF TIFF/SubIFD re-encoding architecture).
