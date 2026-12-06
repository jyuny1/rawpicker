# rawpicker

**繁體中文** | [English](README.en.md) | [日本語](README.ja.md)

以純 Rust + `wgpu` 打造的跨平台（Windows / macOS / Linux）原生 RAW 檢視與選片工作台，提供多廠牌自研快速解碼、GPU 零回讀顯影、水下微距光學分析、線性 Bayer 對焦銳利度熱圖、批次 GPU 轉檔 JPG，以及 Nikon Z8 / Z9 黑電平 `-1 LSB` 無損修復。

![rawpicker Detail View](docs/images/detail-view.png)

---

## 支援廠牌、機型與 RAW 格式

`rawpicker_gui` 會掃描並開啟以下 5 種副檔名（`.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF`）。GPU 直接 RAW 顯影採用「純 Rust 快速解碼器 → `rawler 0.8` 備援 → 內嵌 JPEG 降級」三層機制；需為 2×2 Bayer CFA（`cpp == 1`）整數 RAW 才會進入 GPU 顯影，其餘格式會自動安全降級顯示內嵌 JPEG。

| 廠牌 | RAW 格式 | 支援機型範圍 | 純 Rust 快速解碼器（`src/decode/`） | AF 對焦框與中繼資料（`src/meta/`） | 色彩設定檔與專屬功能 |
| --- | --- | --- | --- | --- | --- |
| **Nikon** | `.NEF` | **Z 系列無反**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` 等<br>**DSLR**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3` / `D3S` / `D3X` / `D700`、`D300` / `D300S` 等 | `fast_nef.rs`：<br>• 12/14-bit 無損壓縮（單條帶與連續多條帶，如 `D500`）<br>• 12/14-bit 有損壓縮<br>• 其他變體（如部分壓縮格式）交由 `rawler` 備援或內嵌 JPEG 降級（High-Efficiency `HE`/`HE*` 非 `fast_nef` 支援範圍） | • Z 系列 `AFInfo2 v0400` 精確對焦框與模式（`Single-point`、`Pinpoint`、`Dynamic S/M/L`、`Wide S/L/C1/C2`、`Auto-area`、`3D-tracking`）、合焦狀態（`Focus` / `OOF`）、`MF` 徽章<br>• DSLR `AFInfo2`（`0100`/`0101`）與 Multi-CAM 3500DX（`D300`/`D300S`）/ 3500FX（`D3`/`D3S`/`D3X`/`D700`）51 點參考格網 | • Adobe `.dcp` 自動對應<br>• **NX Studio `.cube` 3D LUT** 依 `PictureControlName` / `PictureControlBase` 自動套用<br>• **Z 8 / Z 9 專屬**：`-1 LSB` 黑電平缺口偵測、即時修復與位元一致無損 `.NEF` 匯出<br>• 內建微距鏡規格：`Z MC 50`、`Z MC 105`、`Micro-NIKKOR 105mm f/2.8G`、`Micro 60mm f/2.8G` |
| **Sony** | `.ARW` | **Alpha / ZV / Cinema / NEX 無反**：`ILCE-*`（如 `ILCE-7RM5`、`ILCE-7SM3`、`ILCE-7M4`、`ILCE-6*`）、`ZV-*`、`ILME-*`（`FX3`、`FX30`）、`NEX-*`<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | `fast_arw.rs`：<br>• 無損分塊 LJPEG（512×512 Rayon 平行解碼）<br>• 16-bit 未壓縮（`DSC-R1` 除外）<br>• ARW2 8-bit 有損壓縮（`compression == 32767`） | • `FocusLocation`（`0x2027`）+ `FocusFrameSize`（`0x2037`）精確對焦框<br>• 舊機型 `Tag 0x202A` PDAF 備援<br>• AF 模式（`Wide`、`Zone`、`Flexible Spot` 等）與 `MF` 徽章<br>• 讀取 `FNumber2` 有效光圈與 `FocusPosition2` 對焦位置 | • Adobe `.dcp` 依 `CreativeStyle`（`0xB020`）自動對應<br>• 內建微距鏡規格：`FE 90mm F2.8 Macro G OSS`、`FE 50mm F2.8 Macro` |
| **Canon** | `.CR2`<br>`.CR3` | **EOS R / EOS M 無反**：`EOS R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`EOS M*`<br>**EOS DSLR**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、`Rebel` / `Kiss`、`100D`–`850D` | • `fast_cr2.rs`：CR2 無損 LJPEG（64-bit SWAR 反填充與垂直條帶融合寫入）<br>• `fast_cr3.rs`：CR3 無損 CRX（零拷貝 ISOBMFF 掃描、64-bit Rice 平行解碼）<br>• 其他變體（如 C-RAW 有損壓縮）交由 `rawler` 備援或內嵌 JPEG 降級 | • 支援 TIFF/EXIF（`.CR2`）與 ISOBMFF UUID Box（`.CR3`）<br>• `CanonAFInfo2` / `AFInfo3`（`0x0026` / `0x003C`）合併多點合焦區域為清晰主對焦框與 `MF` 徽章<br>• 讀取 `ShotInfo` 的 `FocusDistanceUpper` / `Lower` | • Adobe `.dcp` 依 `PictureStyle` 自動對應<br>• 自動推斷全片幅（36.0 mm）與 APS-C（22.3 mm）片幅<br>• 內建微距鏡規格：`RF 100mm`、`EF 100mm` |
| **Olympus /<br>OM SYSTEM** | `.ORF` | **Micro Four Thirds 無反**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` 等<br>**Four Thirds DSLR**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | `fast_orf.rs`：<br>• 12/14-bit 無損壓縮（無分支 `leading_zeros` 解碼）<br>• 12-bit Packed MSB32（Rayon 平行解碼） | • MakerNote 子 IFD（`Equipment`、`CameraSettings`、`FocusInfo`）<br>• AF 對焦點/目標區域解析與 `MF` 徽章<br>• 讀取 `FocalPlaneDiagonal` 精確片幅寬度（17.3 mm MFT）與 `FocusDistance` | • Adobe `.dcp` 色彩庫支援<br>• 依蛇腹倍率公式估算微距有效光圈<br>• 內建微距鏡規格：`M.Zuiko 90mm f/3.5`（2:1）、`60mm f/2.8`、`30mm f/3.5` |

> **註**：`rawler 0.8` 支援範圍內但未列入快速解碼器清單的同副檔名機型，會自動透過 `rawler` 進行解碼並進入相同 GPU 顯影管線；非標準 2×2 Bayer 或未支援壓縮格式則降級顯示內嵌 JPEG。

---

## 功能導覽

### 1. 即時格狀瀏覽、多廠牌選片與整理（Grid View & Move Picked）

![Grid View](docs/images/grid-view.png)

- **只讀檔頭的極速載入**：開啟資料夾（或拖放檔案／資料夾）直接進入虛擬化 Grid View，僅讀取檔案檔頭即可抽出縮圖、EXIF 與 Nikon Z8/Z9 黑電平異常標記（`Z8 BL` 琥珀色外框與篩選分類）。
- **篩選與排序**：工具列提供 `All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue` 快速篩選，以及依拍攝時間（`Capture Time`）或檔名（`Filename`）排序。
- **外部唯讀標記儲存**：兩鍵選片標記（`P`/`S` Pick、`X` Reject、`U` Clear）儲存在系統應用程式資料目錄，**絕不修改或寫入原始相片資料夾**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（若有設定 `XDG_DATA_HOME` 則優先採用）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` 或 `~/.local/share/rawpicker/triage/`

![Move Picked RAWs](docs/images/move-picked.png)

- **整理已選照片（`Move Picked...`）**：一鍵將 `Picked` RAW 移動或複製到 `_Picked_RAWs/` 子資料夾：
  - 支援 **Move**（提供 `Undo Move` 還原）與 **Copy** 兩種模式。
  - 檔名衝突策略：`Skip existing` 或 `Auto-rename (_1)`。
  - 可選擇同步攜帶同檔名 `.xmp`/`.dop` sidecar（含共享主檔名防誤搬保護）與成對 `.jpg`/`.jpeg`。
  - 勾選 Z8/Z9 自動黑電平修復時，會產出修復後的 `{stem}_BLFixed.NEF` 並保留原檔不覆寫。

---

### 2. GPU 直接 RAW 顯影、即時調色與水下微距光學分析（Detail View）

![Detail View](docs/images/detail-view.png)

- **共用裝置零回讀 GPU 顯影管線（`src/gpu_raw/`）**：
  - 採用兩層快取架構：Tier 1 GPU VRAM Slot Ring（壓縮 16-bit Bayer 與 `Rgba16Float` 線性 Mipmap `L1..L5`）＋ Tier 2 CPU 已解碼 RAW LRU 快取與獨立 `DecodePool`。
  - 依翻頁方向自動調整預讀順序（向前 `[+1, +2, -1]`、向後 `[-1, -2, +1]`），快速切圖時以原子旗標中斷過時解碼任務。
  - 放大檢視時即時計算 1:1 5×5 MHC（Malvar-He-Cutler）ROI 去馬賽克並具備空間遲滯，畫面直接繪製至交換鏈，無額外 CPU 回讀成本。
  - 隨時按 `R` 可在 **Direct GPU RAW** 與 **Embedded JPEG** 間切換對照。
- **即時調色與白平衡（`Tone` 卡片）**：
  - **Temp**：基於 CIE 1960 UCS（Robertson）的 `2000K`–`50000K` 感知對數色溫滑桿（單張獨立覆寫）。
  - **Exposure**（`-5.0..+5.0 EV`）、**Contrast**（`-100..+100`）、**Highlights**、**Shadows**、**Whites**、**Blacks** 全部在 VRAM 內即時重算。
  - 所有數值框支援直接鍵入數字、雙擊歸零與一鍵 `Reset`。
- **光學表現與水下微距繞射分析（`Optics Performance`）**：
  - 專為水下（折射率 `n = 1.333`）與微距攝影設計，計算有效光圈（`Effective Aperture`）、對焦距離（`Focus Dist.`）、放大倍率（`Magnification`）與景深（`Depth of Field`）。
  - 提供三段式對數繞射量表與 `100%`（單像素間距）/ `4K` / `Phone/Web` 銳利度區間判定。
  - 內建濕式近攝鏡（`Diopter`：`None`、`+5`、`+10`、`+15`、`+20`）計算切換。

---

### 3. GPU 對焦銳利度熱圖與多廠牌 AF 對焦框（Focus Heatmap）

![Focus Sharpness Heatmap](docs/images/focus-heatmap.png)

- **隨選線性 Bayer 銳利度熱圖（`[H]`）**：直接在 GPU 上對線性 14-bit Bayer 綠通道（`Order::G`）計算經雜訊校準、對比度不變的局部銳利度熱圖，並提供浮動 `Heatmap Opacity` 透明度滑桿與色階條。
- **多廠牌原生 AF 對焦框（`[F]`）**：依各廠牌 MakerNote 精準繪製對焦區域、AF 模式（例如 Nikon `AF-C | Single-point AF | Focus`、Sony `AF-C | Flexible Spot` / `Wide`、Canon 合併對焦框、Olympus 目標點）與手動對焦 `MF` 徽章。
- **快速 100% 檢焦**：按 `Space` 或 `Z` 直接以 AF 對焦框中心（或畫面中心）為基準在 `Fit` 與 `100%` 間切換。

---

### 4. Nikon Z8 / Z9 黑電平 `-1 LSB` 修復與無損 NEF 匯出

![Nikon Z8 Black Level Fix](docs/images/nikon-bl-fix.png)

- **自動偵測與即時修復**：針對 Nikon Z8 / Z9 已知的 RAW 黑電平偏移問題，自動針對四個 CFA 通道直方圖進行缺口偵測（`c1008 * 3 < c1007`），於檢視與對焦分析前即時套用 `+1 LSB` 修復，並在右側顯示 `BL Fixed` 狀態、受影響像素數與各通道門檻。
- **位元一致無損 `.NEF` 匯出**：支援單張（Detail View 的 `↓ Export Fixed NEF`）與批次（Grid View 的 `Export Fixed NEF (N)`）匯出。重新進行無損 Huffman 編碼並逐像素驗證，完整保留原始 EXIF、MakerNotes、Picture Control 與內嵌預覽圖。

---

### 5. GPU 批次轉檔 Export JPG

![Export JPG Modal](docs/images/export-jpg.png)

- **完整 GPU 顯影輸出（`src/export_jpg.rs`、`src/gpu_raw/export.rs`）**：使用與檢視器相同的 GPU RAW 顯影管線批次輸出高品質 JPEG。
- **彈性設定**：
  - 匯出範圍：`Picked` / `Selected` / `All`。
  - 色彩空間：`sRGB` / `Adobe RGB` / `Display P3`（自動嵌入對應 ICC v2 設定檔）。
  - JPEG 品質（`1–100%`）與長邊縮放（`Original` / `3840` / `2560` / `2048` / `1920`）。
  - 選擇性寫入從原始 RAW 重建的完整 EXIF 與 GPS 中繼資料、套用 `Tone` 調色設定與 `Sharpen for Screen` 螢幕銳化。

---

### 6. 色彩管理管線與雲端備份（Pipeline Menu）

![Pipeline Menu Popover](docs/images/pipeline-menu.png)

點擊右上角 `···` 選單可即時控制色彩管線與工具：

- **Camera Matching DCP**：自動或手動套用 Adobe `.dcp` 色彩設定檔（含雙光源矩陣、`ForwardMatrix`、3D HSV `ProfileLookTable` 與保色相 `ProfileToneCurve`）。
- **Picture Control LUT**：Nikon NEF 可切換 `Auto (NX)` / `Off` 自動匹配 NX Studio `.cube` 3D LUT。
- **Black Level Fix (-1 LSB)**：開關 Z8/Z9 即時黑電平修復以便前後對照。
- **RAW Clipping Warning (`[C]`)**：14-bit RAW 高光過曝（紅）與暗部死黑（藍）裁切警示疊加層。
- **Backup to Google Drive...**：開啟 Google Drive 備份視窗。

---

## 鍵盤快捷鍵

### 全域（Grid 與 Detail 檢視共用）

| 快捷鍵 | 功能 |
| --- | --- |
| `G` | 切換 Grid View 與 Detail View |
| `P` 或 `S` | 標記為 Pick（再次按下取消標記） |
| `X` | 標記為 Reject（再次按下取消標記） |
| `U` | 清除標記（Unmarked） |

### Grid View

| 快捷鍵 | 功能 |
| --- | --- |
| `Enter` | 於 Detail View 開啟目前選取的照片 |
| `←` / `→` / `↑` / `↓` | 在格狀縮圖間移動選取 |

### Detail View

| 快捷鍵 | 功能 |
| --- | --- |
| `←` / `A` | 上一張（依目前篩選結果） |
| `→` / `D` | 下一張（依目前篩選結果） |
| `Space` 或 `Z` | 切換 Fit 與 `100%` 縮放（自動鎖定 AF 框或畫面中心） |
| `0` | 重設縮放為 Fit |
| `Ctrl`/`Cmd` + `+`/`=` | 放大一級縮放預設（`6.25%` – `400%`） |
| `Ctrl`/`Cmd` + `-` | 縮小一級縮放預設（`6.25%` – `400%`） |
| 滾輪 / 雙指縮放 | 連續指數縮放（含 `100% ±3%` 吸附） |
| `H` | 開關 GPU 對焦銳利度熱圖 |
| `F` | 開關 AF 對焦框 / `MF` 徽章疊加層 |
| `R` | 切換 Direct GPU RAW 與 Embedded JPEG 顯示來源 |
| `C` | 開關 14-bit RAW 高光／暗部裁切警示 |

---

## NX Studio `.cube` 與 Adobe `.dcp` 色彩設定檔工作流程

### NX Studio `.cube` 3D LUT

使用 `clut_tool` 可將任意 Nikon NX Studio Picture Control（含自訂 Creative Picture Control）擷取為 `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` 個色塊、`shaper_gamma=2.2`）：

1. **從範本 NEF 產生 HALD CLUT `.NEF`：**
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. **於 Nikon NX Studio 轉檔：**
   在 NX Studio 開啟 `<hald.NEF>`，套用目標 Picture Control，匯出為未壓縮 8-bit 或 16-bit RGB `.tif`。
3. **擷取 `.cube` 3D LUT：**
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. **放入 `profiles/` 目錄：**
   將 `<PictureControlName>.cube` 放入設定檔目錄（依序搜尋執行檔旁 `profiles/`、`./profiles/`、`RAWPICKER_PROFILES` 或系統預設目錄）。`rawpicker_gui` 會不分大小寫自動對應每張 NEF 的 `PictureControlName` 或 `PictureControlBase`。

### Adobe `.dcp` 相機色彩設定檔

使用 `dcp_import` 匯入 Adobe CameraRaw `.dcp` 並建立索引（`index.tsv`）：

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

預設設定檔庫路徑可透過環境變數 `RAWPICKER_PROFILES` 指定；完整目錄結構與索引規格請參閱 [`docs/dcp-library.md`](docs/dcp-library.md)。

---

## Google Drive 備份

透過右上角 `···` 選單或 Grid 工具列的 `Backup to Google Drive...` 可將目前資料夾的 RAW 備份至個人 Google Drive：

- **目錄結構**：上傳至 My Drive 下的 `<backup folder name>/<year>/<YYYY-MM-DD>/<file>`（預設根資料夾為 `rawpicker-backup`），日期取自 EXIF 拍攝日期（無 EXIF 時改用檔案修改時間 UTC，皆無則歸類至 `unknown-date/`）。
- **上傳範圍**：可選擇資料夾內全部檔案、僅 Picked、或排除 Rejected。
- **SHA-256 去重與校驗**：
  - `Scan & Check SHA-256` 會計算本機雜湊並比對 Drive `appProperties`（`rp_sha256`），已存在則自動跳過。
  - 因採用最小權限 `drive.file` scope，僅能檢視由 `rawpicker` 上傳的檔案；手動或他工具上傳的檔案不會被偵測到。
  - 上傳後比對 Drive 回傳的 `sha256Checksum`；若 Drive 未回傳校驗值，則退回比對檔案大小並標示為未驗證。
- **設定步驟**：
  1. 在 Google Cloud Console 建立專案並啟用 **Google Drive API**。
  2. 建立類型為 **Desktop app** 的 OAuth 用戶端並下載 JSON 檔。
  3. 在備份視窗點擊 `Import Client JSON...`，再點擊 `Sign in with Google` 透過系統瀏覽器與 `127.0.0.1` loopback 完成授權。
- **本機儲存路徑**（權杖在 Unix 設為 `0o600`，絕不寫入相片資料夾）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` 或 `~/.local/share/rawpicker/gdrive/`

---

## 專案架構與工具程式

### 執行檔（Binaries）

| 執行檔 | 原始碼 | 用途 |
| --- | --- | --- |
| `rawpicker_gui` | `src/bin/rawpicker_gui.rs` | 原生 `eframe`/`egui` + `wgpu` RAW 檢視與選片 GUI（可傳入 `[folder_or_raw_path]`） |
| `focus_map` | `src/bin/focus_map.rs` | 批次 CLI 對焦分析工具（支援 `--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 產生器（`generate`）與 `.cube` 擷取器（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` 匯入與 `index.tsv` 索引建立工具 |
| `focus_synth` | `src/bin/focus_synth.rs` | `focus_map` v1 合成測試驗證套件（`T1`–`T7`、`T9`） |
| `synth_report` | `src/bin/synth_report.rs` | v1 CPU `sharpness` 管線合成 CSV 驗證工具 |
| `rawpicker` | `src/main.rs` | 單檔 CPU/GPU 解碼與圖塊統計基準測試工具 |

### 核心模組（`src/`）

| 路徑 | 職責 |
| --- | --- |
| `src/decode/` (`fast_nef.rs`, `fast_arw.rs`, `fast_cr2.rs`, `fast_cr3.rs`, `fast_orf.rs`, `fast_ljpeg.rs`, `mod.rs`) | 多廠牌純 Rust 快速 RAW 解碼器與 `rawler` 備援調度 |
| `src/gpu_raw/` (`mod.rs`, `shaders.wgsl`, `export.rs`, `export.wgsl`) | 共用裝置零回讀 GPU RAW 顯影、VRAM Slot Ring、MHC ROI 去馬賽克與 GPU Export JPG 管線 |
| `src/focus.rs`, `src/focus_gpu.rs`, `src/focus_v12.wgsl` | v1/v1.2 線性 Bayer 對焦分析（CPU + `wgpu` Compute）與熱圖計算 |
| `src/meta/` (`tiff.rs`, `exif.rs`, `preview.rs`, `cr3.rs`, `canon.rs`, `olympus.rs`, `nikon/`, `sony/`, `af_policy.rs`, `quirks.rs`) | 純 Rust TIFF/EXIF/ISOBMFF/MakerNote 解析器、檔頭縮圖擷取與四廠牌 AF 疊加層策略 |
| `src/optics.rs`, `src/wb.rs` | 水下微距光學／繞射／景深計算、微距鏡資料庫與 CIE 1960 UCS（Robertson）白平衡轉換 |
| `src/dcp.rs`, `src/dcp_library.rs`, `src/cube_lut.rs`, `src/color.rs` | `.dcp` 雙光源解析、色彩庫索引、`.cube` 3D LUT 與 `sRGB / Display P3 / Adobe RGB` 色彩管理 |
| `src/black_level_fix.rs`, `src/nef_writer.rs` | Nikon Z8/Z9 `-1 LSB` 缺口偵測修復與位元一致無損 NEF Huffman 重編碼器 |
| `src/export_jpg.rs`, `src/move_picked.rs`, `src/triage.rs`, `src/prefs.rs` | 批次 JPEG 匯出與 EXIF/ICC 寫入、Move/Copy Picked 整理（含 Undo）、外部 Triage 與使用者偏好設定 |
| `src/gdrive/` (`oauth.rs`, `api.rs`, `hash_cache.rs`, `plan.rs`, `worker.rs`) | Google Drive `drive.file` OAuth、Drive v3 用戶端、SHA-256 快取與上傳排程 |
| `src/ui/`, `src/viewer/` | 自訂介面元件、圖示、佈景主題、原生檔案對話框、指數縮放與影像金字塔 |
| `src/pureraw.rs` | DxO PureRAW 5 預設偵測與啟動模組（目前僅保留於函式庫中，未串接至 `rawpicker_gui` 介面） |

---

## 平台支援與從原始碼建置

### GitHub Actions 自動建置與 Release

- **CI（Push / Pull Request）**：建置 Linux `x86_64`、Windows `x86_64` 與 macOS Apple Silicon（`aarch64-apple-darwin`，`MACOSX_DEPLOYMENT_TARGET=11.0`）。
- **Release（`v*` 標籤）**：自動發佈 Windows `x86_64` `.zip`、macOS Universal2（`aarch64` + `x86_64`）`.dmg` / `.tar.gz` / CLI `.tar.gz` 及 `SHA256SUMS.txt`。
- **macOS Gatekeeper 注意事項**：發佈的 `.app` 與 CLI 為 ad-hoc 簽章（`codesign --force --sign -`）。首次執行請至 **系統設定 → 隱私權與安全性 → 仍要打開**，或執行 `xattr -cr rawpicker.app`。請勿修改 `.app` 套件內部檔案以免破壞簽章；自訂 `.cube` / `.dcp` 請放置於 `~/Library/Application Support/rawpicker/profiles/`（或 `RAWPICKER_PROFILES`）。

### 本機建置（Windows / macOS / Linux）

需安裝 Rust 工具鏈（`cargo` / `rustc`）及支援 `wgpu`（Vulkan / DX12 / Metal）的顯示卡驅動：

```bash
cargo build --release --bin rawpicker_gui
```

- 輸出執行檔位於 `target/release/rawpicker_gui`（Windows 為 `target\release\rawpicker_gui.exe`，Release 模式已設定 `windows_subsystem = "windows"` 自動隱藏終端機視窗）。
- 如需啟用 `egui_mcp` 自動化測試與擷圖介面，請加上 `--features mcp`。

### WSL2 / Linux 交叉編譯至 Windows

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker_gui
```

輸出位置：`target/x86_64-pc-windows-gnu/release/rawpicker_gui.exe`。

---

## 致謝與參考

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）— Nikon Z8/Z9 各 CFA 通道黑電平 `-1 LSB` 缺口偵測與修復演算法。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）— Nikon 無損 Huffman 編解碼與 NEF TIFF/SubIFD 重編碼架構。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` 對焦點視覺化設計靈感。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — 兩鍵選片流程與非對稱預讀設計靈感。
- 使用 [`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster) 與 [`rfd`](https://crates.io/crates/rfd) 建置。
