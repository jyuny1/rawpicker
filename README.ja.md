# rawpicker

[繁體中文](README.md) | [English](README.en.md) | **日本語**

純 Rust + `wgpu` で構築されたクロスプラットフォーム（Windows / macOS / Linux）ネイティブ RAW ビューアー＆セレクト作業台です。複数メーカー対応の高速 RAW デコーダー、ゼロリードバック GPU 現像、水中マクロ光学解析、リニア Bayer フォーカス鮮鋭度ヒートマップ、GPU バッチ JPG 書き出し、Nikon Z8 / Z9 ブラックレベル `-1 LSB` ロスレス修復を備えています。

![rawpicker Detail View](docs/images/detail-view.png)

---

## 対応メーカー・機種・RAW フォーマット

`rawpicker_gui` は 5 種類の RAW 拡張子（`.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF`）をスキャンして開きます。GPU 直接 RAW 現像は「純 Rust 高速デコーダー → `rawler 0.8` フォールバック → 埋め込み JPEG フォールバック」の 3 段階構成です。2×2 Bayer CFA（`cpp == 1`）の整数 RAW が GPU 現像パイプラインで処理され、未対応の圧縮方式や非 Bayer 形式は埋め込み JPEG プレビューへ安全にフォールバックします。

| メーカー | RAW 形式 | 対応機種ファミリー | 純 Rust 高速デコーダー（`src/decode/`） | AF 枠表示・メタデータ（`src/meta/`） | カラープロファイル・専用機能 |
| --- | --- | --- | --- | --- | --- |
| **Nikon** | `.NEF` | **Z ミラーレス**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` など<br>**一眼レフ（DSLR）**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3` / `D3S` / `D3X` / `D700`、`D300` / `D300S` など | `fast_nef.rs`：<br>• 12/14-bit ロスレス圧縮（単一ストリップおよび `D500` 等の連続マルチストリップ）<br>• 12/14-bit ロッシー圧縮<br>• その他の形式は `rawler` または埋め込み JPEG にフォールバック（高効率 RAW `HE`/`HE*` は `fast_nef` 対象外） | • Z シリーズ `AFInfo2 v0400` 精密 AF 枠・モード（`Single-point`、`Pinpoint`、`Dynamic S/M/L`、`Wide S/L/C1/C2`、`Auto-area`、`3D-tracking`）、合焦判定（`Focus` / `OOF`）、`MF` バッジ<br>• 一眼レフ `AFInfo2`（`0100`/`0101`）および Multi-CAM 3500DX（`D300`/`D300S`）/ 3500FX（`D3`/`D3S`/`D3X`/`D700`）51 点グリッド対応 | • Adobe `.dcp` 自動マッチング<br>• **NX Studio `.cube` 3D LUT** を `PictureControlName` / `PictureControlBase` に自動適用<br>• **Z 8 / Z 9 専用**：`-1 LSB` ブラックレベルノッチ検出・リアルタイム GPU 修復・ビット一致ロスレス `.NEF` 書き出し<br>• 内蔵マクロレンズ仕様：`Z MC 50`、`Z MC 105`、`Micro-NIKKOR 105mm f/2.8G`、`Micro 60mm f/2.8G` |
| **Sony** | `.ARW` | **Alpha / ZV / Cinema / NEX ミラーレス**：`ILCE-*`（`ILCE-7RM5`、`ILCE-7SM3`、`ILCE-7M4`、`ILCE-6*` 等）、`ZV-*`、`ILME-*`（`FX3`、`FX30`）、`NEX-*`<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | `fast_arw.rs`：<br>• ロスレスタイル LJPEG（512×512 Rayon 並列デコード）<br>• 非圧縮 16-bit LE（`DSC-R1` を除く）<br>• ARW2 8-bit ロッシー圧縮（`compression == 32767`） | • `FocusLocation`（`0x2027`）+ `FocusFrameSize`（`0x2037`）精密 AF 枠<br>• 旧機種向け `Tag 0x202A` PDAF フォールバック<br>• AF モード（`Wide`、`Zone`、`Flexible Spot` 等）と `MF` バッジ<br>• `FNumber2` 実効 F 値および `FocusPosition2` を取得 | • Adobe `.dcp` を `CreativeStyle`（`0xB020`）で自動マッチング<br>• 内蔵マクロレンズ仕様：`FE 90mm F2.8 Macro G OSS`、`FE 50mm F2.8 Macro` |
| **Canon** | `.CR2`<br>`.CR3` | **EOS R / EOS M ミラーレス**：`EOS R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`EOS M*`<br>**EOS 一眼レフ**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、`Rebel` / `Kiss`、`100D`–`850D` | • `fast_cr2.rs`：CR2 ロスレス LJPEG（64-bit SWAR アンスタッフィング＆垂直スライス融合書き込み）<br>• `fast_cr3.rs`：CR3 ロスレス CRX（ゼロコピー ISOBMFF スキャン＆64-bit Rice 並列デコード）<br>• その他の形式（C-RAW 等）は `rawler` または埋め込み JPEG にフォールバック | • TIFF/EXIF（`.CR2`）および ISOBMFF UUID Box（`.CR3`）に対応<br>• `CanonAFInfo2` / `AFInfo3`（`0x0026` / `0x003C`）で複数合焦点を主 AF 枠に統合し `MF` バッジを表示<br>• `ShotInfo` から `FocusDistanceUpper` / `Lower` を取得 | • Adobe `.dcp` を `PictureStyle` で自動マッチング<br>• フルサイズ（36.0 mm）・APS-C（22.3 mm）センサー自動判定<br>• 内蔵マクロレンズ仕様：`RF 100mm`、`EF 100mm` |
| **Olympus /<br>OM SYSTEM** | `.ORF` | **マイクロフォーサーズ ミラーレス**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` など<br>**フォーサーズ一眼レフ**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | `fast_orf.rs`：<br>• 12/14-bit ロスレス圧縮（ブランチレス `leading_zeros`）<br>• 12-bit Packed MSB32（Rayon 並列デコード） | • MakerNote サブ IFD（`Equipment`、`CameraSettings`、`FocusInfo`）解析<br>• AF ターゲット／測距点表示と `MF` バッジ<br>• `FocalPlaneDiagonal` による精密センサー幅（17.3 mm MFT）および `FocusDistance` 取得 | • Adobe `.dcp` ライブラリ対応<br>• マクロ撮影時の実効 F 値を撮影倍率から推定<br>• 内蔵マクロレンズ仕様：`M.Zuiko 90mm f/3.5`（2:1）、`60mm f/2.8`、`30mm f/3.5` |

> **注記**：高速デコーダー対象外でも、`rawler 0.8` が対応する同一拡張子の機種は自動的に `rawler` 経由でデコードされ、同じ GPU 現像パイプラインで表示されます。非 2×2 Bayer や未対応圧縮形式は埋め込み JPEG プレビューを表示します。

---

## 機能紹介

### 1. 高速グリッド表示・マルチメーカー選別・`Move Picked` 整理

![Grid View](docs/images/grid-view.png)

- **ヘッダーのみ読み込みによる高速起動**：フォルダを開く（またはドラッグ＆ドロップ）と仮想化 Grid View が即座に表示され、ファイル先頭ヘッダーのみからサムネイル・EXIF・Nikon Z8/Z9 ブラックレベル異常バッジ（`Z8 BL` アンバー枠＆フィルター）を抽出します。
- **フィルター＆ソート**：`All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue` の絞り込みと、`Capture Time` / `Filename` ソートに対応します。
- **写真フォルダ非破壊の外部トリアージ保存**：2 キー選別（`P`/`S` Pick、`X` Reject、`U` Clear）の状態は OS のアプリデータ領域に保存され、**写真フォルダには一切書き込みません**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（`XDG_DATA_HOME` 設定時はそちらを優先）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` または `~/.local/share/rawpicker/triage/`

![Move Picked RAWs](docs/images/move-picked.png)

- **採用 RAW の整理（`Move Picked...`）**：`Picked` 状態の RAW を `_Picked_RAWs/` へ一括移動・コピーします：
  - **Move**（`Undo Move` による取り消し対応）と **Copy** を選択可能。
  - 同名ファイル処理：`Skip existing` または `Auto-rename (_1)`。
  - サイドカー（`.xmp` / `.dop`、共有ステム誤移動防止付き）やペア `.jpg` / `.jpeg` の同時処理に対応。
  - **Z8/Z9 自動 BL 修復**を有効にすると、元ファイルを残したまま修復済み `{stem}_BLFixed.NEF` を出力します。

---

### 2. GPU 直接 RAW 現像・リアルタイムトーン調整・水中マクロ光学解析（Detail View）

![Detail View](docs/images/detail-view.png)

- **共有デバイス・ゼロリードバック GPU パイプライン（`src/gpu_raw/`）**：
  - 2 層キャッシュ構成：Tier 1 GPU VRAM Slot Ring（パック済み 16-bit Bayer + `Rgba16Float` リニアミップマップ `L1..L5`）＋ Tier 2 CPU デコード済み RAW LRU キャッシュと独立 `DecodePool`。
  - ページ送り方向に応じた先読み（順方向 `[+1, +2, -1]`、逆方向 `[-1, -2, +1]`）と、高速送り時のアトミック中断に対応。
  - 拡大時は空間ヒステリシス付きオンデマンド 1:1 5×5 MHC（Malvar-He-Cutler）ROI デモザイクを GPU 上で実行し、CPU リードバックなしで直接スワップチェーンへ描画します。
  - `R` キーでいつでも **Direct GPU RAW** と **Embedded JPEG** を切り替え比較できます。
- **リアルタイムトーン＆ホワイトバランス（`Tone` カード）**：
  - **Temp**：CIE 1960 UCS（Robertson）に基づく `2000K`–`50000K` 知覚対数スライダー（写真ごとの個別上書き）。
  - **Exposure**（`-5.0..+5.0 EV`）、**Contrast**（`-100..+100`）、**Highlights**、**Shadows**、**Whites**、**Blacks** を VRAM 上で即時再現像します。
  - 全項目で数値直接入力、ダブルクリックリセット、一括 `Reset` に対応します。
- **光学性能＆水中マクロ回折解析（`Optics Performance`）**：
  - 水中（屈折率 `n = 1.333`）およびマクロ撮影向けに、`Effective Aperture`（実効 F 値）、`Focus Dist.`（撮影距離）、`Magnification`（撮影倍率）、`Depth of Field`（被写界深度）を算出します。
  - 3 ゾーン対数回折ゲージにより、`100%`（画素ピッチ基準）/ `4K` / `Phone/Web` の鮮鋭度判定を表示します。
  - 水中クローズアップレンズ用 `Diopter` 切替（`None`、`+5`、`+10`、`+15`、`+20`）を内蔵しています。

---

### 3. GPU フォーカス鮮鋭度ヒートマップ＆メーカー純正 AF 枠

![Focus Sharpness Heatmap](docs/images/focus-heatmap.png)

- **オンデマンド・リニア Bayer 鮮鋭度ヒートマップ（`[H]`）**：ノイズ校正済み・コントラスト不変の局所鮮鋭度ヒートマップをリニア 14-bit Bayer 緑チャンネル（`Order::G`）から GPU で直接計算し、フローティングの `Heatmap Opacity` スライダーとカラースケールを表示します。
- **4 メーカー対応ネイティブ AF オーバーレイ（`[F]`）**：各メーカーの MakerNote から AF 枠・AF モード（Nikon `AF-C | Single-point AF | Focus`、Sony `AF-C | Flexible Spot` / `Wide`、Canon 統合 AF 枠、Olympus AF ターゲット等）および `MF` バッジを描画します。
- **ワンキー 100% ピント確認**：`Space` または `Z` で AF 枠中心（または画面中央）を基準に Fit と `100%` を即座に切り替えます。

---

### 4. Nikon Z8 / Z9 ブラックレベル `-1 LSB` 修復＆ロスレス NEF 書き出し

![Nikon Z8 Black Level Fix](docs/images/nikon-bl-fix.png)

- **自動検出とリアルタイム修復**：Nikon Z8 / Z9 の既知のブラックレベルずれに対し、CFA 4 チャンネルごとのヒストグラムノッチ（`c1008 * 3 < c1007`）を自動検出し、現像およびフォーカス解析前に `+1 LSB` 補正を適用します。インスペクターに `BL Fixed` 状態・影響画素数・各チャンネル閾値を表示します。
- **ビット一致検証付きロスレス `.NEF` 書き出し**：単体書き出し（Detail View の `↓ Export Fixed NEF`）と一括書き出し（Grid View の `Export Fixed NEF (N)`）の両方に対応。ロスレス Huffman 再エンコード後に全画素検証を行い、元の EXIF・MakerNotes・Picture Control・埋め込みプレビューを完全に保持します。

---

### 5. GPU バッチ書き出し（Export JPG）

![Export JPG Modal](docs/images/export-jpg.png)

- **GPU 現像パイプラインによる一括出力（`src/export_jpg.rs`、`src/gpu_raw/export.rs`）**：ビューアーと同一の GPU RAW 現像エンジンで高品質 JPEG をバッチ書き出しします。
- **出力設定**：
  - 対象範囲：`Picked` / `Selected` / `All`。
  - 色空間：`sRGB` / `Adobe RGB` / `Display P3`（対応する ICC v2 プロファイルを自動埋め込み）。
  - JPEG 品質（`1–100%`）と長辺リサイズ（`Original` / `3840` / `2560` / `2048` / `1920`）。
  - RAW から再構築した EXIF・GPS メタデータの埋め込み、`Tone` 調整の反映、`Sharpen for Screen` を選択可能。

---

### 6. カラーパイプライン設定＆クラウドバックアップ（Pipeline Menu）

![Pipeline Menu Popover](docs/images/pipeline-menu.png)

右上の `···` メニューから現像パイプラインとクラウド機能にアクセスできます：

- **Camera Matching DCP**：Adobe `.dcp` カメラプロファイル（デュアルイルミナント行列、`ForwardMatrix`、3D HSV `ProfileLookTable`、色相保持 `ProfileToneCurve`）の切り替え。
- **Picture Control LUT**：Nikon NX Studio `.cube` 3D LUT 自動マッチング（`Auto (NX)` / `Off`）の切り替え。
- **Black Level Fix (-1 LSB)**：Z8/Z9 リアルタイムブラックレベル修復のオン／オフ比較。
- **RAW Clipping Warning（`[C]`）**：14-bit RAW ハイライト白飛び（赤）・シャドウ黒つぶれ（青）警告オーバーレイ。
- **Backup to Google Drive...**：Google Drive バックアップ画面を開きます。

---

## キーボードショートカット

### 共通（Grid / Detail View）

| ショートカット | 動作 |
| --- | --- |
| `G` | Grid View と Detail View の切り替え |
| `P` または `S` | Pick（再押下で Unmarked に戻す） |
| `X` | Reject（再押下で Unmarked に戻す） |
| `U` | 選別マークを解除（Unmarked） |

### Grid View

| ショートカット | 動作 |
| --- | --- |
| `Enter` | 選択中の写真を Detail View で開く |
| `←` / `→` / `↑` / `↓` | グリッド上の選択を移動 |

### Detail View

| ショートカット | 動作 |
| --- | --- |
| `←` / `A` | 前の写真（フィルター対象内） |
| `→` / `D` | 次の写真（フィルター対象内） |
| `Space` または `Z` | AF 枠中心（または中央）で Fit と `100%` を切り替え |
| `0` | 表示を Fit にリセット |
| `Ctrl`/`Cmd` + `+`/`=` | ズームプリセットを 1 段階拡大（`6.25%` – `400%`） |
| `Ctrl`/`Cmd` + `-` | ズームプリセットを 1 段階縮小（`6.25%` – `400%`） |
| ホイール / ピンチ | 連続指数ズーム（`100% ±3%` スナップ付き） |
| `H` | GPU フォーカス鮮鋭度ヒートマップの表示切替 |
| `F` | AF 枠 / `MF` バッジの表示切替 |
| `R` | Direct GPU RAW と Embedded JPEG の表示切替 |
| `C` | 14-bit RAW 白飛び／黒つぶれ警告の表示切替 |

---

## NX Studio `.cube` ＆ Adobe `.dcp` ワークフロー

### NX Studio `.cube` 3D LUT

`clut_tool` を使用して、Nikon NX Studio の任意の Picture Control（カスタム Creative Picture Control を含む）を `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` パッチ、`shaper_gamma=2.2`）として抽出できます：

1. **テンプレート NEF から HALD CLUT `.NEF` を生成：**
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. **Nikon NX Studio で書き出し：**
   NX Studio で `<hald.NEF>` を開き、目的の Picture Control を適用して非圧縮 8-bit または 16-bit RGB `.tif` で書き出します。
3. **`.cube` 3D LUT を抽出：**
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. **`profiles/` に配置：**
   `<PictureControlName>.cube` をプロファイルフォルダ（実行ファイル横の `profiles/`、`./profiles/`、`RAWPICKER_PROFILES`、または OS 標準パス）へ配置すると、各 NEF の `PictureControlName` / `PictureControlBase` に大文字・小文字を区別せず自動適用されます。

### Adobe `.dcp` カメラプロファイル

`dcp_import` で Adobe CameraRaw の `.dcp` をインポートし、`index.tsv` を生成します：

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

プロファイルディレクトリのルートは `RAWPICKER_PROFILES` 環境変数で指定可能です。詳細は [`docs/dcp-library.md`](docs/dcp-library.md) を参照してください。

---

## Google Drive バックアップ

`···` メニューまたは Grid ツールバーの `Backup to Google Drive...` から、現在のフォルダの RAW ファイルを個人の Google Drive へバックアップできます：

- **フォルダ構成**：My Drive 内の `<backup folder name>/<year>/<YYYY-MM-DD>/<file>`（既定ルート名：`rawpicker-backup`）へアップロードされます。日付は EXIF 撮影日時を使用します（EXIF がない場合はファイル更新日時 UTC、どちらもなければ `unknown-date/`）。
- **対象範囲**：フォルダ内の全ファイル、Picked のみ、または Rejected 以外。
- **SHA-256 重複排除と検証**：
  - `Scan & Check SHA-256` でローカルのハッシュを計算し、Drive 側の `appProperties`（`rp_sha256`）と照合して既存ファイルをスキップします。
  - 最小権限の `drive.file` スコープを使用するため、`rawpicker` 経由でアップロードしたファイルのみが重複検出の対象となります。
  - アップロード後に Drive の `sha256Checksum` を照合します（Drive がチェックサムを返さない場合はファイルサイズ比較となり未検証扱いとなります）。
- **初期設定**：
  1. Google Cloud Console でプロジェクトを作成し **Google Drive API** を有効化します。
  2. **デスクトップ アプリ** 型の OAuth クライアントを作成し、JSON ファイルをダウンロードします。
  3. ダイアログで `Import Client JSON...` → `Sign in with Google` をクリックし、標準ブラウザと `127.0.0.1` ループバック経由で認証します。
- **ローカル保存先**（Unix ではトークンを `0o600` で保護し、写真フォルダへは書き込みません）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` または `~/.local/share/rawpicker/gdrive/`

---

## プロジェクト構成とバイナリ一覧

### バイナリ

| バイナリ | ソース | 用途 |
| --- | --- | --- |
| `rawpicker_gui` | `src/bin/rawpicker_gui.rs` | ネイティブ `eframe`/`egui` + `wgpu` RAW ビューアー＆選別 GUI（`[folder_or_raw_path]` 引数対応） |
| `focus_map` | `src/bin/focus_map.rs` | バッチ CLI フォーカス解析ツール（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 生成（`generate`）＆ `.cube` 抽出（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` インポーター＆ `index.tsv` ビルダー |
| `focus_synth` | `src/bin/focus_synth.rs` | `focus_map` v1 向け合成検証スイート（`T1`–`T7`、`T9`） |
| `synth_report` | `src/bin/synth_report.rs` | v1 CPU `sharpness` パイプライン向け合成 CSV 検証ツール |
| `rawpicker` | `src/main.rs` | 単一ファイル CPU/GPU デコード＆タイル統計ベンチマーク CLI |

### コアモジュール（`src/`）

| パス | 役割 |
| --- | --- |
| `src/decode/` (`fast_nef.rs`, `fast_arw.rs`, `fast_cr2.rs`, `fast_cr3.rs`, `fast_orf.rs`, `fast_ljpeg.rs`, `mod.rs`) | 複数メーカー対応純 Rust 高速 RAW デコーダーおよび `rawler` フォールバック |
| `src/gpu_raw/` (`mod.rs`, `shaders.wgsl`, `export.rs`, `export.wgsl`) | 共有デバイス・ゼロリードバック GPU 現像、VRAM Slot Ring、MHC ROI デモザイク、GPU Export JPG |
| `src/focus.rs`, `src/focus_gpu.rs`, `src/focus_v12.wgsl` | v1/v1.2 リニア Bayer フォーカス解析（CPU + `wgpu` コンピュート）とヒートマップ計算 |
| `src/meta/` (`tiff.rs`, `exif.rs`, `preview.rs`, `cr3.rs`, `canon.rs`, `olympus.rs`, `nikon/`, `sony/`, `af_policy.rs`, `quirks.rs`) | 純 Rust TIFF/EXIF/ISOBMFF/MakerNote パーサー、ヘッダーサムネイル抽出、4 メーカー AF 表示ポリシー |
| `src/optics.rs`, `src/wb.rs` | 水中マクロ光学・回折・被写界深度計算、マクロレンズ仕様データ、CIE 1960 UCS（Robertson）WB 演算 |
| `src/dcp.rs`, `src/dcp_library.rs`, `src/cube_lut.rs`, `src/color.rs` | `.dcp` デュアルイルミナント演算、プロファイル索引、`.cube` 3D LUT、`sRGB / Display P3 / Adobe RGB` 色管理 |
| `src/black_level_fix.rs`, `src/nef_writer.rs` | Nikon Z8/Z9 `-1 LSB` ノッチ検出修復およびビット一致ロスレス NEF Huffman 再エンコーダー |
| `src/export_jpg.rs`, `src/move_picked.rs`, `src/triage.rs`, `src/prefs.rs` | EXIF/ICC 付きバッチ JPEG 書き出し、Move/Copy Picked（Undo 対応）、外部トリアージ、設定保存 |
| `src/gdrive/` (`oauth.rs`, `api.rs`, `hash_cache.rs`, `plan.rs`, `worker.rs`) | Google Drive `drive.file` OAuth、Drive v3 クライアント、SHA-256 キャッシュ、アップロードワーカー |
| `src/ui/`, `src/viewer/` | カスタムウィジェット、アイコン、テーマ、ネイティブファイルダイアログ、連続指数ズーム、画像ピラミッド |
| `src/pureraw.rs` | DxO PureRAW 5 プリセット検出・起動モジュール（現在はライブラリ内のみ保持、GUI には未接続） |

---

## プラットフォーム対応とソースからのビルド

### GitHub Actions ビルド＆リリース

- **CI（Push / Pull Request）**：Linux `x86_64`、Windows `x86_64`、macOS Apple Silicon（`aarch64-apple-darwin`、`MACOSX_DEPLOYMENT_TARGET=11.0`）をビルドします。
- **リリース（`v*` タグ）**：Windows `x86_64` `.zip`、macOS Universal2（`aarch64` + `x86_64`）`.dmg` / `.tar.gz` / CLI `.tar.gz`、および `SHA256SUMS.txt` を自動公開します。
- **macOS Gatekeeper に関する注意**：配布 `.app` および CLI バイナリはアドホック署名（`codesign --force --sign -`）です。初回起動時は **システム設定 → プライバシーとセキュリティ → このまま開く** を選択するか、`xattr -cr rawpicker.app` を実行してください。署名破損を防ぐため `rawpicker.app` 内部のファイルは変更せず、カスタム `.cube` / `.dcp` は `~/Library/Application Support/rawpicker/profiles/`（または `RAWPICKER_PROFILES`）に配置してください。

### ローカルビルド（Windows / macOS / Linux）

Rust ツールチェーン（`cargo` / `rustc`）と `wgpu` 対応 GPU ドライバー（Vulkan / DX12 / Metal）が必要です：

```bash
cargo build --release --bin rawpicker_gui
```

- 出力先：`target/release/rawpicker_gui`（Windows は `target\release\rawpicker_gui.exe`、リリースビルドでは `windows_subsystem = "windows"` によりコンソールウィンドウが非表示になります）。
- `egui_mcp` による自動操作・スクリーンショット機能を有効にする場合は `--features mcp` を付けてビルドします。

### WSL2 / Linux から Windows へのクロスコンパイル

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker_gui
```

出力先：`target/x86_64-pc-windows-gnu/release/rawpicker_gui.exe`。

---

## 謝辞・参考資料

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）— Nikon Z8/Z9 各 CFA チャンネルのブラックレベル `-1 LSB` ノッチ検出・修復アルゴリズム。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）— Nikon ロスレス Huffman コーデックおよび NEF TIFF/SubIFD 再エンコード設計。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` フォーカスポイント可視化のデザイン参考。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — 2 キー選別ワークフローと非対称先読み設計の参考。
- 使用主要クレート：[`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster)、[`rfd`](https://crates.io/crates/rfd)。
