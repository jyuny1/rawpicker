# rawpicker

[繁體中文](README.md) | [English](README.en.md) | **日本語**

### 1日 300 枚超・1旅行 3,300 枚以上の RAW、どれを残すか迷っていませんか？Lightroom 前の高速セレクトツール

ダイビング後に待っているのは、そっくりな連写 RAW が何百〜何千枚も詰まったメモリーカード。Lightroom に入れないとピントや暗部が分かりづらく、全部読み込むとノート PC が重くなりカタログも肥大化します。`rawpicker` なら **読み込み不要・カタログ不要・元フォルダは 100% 非破壊** のまま、「目にガチピンが来ている 1 枚」「現像でちゃんと救える 1 枚」を迷わず見極め、本当に残したい写真だけを Lightroom へ渡せます。

**Windows & macOS ネイティブ動作** ｜ **Nikon / Sony / Canon / OM SYSTEM 対応** ｜ **元フォルダ完全読み取り専用**

👉 **[最新版をダウンロード（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [自分のカメラは対応している？](#自分のカメラは対応している) · [よく使うショートカット](#よく使うショートカット)

> **3 ステップで数千枚を精鋭に絞る**：`1.` 写真フォルダをドラッグ＆ドロップ → `2.` `Space` で AF 枠を 100% 拡大してピント確認、`P` で採用／`X` で除外 → `3.` `Move Picked` で採用 RAW を `_Picked_RAWs/` にまとめ、そのフォルダだけ Lightroom へ読み込む。

![rawpicker ビュー画面](docs/images/detail-view.png)

---

## 写真が多すぎて選べない——なぜフォルダ閲覧や Lightroom だけでは大変なのか？

1日 3〜4 本潜るダイビング旅行では、1日で 300 枚超、旅行全体では 3,300 枚以上の RAW になることも珍しくありません。選別に時間がかかる本当の原因は操作の遅さではなく、**「どれも似たサムネイルばかりで、どれを残すべきか判断がつかないこと」**です。

- **OS のフォルダ閲覧で選ぶ場合**：RAW のページ送りが重く、AF 枠も出ず、表示されるのは青緑かぶりした圧縮プレビューばかり。「目にピントが来ているか」「暗部を持ち上げて使えるか」が分からず、良カットを誤削除したり、逆に不安で全部残してしまいがちです。
- **全部 Lightroom に読み込んで選ぶ場合**：選別を始める前に数千枚の読み込みとプレビュー生成待ちが発生し、ボツになったピンボケ・浮遊物写真までカタログに溜まって後片付けが大変になります。

`rawpicker` はその両方の詰まりを取り除き、**Lightroom に入れる前の「残す／捨てる」判断を圧倒的に速く正確にします**：

| 選別で手が止まるポイント | OS のフォルダ閲覧<br>（Finder / エクスプローラー） | 全部 Lightroom に読み込んで選別 | 先に `rawpicker` で選別し、<br>採用分だけ Lightroom へ |
| --- | --- | --- | --- |
| **何百〜何千枚を開くまでの待ち時間** | RAW 非対応やサムネイル生成が遅く、連写送りがカクつく | カタログ作成・全ファイル読み込み・プレビュー待ちが発生 | フォルダを落とすだけ。ヘッダー読み込みで即サムネイル＆EXIF 表示 |
| **そっくりな連写から、本当にシャープな 1 枚を見抜く** | カメラの AF 枠が出ず、毎回手動拡大して目を探す必要がある | 既定では各社純正 AF 枠も鮮鋭度ヒートマップも非表示 | 4 メーカー純正 AF 枠を表示、`Space` で AF 枠 100% 拡大、`H` で鮮鋭度ヒートマップを表示 |
| **暗く青かぶりした水中写真が救えるか判断する** | 埋め込み JPEG 頼みで、暗部の残り具合や白飛びの境界が読めない | 全読み込みが終わるまで現像モジュールで試し調整できない | 本物の RAW を即時現像。選別中に色温度・露出を試し調整し、`C` で白飛び／黒つぶれを確認 |
| **整理ミスやカタログ肥大への不安** | 手動コピーはペア JPG やサイドカーの取りこぼしが起きやすい | 数千枚のボツ写真がカタログを圧迫し、後で再削除が必要 | 選別マークは外部保存で元フォルダ完全非破壊。`Move Picked`（Undo 対応）で採用分だけ集約 |
| **最適な役割** | 1 枚だけ中身を確認 | 本格現像・色作り・最終納品 | **ダイビング後の一次選別：根拠を持って迷わず絞り込む** |

---

## 枚数が多くても迷わない——4 ステップの高速セレクト手順

### 1. まずは「開いて送る」ストレスをゼロに：読み込み待ちなし・元フォルダ非破壊

![グリッド高速閲覧](docs/images/grid-view.png)

- **カードからそのまま一覧表示**：その日のダイビングフォルダをウィンドウへドラッグ＆ドロップするだけで、ヘッダー情報から全 RAW のサムネイルと撮影設定を即座に展開します。
- **未判断のカットだけに集中**：撮影時刻やファイル名で並べ替え、`All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue` をワンクリックで絞り込めるため、途中で中断しても迷いません。
- **100% 読み取り専用の安心設計**：`Pick` / `Reject` の状態は OS のアプリデータ領域に保存され、**SD カードや元フォルダへファイル作成や上書きは一切行いません**。

---

### 2. 連写のどれが一番シャープ？1 秒 AF 鎖定＋ヒートマップで即判断

![フォーカス鮮鋭度ヒートマップ](docs/images/focus-heatmap.png)

うねりの中でのマクロ撮影や素早い魚では被写界深度が 1 mm 未満になり、20 枚連写してサムネイルは全部同じに見えても、目にピントが来ているのは 1〜2 枚だけということがよくあります。

- **カメラが狙った位置をそのまま表示**：Nikon / Sony / Canon / OM SYSTEM の純正 AF 枠と、`MF`・`OOF`（ピンボケ）状態を表示します。
- **`Space` 1 回でピント確認**：毎枚ドラッグして目を探す必要はありません。`Space` または `Z` キーで AF 枠中心に一発で `100%` 拡大でき、そのまま次のカットへ送って連写比較できます。
- **迷ったら鮮鋭度ヒートマップ（`[H]`）**：肉眼で僅差の 2 枚に迷ったら `H` を押すだけ。ピントのピークが生き物の目にあるのか背後のサンゴに抜けているのかが一目で分かります。
- **水中マクロ光学＆回折チェック（`Optics Performance`）**：
  - 水中屈折率（`n = 1.333`）に基づき、**実効 F 値**・**撮影距離**・**撮影倍率**・**被写界深度**を自動算出。水中クローズアップレンズ用 `Diopter`（`+5` / `+10` / `+15` / `+20`）切替も内蔵しています。
  - 3 段階の回折ゲージにより、`100%` 等倍・`4K`・`スマホ／SNS` 基準で絞り込みによる回折ボケが出ていないか即判定。ボツ選別だけでなく、次のダイビングでの F 値見直しにも役立ちます。

---

### 3. この暗い水中カット、現像で救える？選別しながら 2 秒で試し調整

![パイプライン・カラーメニュー](docs/images/pipeline-menu.png)

水中の撮って出し RAW は青緑かぶりやアンダー露出、ストロボ近接による白砂・白いウミウシの白飛びが多く、「Lightroom で直せるかも」と迷って大量の保留カットを抱え込みがちです。

- **2 秒で救済可否を確認**：右側の `Tone` パネルで色温度（`2000K`–`50000K`）、露出、コントラスト、ハイライト、シャドウ、白・黒レベルを本物の 14-bit RAW 上で即座に試し調整。暗部のディテールが残っているか、色が綺麗に戻るかを確かめてから迷わず `P` / `X` を決められます。
- **14-bit 白飛び・黒つぶれ警告（`[C]`）**：本当に情報が飛んでいる箇所（赤）と黒つぶれ（青）を即表示し、勘に頼らず判断できます。
- **カメラ JPEG とワンキー比較（`[R]`）**：`R` キーで「本物の RAW 現像」と「カメラ埋め込み JPEG」を即座に切り替えられます。
- **アプリ内からワンクリックで純正発色合わせ**：アプリ内の `Profile: Import...`（または `··· → Manage DCP Profiles...`）からローカルの Adobe CameraRaw / DNG Converter `.dcp` を自動検出して取り込め、Nikon では NX Studio `.cube` にも対応。現像ソフトに近い基準色で選別できます。

> **Lightroom との連携について**：`Tone` の試し調整は選別時の即時確認および `Export JPG` 用であり、**元 RAW ファイルの変更や Lightroom 用 `.xmp` レーティング／現像設定の書き出しは行いません**。綺麗な元データのまま Lightroom へ渡せます。

---

### 4. 選び終わったらワンクリック整理：採用分だけ Lightroom へ、または船上で即シェア

![採用 RAW の整理](docs/images/move-picked.png)

- **数千枚から採用カットだけを 1 フォルダに集約（`Move Picked...`）**：
  - `Picked` にした写真だけを `_Picked_RAWs/` サブフォルダへまとめ、**Lightroom にはその精鋭フォルダだけを読み込めば OK**。読み込み時間もカタログ容量も劇的に減らせます。
  - **移動（Move・ワンクリック `Undo Move` 取消対応）** と **コピー（Copy）** に対応し、既存の `.xmp`/`.dop` サイドカーやペア `.jpg` も一緒に整理できます。

![JPG 一括書き出し](docs/images/export-jpg.png)

- **Lightroom を開かずに現地で即 JPG 書き出し（`Export JPG`）**：
  - 潜り終えた船上やホテルでバディへ共有したり SNS に上げたいときは、`Picked` 写真を先ほど調整した `Tone` 付きでそのまま高品質 JPG に一括書き出し可能。
  - 色空間（`sRGB` / `Display P3` / `Adobe RGB`・ICC v2 自動埋め込み）、長辺リサイズ（原寸 / `3840` / `2560` / `2048` / `1920`）、シャープ適用、元 RAW からの EXIF・GPS 保持に対応します。

---

## ダイビング旅行に嬉しい専用プラス機能

### Lightroom に近い発色で選別：アプリ内ワンクリック `.dcp` プロファイル取り込み

Lightroom で見慣れたカメラマッチング発色や、自分で作った水中カラーチャート用 `.dcp` プロファイルで選別したい場合も、コマンド操作は不要です。アプリ内から 2 ステップで設定できます。

1. 上部バーの **`Profile: Import...`**（または右上 **`··· → Manage DCP Profiles...`**）から `Color Profiles (DCP)` 画面を開きます。
2. 環境に合わせて取り込み方法を選びます（完了後は再起動なしで即座に反映され、既存の Adobe フォルダは一切変更しません）：
   - **Lightroom / Adobe CameraRaw 導入済みの場合**：ローカルの Adobe プロファイルフォルダを自動検出します。**`Import from Adobe`** を押すだけで取り込み完了（対応 4 メーカーのみ絞り込み可能）。
   - **旅行用ノート PC に Lightroom がない場合**：画面内の **`Download Adobe DNG Converter`**（無料・Creative Cloud 契約不要）から導入し、`Re-scan` → `Import from Adobe` を実行すれば OK です（取り込み後は DNG Converter を削除しても構いません）。
   - **カスタム／サードパーティ製 `.dcp` の場合**：**`Import from Folder...`** または **`Import .dcp Files...`** から直接読み込めます。

### Nikon Z8 / Z9 専用：暗部の色かぶり・ブラックレベル異常の自動検出＆ロスレス修復

![Nikon Z8 ブラックレベル修復](docs/images/nikon-bl-fix.png)

- **「ブラックレベル異常」とは？**
  Nikon Z8 / Z9 の特定 ISO では、RAW データ内の「最も暗い黒の基準値」がごくわずかにズレることがあり、R/G/B 画素ごとにズレ方が不均一になります。明るい写真では目立ちませんが、**ブラックウォーター、ナイトダイブ、黒抜き背景**などの写真を Lightroom でシャドウ持ち上げやノイズ除去すると、**不自然な緑・マゼンタの色かぶりや暗部の段差・カラーノイズ**として浮き出てきます。
- **`rawpicker` が自動で対策**：
  - グリッド一覧で該当ファイルを自動検出し、アンバー色の `Z8 BL` バッジで警告。目視で探す手間が不要です。
  - ビューアー上で即座に補正表示でき、単体書き出し・一括書き出し、または `Move Picked` 実行時に**ビット一致ロスレス修復済み `.NEF`**（元ファイルは残したまま、EXIF・ピクチャーコントロール・埋め込みプレビューを完全保持）を出力できるため、Lightroom で暗部をいじる前に安全に修復できます。

### 旅行中のクラウドバックアップ（Google Drive）

クルーズ船やホテルの Wi-Fi に繋いだら、右上 `···` メニューの `Backup to Google Drive...` からフォルダ全体または採用分だけを個人の Google Drive へバックアップできます。

- EXIF 撮影日に基づき自動で日付フォルダ分け（`<バックアップ先>/<年>/<YYYY-MM-DD>/<ファイル名>`）。
- SHA-256 重複チェックとアップロード後検証により、回線が切れても重複なしで再開可能。
- 最小権限（`drive.file`）で動作し、ローカルの写真フォルダへは一切書き込みません。

---

## 自分のカメラは対応している？

`rawpicker` は `.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF` の 5 拡張子をスキャンして開きます。主流のロスレス／圧縮 RAW は GPU 高速現像で直接表示され、その他の対応機種も内蔵フォールバックエンジンで現像されます。未対応の特殊圧縮形式は自動的に埋め込み JPEG プレビューへ安全にフォールバックし、閲覧と選別を続行できます。

| メーカー＆形式 | 主な対応機種 | 選別体験・純正対応機能 | 既知の制限・フォールバック |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z ミラーレス**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` 等<br>**一眼レフ**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3`/`D700`/`D300` 等 | 12/14-bit ロスレス＆ロッシー高速デコード、Z/一眼レフ純正 AF 枠＆合焦状態、`.dcp`＆NX Studio `.cube` 自動適用、Z8/Z9 暗部ブラックレベル自動検出＆ロスレス修復、マクロ仕様内蔵（`Z MC 50`/`105` 等） | 高効率 RAW（`HE` / `HE*`）は高速デコード対象外のため、フォールバックまたは埋め込み JPEG 表示となります |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` 等<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | ロスレス圧縮・非圧縮 16-bit・ARW2 高速デコード、精密 AF 枠＆実効 F 値取得、`CreativeStyle` 連動 `.dcp`、`FE 90mm`/`50mm` マクロ仕様内蔵 | 旧機種 `DSC-R1` は非圧縮高速経路の対象外で、内蔵フォールバックで処理されます |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M ミラーレス**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS 一眼レフ**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、Kiss / Rebel 等 | CR2・CR3 ロスレス高速デコード、複数合焦点の統合 AF 枠、`PictureStyle` 連動 `.dcp`、`RF 100mm`/`EF 100mm` マクロ仕様内蔵 | `C-RAW`（ロッシー圧縮）は高速デコード対象外のため、フォールバックまたは埋め込み JPEG 表示となります |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT ミラーレス**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` 等<br>**フォーサーズ一眼**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit ロスレス＆12-bit Packed 高速デコード、純正 AF ターゲット、`.dcp` 対応、マクロ実効 F 値推定、`M.Zuiko 90mm`/`60mm`/`30mm` マクロ仕様内蔵 | 非 2×2 Bayer や未対応形式は埋め込み JPEG プレビューへ安全にフォールバックします |

---

## よく使うショートカット

| ショートカット | 動作 |
| --- | --- |
| `P` または `S` | **Pick（採用）** マーク（再押下で解除） |
| `X` | **Reject（除外）** マーク（再押下で解除） |
| `U` | マーク解除（Unmarked） |
| `G` / `Enter` | グリッド表示（Grid）と 1 枚表示（Detail）の切り替え |
| `←` / `→`（または `A` / `D`） | 前の写真／次の写真 |
| `Space` または `Z` | AF 枠を中心に `Fit` と `100%` を瞬時に切り替え |
| `H` | フォーカス鮮鋭度ヒートマップの表示切替 |
| `F` | 純正 AF 枠／`MF` バッジの表示切替 |
| `C` | 14-bit RAW 白飛び・黒つぶれ警告の表示切替 |
| `R` | GPU RAW 現像とカメラ埋め込み JPEG の比較切替 |
| `0` / ホイール / ピンチ | Fit にリセット ／ 連続ズーム（`100%` スナップ付き） |

<details>
<summary>すべてのショートカット（段階ズーム・グリッド移動）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓` で選択セルを移動、`Enter` で Detail View を開きます。
- **Detail View ズーム段階**：`Ctrl`/`Cmd` + `+`/`=` で 1 段階拡大、`Ctrl`/`Cmd` + `-` で 1 段階縮小（`6.25%` – `400%`）。ホイール／トラックパッドピンチは `100% ±3%` スナップ付き連続指数ズームです。

</details>

---

## ダウンロードとインストール

**[GitHub Releases 最新版ページ](https://github.com/jyuny1/rawpicker/releases/latest)** からビルド済みバイナリをダウンロードできます：

- **Windows（64-bit）**：最新リリースの Windows 用 `.zip`（または実行ファイル）をダウンロードしてそのまま起動できます。Vulkan または DirectX 12 対応 GPU ドライバーが必要です。
- **macOS（Apple Silicon & Intel Universal）**：`rawpicker-macos-universal.dmg` を開き、`rawpicker.app` をアプリケーションフォルダへドラッグします。
  - **初回起動時の注意**：初回起動時に Gatekeeper でブロックされた場合は **システム設定 → プライバシーとセキュリティ → このまま開く** を選択するか、`xattr -cr /Applications/rawpicker.app` を実行してください。署名破損を防ぐため `rawpicker.app` 内部のファイルは変更しないでください。
- **Linux**：下記の開発者セクションを参考にソースからビルドしてください。

---

## 高度な設定＆開発者向け情報

<details>
<summary>発色合わせ：Adobe `.dcp` インポート＆Nikon NX Studio `.cube` LUT 抽出</summary>

### Adobe `.dcp` カメラプロファイルのインポート
- **アプリ内インポート（推奨）**：上部の `Profile: Import...` または `··· → Manage DCP Profiles...` を開くと、ローカルの Adobe CameraRaw / Adobe DNG Converter フォルダを自動検出し、任意の `.dcp` ファイル／フォルダも再起動なしで即時反映できます。
- **コマンドラインからのインポート**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
プロファイル配置先および環境変数 `RAWPICKER_PROFILES` の詳細は [`docs/dcp-library.md`](docs/dcp-library.md) を参照してください。

### Nikon NX Studio `.cube` 3D LUT の作成
`clut_tool` で任意の Nikon NX Studio ピクチャーコントロールを `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` パッチ、`shaper_gamma=2.2`）として抽出できます：
1. テンプレート NEF から HALD CLUT `.NEF` を生成：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. Nikon NX Studio で `<hald.NEF>` を開き、目的のピクチャーコントロールを適用して非圧縮 8-bit または 16-bit RGB `.tif` で書き出します。
3. `.cube` ファイルを抽出：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. `<PictureControlName>.cube` を `profiles/`（または `RAWPICKER_PROFILES`）に配置すると、各 NEF の `PictureControlName` / `PictureControlBase` に自動適用されます。

</details>

<details>
<summary>Google Drive 個人 OAuth 設定＆ローカルデータ保存先</summary>

### Google Drive OAuth 初期設定
1. Google Cloud Console でプロジェクトを作成し **Google Drive API** を有効化します。
2. **デスクトップ アプリ** 型の OAuth クライアントを作成し JSON ファイルをダウンロードします。
3. バックアップ画面で `Import Client JSON...` → `Sign in with Google` をクリックし、標準ブラウザと `127.0.0.1` ループバック経由で認証します。
4. 最小権限 `drive.file` スコープのため、`rawpicker` からアップロードしたファイルのみが重複チェック対象になります。

### ローカルデータ保存先（写真フォルダには一切書き込みません）
- **トリアージ保存先**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（`XDG_DATA_HOME` 設定時はそちらを優先）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` または `~/.local/share/rawpicker/triage/`
- **Google Drive トークン＆ハッシュキャッシュ**（Unix では `0o600` 保護）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` または `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>開発者向け：純 Rust アーキテクチャ、CLI ツール一覧、ソースからのビルド</summary>

### 純 Rust 高速デコーダー＆GPU パイプライン
- **デコード層（`src/decode/`）**：独自実装の `fast_nef.rs`（12/14-bit ロスレス単一／連続マルチストリップ＆ロッシー）、`fast_arw.rs`（512×512 Rayon 並列タイル LJPEG・16-bit 非圧縮・ARW2）、`fast_cr2.rs`（64-bit SWAR アンスタッフィング LJPEG）、`fast_cr3.rs`（ゼロコピー ISOBMFF＋64-bit Rice 並列 CRX）、`fast_orf.rs`（12/14-bit ロスレス＆12-bit Packed MSB32）、その他は `rawler 0.8` フォールバック。
- **GPU 現像（`src/gpu_raw/`）**：純 Rust + `wgpu` 共有デバイス・ゼロリードバック設計。Tier 1 VRAM Slot Ring（16-bit Bayer＋`Rgba16Float` ミップマップ `L1..L5`）、Tier 2 CPU デコード LRU＆方向適応先読み、1:1 5×5 MHC ROI デモザイク、`Order::G` リニア Bayer GPU ヒートマップ（`src/focus_gpu.rs`）、CIE 1960 UCS（Robertson）WB 演算（`src/wb.rs`）。
- **メタデータ解析（`src/meta/`）**：純 Rust TIFF/EXIF/ISOBMFF/MakerNote パーサー（Nikon `AFInfo2`＆Multi-CAM 3500DX/FX 51 点グリッド、Sony `0x2027`/`0x2037`/`0x202A`・`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、Olympus サブ IFD・`FocalPlaneDiagonal`）。

### バイナリ一覧

| バイナリ | ソース | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | ネイティブ `eframe`/`egui` + `wgpu` RAW ビューアー＆選別 GUI（既定バイナリ、`[folder_or_raw_path]` 対応） |
| `focus_map` | `src/bin/focus_map.rs` | バッチ CLI フォーカス解析ツール（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 生成（`generate`）＆ `.cube` 抽出（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` インポーター＆ `index.tsv` ビルダー |

### ソースからのビルド（Windows / macOS / Linux）

Rust ツールチェーン（`cargo` / `rustc`）および `wgpu` 対応 GPU ドライバー（Vulkan / DX12 / Metal）が必要です：

```bash
cargo build --release --bin rawpicker
```

- 出力先：`target/release/rawpicker`（Windows は `target\release\rawpicker.exe`）。
- `--features mcp` を付けると `egui_mcp` 自動操作・スクリーンショット機能が有効になります。
- **WSL2 / Linux から Windows へのクロスコンパイル**：
  ```bash
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
  cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker
  ```

</details>

---

## 謝辞・参考資料

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）— Nikon Z8/Z9 各 CFA チャンネルのブラックレベル `-1 LSB` ノッチ検出・修復アルゴリズム。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）— Nikon ロスレス Huffman コーデックおよび NEF TIFF/SubIFD 再エンコード設計。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` フォーカスポイント可視化のデザイン参考。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — 2 キー選別ワークフローと非対称先読み設計の参考。
- 使用主要クレート：[`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster)、[`rfd`](https://crates.io/crates/rfd)。

---

## ライセンス

GNU General Public License v3.0 以降（`GPL-3.0-or-later`）の下で公開されています。詳細は [`LICENSE`](LICENSE) および [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) を参照してください。
