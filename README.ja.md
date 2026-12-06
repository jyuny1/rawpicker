# rawpicker

[繁體中文](README.md) | [English](README.en.md) | **日本語**

### 1日300枚超・1回のダイビング旅行で3,300枚以上——膨大なRAW写真のセレクト、Lightroomの前にサクッと終わらせませんか？

ダイビングから戻ったあと、SDカードに詰まった何百枚・何千枚ものそっくりな連写RAWを前に、どこから手を付ければよいか迷うことはありませんか？ Lightroomに読み込まないとピントや暗部の余裕が分かりづらい一方で、すべて読み込むとPCが重くなり、カタログも不要な写真で膨れ上がってしまいます。`rawpicker`をお使いいただければ、**読み込み不要・カタログ不要・元フォルダは100%非破壊**のまま、「目にしっかりピントが合っている1枚」「現像で十分に救える1枚」を迷わず見極め、本当に残したいカットだけをLightroomへ渡せます。

**Windows & macOS ネイティブ動作** ｜ **Nikon / Sony / Canon / OM SYSTEM 対応** ｜ **元フォルダ完全読み取り専用**

👉 **[最新版をダウンロード（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [お使いのカメラは対応していますか？](#お使いのカメラは対応していますか) · [よく使うショートカット](#よく使うショートカット)

> **3ステップで数千枚からベストカットを厳選**：`1.` 写真フォルダをドラッグ＆ドロップ → `2.` `Space`キーでAF枠の位置を100%拡大してピント確認、`P`で採用／`X`で除外 → `3.` `Move Picked`で採用RAWだけを`_Picked_RAWs/`にまとめ、そのフォルダだけLightroomへ読み込めます。

![rawpicker ビュー画面](docs/images/detail-view.png)

---

## 写真が多すぎて選びきれない——フォルダ閲覧やLightroomだけでは大変な理由

1日3〜4本潜るダイビング旅行やダイブクルーズでは、1日で300枚超、旅行全体では3,300枚以上のRAWが溜まることも珍しくありません。セレクト作業に時間がかかってしまう本当の理由は操作の遅さではなく、**「どれも似たサムネイルばかりで、どれを残すべきか判断がつかないこと」**にあります。

- **Finderやエクスプローラーで選ぶ場合**：RAWのページ送りが重く、AF枠も表示されないうえ、見えているのは青かぶりした圧縮プレビューばかりです。「目にピントが来ているか」「暗部を持ち上げて使えるか」が分からず、お気に入りの1枚を誤って消してしまったり、不安で全部残してしまいがちです。
- **すべてLightroomに読み込んでから選ぶ場合**：セレクトを始める前に数千枚の読み込みとプレビュー生成を待つ必要があり、ピンボケや浮遊物（マリンスノー）が写り込んだボツ写真までカタログに残ってしまうため、あとからの整理に余計な手間がかかります。

`rawpicker`はその両方の手間を取り除き、**Lightroomへ読み込む前の「残す／外す」の判断をスピーディーかつ正確に進められる**ように設計しています。

| セレクトで手が止まるポイント | OSのフォルダ閲覧<br>（Finder / エクスプローラー） | すべてLightroomに読み込んで選別 | 先に `rawpicker` で選別し、<br>採用分だけLightroomへ |
| --- | --- | --- | --- |
| **何百〜何千枚を開くまでの待ち時間** | RAW非対応やサムネイル生成が遅く、連写送りがカクつきがち | カタログ作成・全ファイル読み込み・プレビュー待ちが発生 | フォルダをドラッグ＆ドロップするだけ。ヘッダー読み込みで即サムネイル＆EXIF表示 |
| **そっくりな連写から、本当にシャープな1枚を見抜く** | カメラのAF枠が出ず、毎回手動で拡大して目を探す必要がある | 既定では各社純正AF枠も鮮鋭度ヒートマップも非表示 | 4メーカー純正AF枠を表示、`Space`でピント位置を即100%拡大、`H`で鮮鋭度ヒートマップを表示 |
| **暗く青かぶりした水中写真が救えるか判断する** | 埋め込みJPEG頼みで、暗部の残り具合や白飛びの境界が読みづらい | 全読み込みが終わるまで現像モジュールで試し調整できない | 本物のRAWをリアルタイム現像。選別中に色温度・露出を試し調整でき、`C`で白飛び・黒つぶれを確認 |
| **整理ミスやカタログ肥大への不安** | 手動コピーはペアJPGやサイドカーの取りこぼしが起きやすい | 数千枚のボツ写真がカタログを圧迫し、後から削除し直す手間がかかる | 選別マークは外部保存で元フォルダは完全非破壊。`Move Picked`（Undo対応）で採用分だけ集約 |
| **最も向いている用途** | 1枚だけ中身を確認するとき | 本格的な現像・色作り・最終仕上げ | **ダイビング後の一次セレクト：根拠を持って迷わず絞り込む** |

---

## 枚数が多くても迷わない——4ステップの高速セレクト手順

### 1. まずは「開く・めくる」の待ち時間をゼロに：読み込み不要＆元フォルダ非破壊

![グリッド高速閲覧](docs/images/grid-view.png)

- **カードからそのまま一覧表示**：その日のダイビングフォルダをウィンドウへドラッグ＆ドロップするだけで、ヘッダー情報から全RAWのサムネイルと撮影設定をすぐに展開できます。
- **未判断のカットだけに集中**：撮影時刻やファイル名で並べ替えられ、`All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue`をワンクリックで絞り込めます。途中で休憩しても、あとから迷わず続きに戻れます。
- **100%読み取り専用の安心設計**：`Pick` / `Reject`のマーク情報はOSのアプリデータ領域に保存されるため、**SDカードや元の写真フォルダに余計なファイルを作ったり、元データを書き換えたりすることは一切ありません**。

---

### 2. 連写のどれが一番シャープ？ピント位置へ一発100%拡大＋ヒートマップで即判断

![フォーカス鮮鋭度ヒートマップ](docs/images/focus-heatmap.png)

うねりの中でのマクロ撮影や動きの速い魚では被写界深度が1 mm未満になり、20枚連写してもサムネイル上はすべて同じに見えながら、目にジャスピンが来ているのは1〜2枚だけということがよくあります。

- **カメラが狙った位置をそのまま確認**：Nikon / Sony / Canon / OM SYSTEMの純正AF枠に加えて、マニュアルフォーカス（`MF`）やピンボケ（`OOF`）状態もひと目で確認できます。
- **`Space`キー1回でピント位置を等倍チェック**：1枚ずつ手動で拡大して目を探す必要はありません。`Space`または`Z`キーを押すだけでAF枠を中心に一発で`100%`拡大でき、そのまま矢印キーで次のカットへ送って連写比較できます。
- **迷ったら鮮鋭度ヒートマップ（`[H]`）**：肉眼では僅差の2枚で迷ったときも、`H`キーを押すだけでピントのピークが生き物の目にあるのか背後のサンゴに抜けているのかが直感的に分かります。
- **水中マクロ光学＆回折チェック（`Optics Performance`）**：
  - 水中屈折率（`n = 1.333`）をもとに、**実効F値**・**撮影距離**・**撮影倍率**・**被写界深度**を自動算出します。水中クローズアップレンズ用の`Diopter`（`+5` / `+10` / `+15` / `+20`）切り替えも備えています。
  - 3段階の回折ゲージにより、`100%`等倍・`4K`モニター・`スマホ／SNS`それぞれの基準で絞り込みによる回折ボケが出ていないかすぐ確認できます。ボツ写真の選別だけでなく、次のダイビングでのF値見直しにもお役立ていただけます。

---

### 3. 暗くて青かぶりした水中カット、現像で救える？セレクトしながら2秒で試し調整

![パイプライン・カラーメニュー](docs/images/pipeline-menu.png)

水中で撮ったRAWはそのままでは青緑かぶりやアンダー露出になりやすく、ストロボが近いと白砂や白いウミウシが白飛びしがちです。「Lightroomなら直せるかもしれない」と迷って保留カットを大量に残してしまうことも多いのではないでしょうか。

- **2秒で現像の余地をチェック**：右側の`Tone`パネルでは、色温度（`2000K`–`50000K`）、露出、コントラスト、ハイライト、シャドウ、白・黒レベルを本物の14-bit RAW上でリアルタイムに試し調整できます。暗部のディテールが残っているか、色味がきれいに戻るかをその場で確かめてから、迷わず`P` / `X`を決められます。
- **14-bit 白飛び・黒つぶれ警告（`[C]`）**：`C`キーを押すだけで、情報が飛んでいる箇所（赤）と黒つぶれしている箇所（青）を即座に表示できるため、勘に頼らず判断できます。
- **カメラ埋め込みJPEGとワンキー比較（`[R]`）**：`R`キーで「RAW現像表示」と「カメラ埋め込みJPEG」を瞬時に切り替えられます。
- **アプリ内からLightroomに近い発色を再現**：上部バーからAdobe CameraRaw / DNG Converterの`.dcp`カメラプロファイルをそのまま取り込んで切り替えられるほか、NikonではNX Studioの`.cube`プロファイルにも対応しています（手順は下記をご覧ください）。

> **Lightroomとの連携について**：`Tone`の試し調整はセレクト時の即時確認および`Export JPG`向けのものであり、**元RAWファイルの書き換えやLightroom用`.xmp`レーティング・現像設定の書き出しは行いません**。きれいな元データのままLightroomへ読み込んでいただけます。

---

### 4. 選び終わったらワンクリック整理：採用カットだけLightroomへ、または船上で即シェア

![採用 RAW の整理](docs/images/move-picked.png)

- **数千枚から採用カットだけを1フォルダに集約（`Move Picked...`）**：
  - `Picked`を付けた写真だけを`_Picked_RAWs/`サブフォルダへまとめられるため、**Lightroomには厳選したそのフォルダだけを読み込めば完了**です。読み込み時間もカタログ容量も大幅に抑えられます。
  - **移動（Move・ワンクリックで元に戻せる`Undo Move`対応）**と**コピー（Copy）**の両方に対応し、既存の`.xmp`/`.dop`サイドカーやペアの`.jpg`もまとめて整理できます。

![JPG 一括書き出し](docs/images/export-jpg.png)

- **Lightroomを開かずに現地でそのままJPG書き出し（`Export JPG`）**：
  - ダイビング直後の船上やホテルでバディへ共有したりSNSに投稿したりしたいときは、`Picked`写真に先ほど試し調整した`Tone`を反映したまま、高品質JPGへ一括書き出しできます。
  - 色空間（`sRGB` / `Display P3` / `Adobe RGB`・ICC v2自動埋め込み）、長辺リサイズ（原寸 / `3840` / `2560` / `2048` / `1920`）、シャープ適用、元RAWからのEXIF・GPS保持に対応しています。

---

## ダイビング旅行に便利なプラス機能

### Lightroomに近い発色でセレクト：アプリ内で完結する `.dcp` プロファイル取り込み＆切り替え

「Lightroom以外のビューアーだと発色が違って見えそうで不安」という方にも安心して使っていただけるよう、コマンド操作なしで使い慣れたカメラマッチング発色や自作の水中カラーチャート用`.dcp`プロファイルをアプリ内から取り込めます。

![Color Profiles (DCP) 管理画面](docs/images/dcp-import-modal.png)

1. **プロファイル管理画面を開く**：未取り込みの状態では上部バーに **`Profile: Import...`** が表示されます。クリックするだけで`Color Profiles (DCP)`画面が開きます（取り込み後も右上の **`··· → Manage DCP Profiles...`** からいつでも開けます）。
2. **お使いの環境に合わせて取り込む**（取り込み後は再起動なしで即座に反映され、既存のAdobeフォルダを変更することもありません）：
   - **Lightroom / Adobe CameraRawをお使いの場合**：ローカルのAdobeプロファイルフォルダを自動で検出します。**`Import from Adobe`** を押すだけで取り込みが完了します（対応4メーカーのみに絞るチェックボックスもご用意しています）。
   - **旅行用ノートPCにLightroomが入っていない場合**：画面内の **`Download Adobe DNG Converter`**（Adobe公式・無料、Creative Cloud契約不要）からインストールし、`Re-scan` → `Import from Adobe`の順にクリックすれば全メーカーの純正プロファイルを取得できます（取り込み完了後はDNG Converterをアンインストールしても問題ありません）。
   - **自作・サードパーティ製`.dcp`をお使いの場合**：**`Import from Folder...`** または **`Import .dcp Files...`** から直接読み込めます。

![上部バーからのカメラ DCP プロファイル切り替え](docs/images/dcp-profile-picker.png)

3. **写真を見ながらリアルタイムに発色を切り替え**：取り込み後は上部バーが **`Profile: Auto`** メニューに変わります。既定では各カメラ機種に合わせて自動適用され、Adobe StandardやCamera Standard・Vivid・Neutralなどをその場で切り替えながら比較できます。

---

### Nikon Z8 / Z9 専用：暗部の色かぶり・ブラックレベル異常の自動検出＆ロスレス修復

![Nikon Z8 ブラックレベル修復](docs/images/nikon-bl-fix.png)

- **「ブラックレベル異常」とは？**
  Nikon Z8 / Z9の特定ISOでは、RAWデータ内で「最も暗い黒の基準値」がごくわずかにズレることがあり、R/G/B画素ごとにズレ方が不均一になります。明るい写真ではほとんど目立ちませんが、**ブラックウォーター、ナイトダイブ、黒抜き写真**などをLightroomでシャドウ持ち上げやノイズ除去すると、**不自然な緑・マゼンタの色かぶりや暗部の段差・カラーノイズ**として現れることがあります。
- **`rawpicker`が自動で検出・修復します**：
  - グリッド一覧で該当ファイルを自動的に見つけ出し、アンバー色の`Z8 BL`バッジでお知らせしますので、目視で探す手間がかかりません。
  - ビューアー上で即座に補正表示できるほか、単体書き出し・一括書き出し、または`Move Picked`実行時に**ビット一致のロスレス修復済み`.NEF`**（元ファイルは残したまま、EXIF・ピクチャーコントロール・埋め込みプレビューを完全保持）を書き出せます。Lightroomで暗部を現像する前に安心して修復しておけます。

---

### 旅行中のクラウドバックアップ（Google Drive）

ダイブクルーズ船やホテルのWi-Fiに接続したら、右上`···`メニューの`Backup to Google Drive...`からフォルダ全体、または採用カットだけをご自身のGoogle Driveへバックアップできます。

- EXIFの撮影日に基づき、自動で日付フォルダ分けを行います（`<バックアップ先>/<年>/<YYYY-MM-DD>/<ファイル名>`）。
- SHA-256による重複チェックとアップロード後検証を備えているため、回線が途切れても重複なしで安全に再開できます。
- 最小権限（`drive.file`）で動作し、ローカルの写真フォルダへ書き込むことはありません。

---

## お使いのカメラは対応していますか？

`rawpicker`は`.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF`の5形式をスキャンして開けます。主流のロスレス／圧縮RAWは高速GPU現像でそのまま表示され、その他の対応機種も内蔵フォールバックエンジンで現像されます。未対応の特殊圧縮形式は自動的に埋め込みJPEGプレビューへ安全に切り替わるため、閲覧やセレクトを途切れず続けられます。

| メーカー＆形式 | 主な対応機種 | セレクト体験・純正対応機能 | 既知の制限・フォールバック |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z ミラーレス**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` など<br>**一眼レフ**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3`/`D700`/`D300` など | 12/14-bit ロスレス＆ロッシー高速デコード、Z／一眼レフ純正AF枠＆合焦状態、`.dcp`＆NX Studio `.cube`自動適用、Z8/Z9暗部ブラックレベル自動検出＆ロスレス修復、マクロ仕様内蔵（`Z MC 50`/`105`など） | 高効率RAW（`HE` / `HE*`）は高速デコード対象外のため、フォールバックまたは埋め込みJPEG表示となります |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` など<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | ロスレス圧縮・非圧縮16-bit・ARW2高速デコード、精密AF枠＆実効F値取得、`CreativeStyle`連動`.dcp`、`FE 90mm`/`50mm`マクロ仕様内蔵 | 旧機種`DSC-R1`は非圧縮高速経路の対象外となり、内蔵フォールバックで処理されます |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M ミラーレス**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS 一眼レフ**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、Kiss / Rebel など | CR2・CR3ロスレス高速デコード、複数合焦点の統合AF枠、`PictureStyle`連動`.dcp`、`RF 100mm`/`EF 100mm`マクロ仕様内蔵 | `C-RAW`（ロッシー圧縮）は高速デコード対象外のため、フォールバックまたは埋め込みJPEG表示となります |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT ミラーレス**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` など<br>**フォーサーズ一眼**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit ロスレス＆12-bit Packed高速デコード、純正AFターゲット、`.dcp`対応、マクロ実効F値推定、`M.Zuiko 90mm`/`60mm`/`30mm`マクロ仕様内蔵 | 非2×2 Bayerや未対応形式は埋め込みJPEGプレビューへ安全にフォールバックします |

---

## よく使うショートカット

| ショートカット | 動作 |
| --- | --- |
| `P` または `S` | **Pick（採用）** を付ける（もう一度押すと解除） |
| `X` | **Reject（除外）** を付ける（もう一度押すと解除） |
| `U` | マーク解除（Unmarked） |
| `G` / `Enter` | グリッド表示（Grid）と1枚表示（Detail）の切り替え |
| `←` / `→`（または `A` / `D`） | 前の写真／次の写真 |
| `Space` または `Z` | AF枠を中心に`Fit`と`100%`を瞬時に切り替え |
| `H` | フォーカス鮮鋭度ヒートマップの表示切替 |
| `F` | 純正AF枠／`MF`バッジの表示切替 |
| `C` | 14-bit RAW 白飛び・黒つぶれ警告の表示切替 |
| `R` | GPU RAW現像とカメラ埋め込みJPEGの比較切替 |
| `0` / ホイール / ピンチ | Fitにリセット ／ 連続ズーム（`100%`スナップ付き） |

<details>
<summary>すべてのショートカット（段階ズーム・グリッド移動）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓`で選択セルを移動し、`Enter`でDetail Viewを開けます。
- **Detail View ズーム段階**：`Ctrl`/`Cmd` + `+`/`=`で1段階拡大、`Ctrl`/`Cmd` + `-`で1段階縮小（`6.25%`–`400%`）します。ホイール／トラックパッドピンチは`100% ±3%`スナップ付きの連続指数ズームです。

</details>

---

## ダウンロードとインストール

**[GitHub Releases 最新版ページ](https://github.com/jyuny1/rawpicker/releases/latest)** より、お使いのOS向けのビルド済みファイルをダウンロードしてすぐにお使いいただけます。

- **Windows（64-bit）**：最新リリースのWindows用`.zip`（または実行ファイル）をダウンロードしてそのまま起動できます。VulkanまたはDirectX 12対応のGPUドライバーが必要です。
- **macOS（Apple Silicon & Intel Universal）**：`rawpicker-macos-universal.dmg`を開き、`rawpicker.app`をアプリケーションフォルダへドラッグしてください。
  - **初回起動時のご案内**：初回起動時にGatekeeperでブロックされた場合は、**システム設定 → プライバシーとセキュリティ → このまま開く** を選択するか、ターミナルで `xattr -cr /Applications/rawpicker.app` を実行してください。署名破損を防ぐため、`rawpicker.app`内部のファイルは変更しないでください。
- **Linux**：下記の開発者向け情報をご参照のうえ、ソースコードからビルドしてください。

---

## 高度な設定＆開発者向け情報

<details>
<summary>発色合わせ：Adobe `.dcp` インポート＆Nikon NX Studio `.cube` LUT 抽出</summary>

### Adobe `.dcp` カメラプロファイルのインポート
- **アプリ内インポート（推奨）**：上部の`Profile: Import...`または`··· → Manage DCP Profiles...`を開くと、ローカルのAdobe CameraRaw / Adobe DNG Converterフォルダを自動検出し、任意の`.dcp`ファイル／フォルダも再起動なしで即時反映できます。
- **コマンドラインからのインポート**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
プロファイル配置先および環境変数`RAWPICKER_PROFILES`の詳細は [`docs/dcp-library.md`](docs/dcp-library.md) をご参照ください。

### Nikon NX Studio `.cube` 3D LUT の作成
`clut_tool`を使うと、任意のNikon NX Studioピクチャーコントロールを`.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937`パッチ、`shaper_gamma=2.2`）として抽出できます。
1. テンプレートNEFからHALD CLUT `.NEF`を生成します：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. Nikon NX Studioで`<hald.NEF>`を開き、目的のピクチャーコントロールを適用して非圧縮8-bitまたは16-bit RGB `.tif`として書き出します。
3. `.cube`ファイルを抽出します：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. `<PictureControlName>.cube`を`profiles/`（または`RAWPICKER_PROFILES`）に配置すると、各NEFの`PictureControlName` / `PictureControlBase`に自動適用されます。

</details>

<details>
<summary>Google Drive 個人 OAuth 設定＆ローカルデータ保存先</summary>

### Google Drive OAuth 初期設定
1. Google Cloud Consoleでプロジェクトを作成し、**Google Drive API**を有効化します。
2. **デスクトップ アプリ**型のOAuthクライアントを作成し、JSONファイルをダウンロードします。
3. バックアップ画面で`Import Client JSON...` → `Sign in with Google`をクリックし、標準ブラウザと`127.0.0.1`ループバック経由で認証します。
4. 最小権限`drive.file`スコープのため、`rawpicker`からアップロードしたファイルのみが重複チェック対象になります。

### ローカルデータ保存先（写真フォルダには一切書き込みません）
- **トリアージ保存先**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（`XDG_DATA_HOME`設定時はそちらを優先）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` または `~/.local/share/rawpicker/triage/`
- **Google Drive トークン＆ハッシュキャッシュ**（Unixでは`0o600`保護）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` または `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>開発者向け：純 Rust アーキテクチャ、CLI ツール一覧、ソースからのビルド</summary>

### 純 Rust 高速デコーダー＆GPU パイプライン
- **デコード層（`src/decode/`）**：独自実装の`fast_nef.rs`（12/14-bitロスレス単一／連続マルチストリップ＆ロッシー）、`fast_arw.rs`（512×512 Rayon並列タイルLJPEG・16-bit非圧縮・ARW2）、`fast_cr2.rs`（64-bit SWARアンスタッフィングLJPEG）、`fast_cr3.rs`（ゼロコピーISOBMFF＋64-bit Rice並列CRX）、`fast_orf.rs`（12/14-bitロスレス＆12-bit Packed MSB32）、その他は`rawler 0.8`フォールバック。
- **GPU現像（`src/gpu_raw/`）**：純Rust + `wgpu`共有デバイス・ゼロリードバック設計。Tier 1 VRAM Slot Ring（16-bit Bayer＋`Rgba16Float`ミップマップ`L1..L5`）、Tier 2 CPUデコードLRU＆方向適応先読み、1:1 5×5 MHC ROIデモザイク、`Order::G`リニアBayer GPUヒートマップ（`src/focus_gpu.rs`）、CIE 1960 UCS（Robertson）WB演算（`src/wb.rs`）。
- **メタデータ解析（`src/meta/`）**：純Rust TIFF/EXIF/ISOBMFF/MakerNoteパーサー（Nikon `AFInfo2`＆Multi-CAM 3500DX/FX 51点グリッド、Sony `0x2027`/`0x2037`/`0x202A`・`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、OlympusサブIFD・`FocalPlaneDiagonal`）。

### バイナリ一覧

| バイナリ | ソース | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | ネイティブ`eframe`/`egui` + `wgpu` RAWビューアー＆選別GUI（既定バイナリ、`[folder_or_raw_path]`対応） |
| `focus_map` | `src/bin/focus_map.rs` | バッチCLIフォーカス解析ツール（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix`など） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF`生成（`generate`）＆`.cube`抽出（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp`インポーター＆`index.tsv`ビルダー |

### ソースからのビルド（Windows / macOS / Linux）

Rustツールチェーン（`cargo` / `rustc`）および`wgpu`対応GPUドライバー（Vulkan / DX12 / Metal）が必要です。

```bash
cargo build --release --bin rawpicker
```

- 出力先：`target/release/rawpicker`（Windowsは`target\release\rawpicker.exe`）です。
- `--features mcp`を付けると`egui_mcp`自動操作・スクリーンショット機能が有効になります。
- **WSL2 / LinuxからWindowsへのクロスコンパイル**：
  ```bash
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
  cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker
  ```

</details>

---

## 謝辞・参考資料

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）— Nikon Z8/Z9各CFAチャンネルのブラックレベル`-1 LSB`ノッチ検出・修復アルゴリズム。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）— NikonロスレスHuffmanコーデックおよびNEF TIFF/SubIFD再エンコード設計。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2`フォーカスポイント可視化のデザイン参考。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — 2キー選別ワークフローと非対称先読み設計の参考。
- 使用主要クレート：[`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster)、[`rfd`](https://crates.io/crates/rfd)。

---

## ライセンス

GNU General Public License v3.0以降（`GPL-3.0-or-later`）の下で公開されています。詳細は [`LICENSE`](LICENSE) および [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) をご参照ください。
