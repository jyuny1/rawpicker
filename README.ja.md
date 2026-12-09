# rawpicker

[繁體中文](README.md) | [简体中文](README.zh-CN.md) | [English](README.en.md) | **日本語**

### 1日300枚超、1回の旅行で3,300枚以上。Lightroom読み込み前の水中写真向けRAWセレクトツール

ダイビングのあと、メモリーカードに溜まった何百枚・何千枚もの似たような連写RAWを前に、どれを残すべきか迷ってしまうことはありませんか？ Lightroomに読み込まないとピントや暗部のディテールが分かりにくい一方で、すべて読み込むとPCの動作が重くなり、カタログも不要なカットで膨らんでしまいます。`rawpicker`なら、**読み込み不要・カタログ不要・元フォルダは100%非破壊**のまま、「目にしっかりピントが合っている1枚」「現像でしっかり救える1枚」を迷わず見極め、本当に仕上げたい写真だけをLightroomへ渡せます。

**Windows & macOS ネイティブ動作** ｜ **Nikon / Sony / Canon / OM SYSTEM 対応** ｜ **元フォルダ完全読み取り専用**

👉 **[最新版をダウンロード（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [実測ベンチマーク](#実測ベンチマークと高速化の仕組み) · [お使いのカメラは対応していますか？](#お使いのカメラは対応していますか) · [よく使うショートカット](#よく使うショートカット)

> [!IMPORTANT]
> **初回起動時のご注意（v1.3.3+ · Windows / macOS）**  
> 本プロジェクトは無料のオープンソースソフトウェアであり、配布バイナリは GitHub Actions 上で公開ビルドされていますが、商用コード署名／公証はまだ行っていません。そのため**初回起動時のみ**OSのセキュリティ警告が表示されます（一度許可すれば次回以降は通常どおり起動します）：
> - **Windows（SmartScreen）**：「Windows によって PC が保護されました」と表示されたら、**「詳細情報（More info）」→「実行（Run anyway）」** をクリックしてください（または `rawpicker.exe` を右クリック → **プロパティ** → 下部の **「許可する（Unblock）」** にチェック）。
> - **macOS（Gatekeeper）**：`rawpicker.app` を「アプリケーション」フォルダへ入れて初回起動を試したあと、**システム設定 → プライバシーとセキュリティ** の下部から **「このまま開く（Open Anyway）」** をクリックするか、ターミナルで `xattr -cr /Applications/rawpicker.app` を実行してください。

![rawpicker ビュー画面](docs/images/detail-view.png)

## 枚数が多くても迷わない、4ステップのセレクトフロー

### 1. 読み込み不要ですぐ閲覧：フォルダをドラッグ＆ドロップ、元フォルダ非破壊

![Welcome画面（RAWフォルダを開く・ドラッグ＆ドロップ）](docs/images/welcome.png)

![グリッド高速閲覧](docs/images/grid-view.png)

- **カードからそのまま一覧表示**：その日に撮った写真フォルダをウィンドウへドラッグ＆ドロップするだけで、ヘッダー情報から全RAWのサムネイルと撮影設定が一覧表示されます。
- **未判断のカットだけに集中**：撮影時刻やファイル名で並べ替えでき、`All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue`をワンクリックで絞り込めます。途中で休憩しても、迷わず続きから再開できます。
- **100%読み取り専用の安心設計**：`Pick` / `Reject`のマーク情報はOSのアプリデータ領域に保存されるため、**メモリーカードや元の写真フォルダに余計なファイルを作成したり、元データを書き換えたりすることはありません**。

---

### 2. 連写の中で一番シャープな1枚を、ワンキー等倍確認＋ヒートマップで見極め

![ピント位置の100%等倍確認とPick／Rejectマーク](docs/images/focus-zoom-100.png)

![フォーカス鮮鋭度ヒートマップ](docs/images/focus-heatmap.png)

うねりの中でのマクロ撮影や動きの速い魚では被写界深度が1 mm未満になり、20枚連写してもサムネイル上はどれも同じように見えて、実際に目にしっかりピントが合っているのは1〜2枚だけ、ということがよくあります。

- **カメラがピントを合わせた位置をそのまま表示**：Nikon / Sony / Canon / OM SYSTEMの純正AF枠に加え、マニュアルフォーカス（`MF`）や非合焦（`OOF`）の状態もひと目で確認できます。
- **`Space`キー1回で等倍チェック、`P`で採用・`X`で除外**：1枚ずつ手動で拡大して目を探す手間は不要です。`Space`または`Z`キーを押すだけでAF枠を中心に`100%`拡大でき、そのまま矢印キーで次々と送りながら`P`（採用）・`X`（除外）でテンポよく仕分けられます。
- **迷ったときは鮮鋭度ヒートマップ（`[H]`）**：肉眼では差が分かりにくい2枚で迷ったときも、`H`キーを押すだけでピントのピークが生き物の目にあるのか、背後のサンゴに抜けているのかが直感的に分かります。
- **水中マクロ光学・回折チェック（`Optics Performance`）**：
  - 水中屈折率（`n = 1.333`）をもとに、**実効F値**・**撮影距離**・**撮影倍率**・**被写界深度**を自動算出します。水中クローズアップレンズ用の`Diopter`（`+5` / `+10` / `+15` / `+20`）切り替えにも対応しています。
  - 緑／黄／赤の3段階回折ゲージは、お使いのカメラの画素ピッチをもとに`100%`等倍での回折状態（`Clear`／`Softening`／`Soft`）をひと目で示します。ゲージにカーソルを合わせると、エアリーディスク径に加え、`100%`・`4K`・`Phone/Web`各出力サイズごとの回折限界と解像評価も確認でき、不要カットの見極めだけでなく次のダイビングでのF値調整にも役立ちます。

![水中マクロ光学と3段階回折ゲージのツールチップ](docs/images/optics-diffraction.png)

---

### 3. 暗く青かぶりした水中写真も、セレクトしながらその場で現像できるか確認

![パイプライン・カラーメニュー](docs/images/pipeline-menu.png)

水中で撮ったRAWはそのままでは青緑かぶりや露出アンダーになりやすく、ストロボが近いと砂地や白いウミウシが白飛びしがちです。「Lightroomなら救えるかもしれない」と迷って、判断を保留したカットを大量に残してしまうことも多いのではないでしょうか。

- **RAWデータ本体でその場チェック**：右側の`Tone`パネルでは、色温度（`2000K`〜`50000K`）、露出、コントラスト、ハイライト、シャドウ、白・黒レベルを14-bit RAWデータ上でリアルタイムに仮調整できます。暗部のディテールが残っているか、色味が自然に戻るかをその場で確かめてから、迷わず採用（`P`）・除外（`X`）を決められます。
- **14-bit 白飛び・黒つぶれ警告（`[C]`）**：`C`キーを押すだけで、階調が飛んでいる箇所（赤）と黒つぶれしている箇所（青）を表示できるため、感覚に頼らず正確に判断できます。
- **カメラ埋め込みJPEGとのワンキー比較（`[R]`）**：`R`キーで「RAW現像表示」と「カメラ埋め込みJPEG」をすばやく切り替えられます。
- **カメラプロファイル（`.dcp`）とカスタム3D LUT（`.cube`）はオプション対応（初期設定オフ）**：`Camera Matching DCP`および`3D LUT`は**初期設定ではオフ**になっており、プロファイルなしでもセレクト作業やピント確認に支障はありません。Lightroomの発色再現や好みのカラーグレーディングを確認したい場合は、上部バーから純正／Adobeの`.dcp`（RAWのEXIFに記録されたカメラプロファイルを自動適用）や、任意の標準sRGBクリエイティブ`.cube` LUT（全メーカー対応・`DCP + sRGB LUT`重ね掛け対応）、カメラ専用`[RAW]` `.cube` LUTを取り込んで選択でき、選択状態は再起動後も記憶されます（手順は下記をご覧ください）。

> **Lightroomとの連携について**：`Tone`の仮調整はセレクト時の確認および`Export JPG`書き出し用のものであり、**元RAWファイルの書き換えやLightroom用`.xmp`レーティング・現像設定の書き出しは行いません**。元データを一切変更せず、そのままの状態でLightroomへ読み込めます。

---

### 4. 選び終わったらワンクリックで整理：採用カットだけLightroomへ、または船上からすぐ共有

![採用RAWを_Picked_RAWs/へ整理](docs/images/move-picked.png)

- **数千枚から採用カットだけを1フォルダへまとめる（`Move Picked...`）**：
  - `Picked`を付けた写真だけを`_Picked_RAWs/`サブフォルダへまとめられるため、**Lightroomには厳選したフォルダだけを読み込めば済みます**。読み込み時間もカタログ容量も大幅に抑えられます。
  - **移動（Move・ワンクリックで元に戻せる`Undo Move`対応）**と**コピー（Copy）**の両方に対応しており、既存の`.xmp`/`.dop`サイドカーや同時記録の`.jpg`もまとめて整理できます。

![JPG 一括書き出し](docs/images/export-jpg.png)

- **Lightroomを開かずに現地ですぐJPG書き出し（`Export JPG`）**：
  - ダイビング後の船上やホテルでバディへ共有したりSNSに投稿したりしたいときは、採用した（`Picked`）写真に先ほど調整した`Tone`を反映したまま、高画質JPEGへ一括書き出しできます。
  - 色空間（`sRGB` / `Display P3` / `Adobe RGB`・ICC v2自動埋め込み）、長辺リサイズ（原寸 / `3840` / `2560` / `2048` / `1920`）、シャープネス適用、元RAWからのEXIF・GPS保持に対応しています。

---

## 写真が多すぎて選びきれない？ Finderやエクスプローラー、Lightroomだけでは大変な理由

1日に3〜4本潜るダイビング旅行やダイブクルーズでは、1日で300枚超、旅行全体では3,300枚以上のRAWが溜まることも珍しくありません。セレクト作業に時間がかかってしまう本当の理由は操作の遅さではなく、**「どれも似たサムネイルばかりで、どれを残すべきか判断がつかないこと」**にあります。

- **Finderやエクスプローラーで選ぶ場合**：RAWのコマ送りが重く、AF枠も表示されないうえ、見えているのは青かぶりした埋め込みJPEGプレビューだけです。「目にピントが合っているか」「暗部を持ち上げて使えるか」が分かりにくく、大切な1枚を誤って消してしまうか、不安から結局すべて残してしまいがちです。
- **すべてLightroomに読み込んでから選ぶ場合**：選別を始める前に、数千枚分の読み込みとプレビュー生成を待つ必要があります。さらに、ピンボケや浮遊物（マリンスノー）が写り込んだ不要なカットまでカタログに残り、あとから整理し直す手間もかかります。

`rawpicker`を使えば、その両方の手間を省き、**Lightroomへ読み込む前の「残す／外す」の判断を迷わずスピーディーに進められます**。

| セレクトで手が止まるポイント | OSのフォルダ閲覧<br>（Finder / エクスプローラー） | すべてLightroomに読み込んで選別 | 先に`rawpicker`で選別し、<br>採用分だけLightroomへ |
| --- | --- | --- | --- |
| **大量の写真を開くまでの待ち時間** | RAW非対応やサムネイル生成が遅く、コマ送りがカクつきがち | カタログ作成・全ファイル読み込み・プレビュー待ちが発生 | フォルダをドラッグ＆ドロップするだけ。ヘッダーからサムネイルとEXIFを読み込み（実測キャッシュ時 < 0.3 ms/枚）、読み込み不要 |
| **似たような連写から、本当にシャープな1枚を見極める** | カメラのAF枠が出ず、毎回手動で拡大して目を探す必要がある | 標準では各社純正AF枠も鮮鋭度ヒートマップも非表示 | 4メーカー純正AF枠を表示、`Space`でピント位置を100%拡大、`H`で鮮鋭度ヒートマップを表示 |
| **暗く青かぶりした水中写真が現像で救えるか判断する** | 埋め込みJPEG頼みで、暗部のディテールや白飛びの境界が分かりづらい | 全読み込みが終わるまで現像モジュールで調整を試せない | 埋め込みJPEGではなくRAWデータ本体をリアルタイム現像。色温度や露出をその場で試せ、`C`で白飛び・黒つぶれを確認 |
| **ファイル整理のミスやカタログ肥大への不安** | 手動コピーは同時記録のJPEGやサイドカーの取りこぼしが起きやすい | 数千枚の不要な写真がカタログを圧迫し、あとから削除し直す手間がかかる | 選別マークは外部保存で元フォルダは完全非破壊。`Move Picked`（Undo対応）で採用分だけをまとめて整理 |
| **最も向いている工程** | 1枚だけ中身を確認するとき | 本格的な現像・色作り・最終仕上げ | **ダイビング後の一次セレクト：根拠を持って迷わず絞り込む** |

---

## ダイビング旅行に役立つ便利機能

### Lightroomの発色再現とカスタム3D LUT：アプリ内で`.dcp`・`.cube`を取り込み（初期設定オフ）

> **なぜDCPと3D LUTは初期設定でオフなのか？**  
> `rawpicker`では**`Camera Matching DCP`および`3D LUT`を初期設定でオフ**にしています（サードパーティ製`.dcp`や`.cube`ファイルも同梱していません）。ピント確認や選別といった本来のセレクト作業には必須ではないため、プロファイルなしでもそのまま閲覧・選別できます。Lightroomの発色再現や水中向け・好みの3D LUTを使いたい場合は、アプリ内から取り込むだけで有効になり、上部バーや右上の`···`メニューからいつでもオン／オフを切り替えられます。

コマンド操作は不要です。アプリ内から次の手順で取り込んで切り替えられます：

![Color Profiles (DCP) 管理画面](docs/images/dcp-import-modal.png)

1. **DCPプロファイル管理画面を開く**：プロファイルを取り込む前は、上部バーに **`DCP: Import...`** が表示されます。クリックするだけで`Color Profiles (DCP)`画面が開きます（取り込み後も右上の **`··· → Manage DCP Profiles...`** からいつでも開けます）。
2. **お使いの環境に合わせて`.dcp`を取り込む**（取り込み後は再起動なしで反映され、既存のAdobeフォルダを変更することもありません）：
   - **Lightroom / Adobe Camera Rawをお使いの場合**：ローカルのAdobeプロファイルフォルダを自動で検出します。**`Import from Adobe`** を押すだけで取り込みが完了します（対応4メーカーのみに絞るチェックボックスも利用できます）。
   - **旅行用ノートPCにLightroomが入っていない場合**：画面内の **`Download Adobe DNG Converter`**（Adobe公式・無料、Creative Cloud契約不要）からインストールし、`Re-scan` → `Import from Adobe`の順にクリックすれば純正プロファイルを取得できます（取り込み完了後はDNG Converterをアンインストールしても問題ありません）。
   - **自作・サードパーティ製`.dcp`をお使いの場合**：**`Import from Folder...`** または **`Import .dcp Files...`** から直接読み込めます。

![上部バーからのカメラ DCP プロファイル切り替え](docs/images/dcp-profile-picker.png)

3. **写真を見ながらリアルタイムにカメラDCP発色を切り替え**：取り込み後は、上部バーの **`DCP`** メニューがRAWファイルのEXIFに記録されたカメラプロファイル（Nikon `Picture Control`／Sony `Creative Style`／Canon `Picture Style`／Olympus & OM SYSTEM `Picture Mode`）を自動で一致させ、適用中のプロファイル名をそのまま上部バーに表示します（`DCP: Standard`、`DCP: FL`、`DCP: Natural` など）。`Off`／`Match Camera EXIF`／機種別の手動切替をいつでも選べます。

![上部バーからの .cube 3D LUT 取り込みと切り替え](docs/images/lut-picker.png)

4. **標準sRGBクリエイティブ`.cube` LUTやカメラ専用`[RAW]` LUTを適用**：上部バーの **`LUT: Off`** → **`Import .cube LUT...`**（または **`Open LUT Folder...`** にまとめて配置して **`Rescan LUTs`**）から、任意の標準3D `.cube` LUT（全カメラ対応・DCPまたはリニアマトリクスに重ね掛け、`Export JPG`にも反映）やカメラ専用`[RAW]` `.cube` LUT（例：Nikon Z8の`NX_Studio.cube`、別カメラ機種では自動的にバイパス）を取り込めます。初期設定は`LUT: Off`で分かりにくい`Auto`モードはなく、選択した`.cube` LUTは再起動後も記憶されます。
   - **`DCP`と`LUT`を同時に選んだときの挙動**：
     - **DCP + 標準sRGBクリエイティブLUT（`profiles/luts/*.cube`）→ 2段階の重ね掛け**：第1段階でDCPのカメラ色再現・トーンカーブを適用してsRGBに変換し、第2段階で3D LUTを重ね掛けします（ライブ表示と`Export JPG`は完全一致）。上部バーの **`DCP:`** と **`LUT:`** はどちらも有効表示のまま個別に切り替えられます。

       ![DCP と標準 sRGB 3D LUT の2段階重ね掛け](docs/images/dcp-lut-stack.png)

     - **DCP + カメラ専用`[RAW]` LUT（`profiles/luts/<Vendor>/<Model>/*.cube`）→ `[RAW]` LUTが優先しDCPを一時バイパス**：`[RAW]` LUTはホワイトバランス後のカメラRAW信号から直接sRGBへ変換するため、第1段階のDCPは一時的にバイパスされます（上部バーの **`DCP:`** はグレー表示となりホバー時に理由を表示、DCP設定自体は保持）。別カメラ機種の写真に切り替えると`[RAW]` LUTが自動バイパスされて元のDCPがそのまま適用され、`[RAW]` LUT有効時にDCPを明示選択すると`LUT`が自動で`Off`に切り替わります。

       ![カメラ専用 RAW LUT 有効時に DCP を一時バイパスしている状態](docs/images/dcp-lut-raw-bypass.png)

---

### Nikon Z8 / Z9 専用：暗部の色かぶり・ブラックレベル異常の自動検出とロスレス修復

![Nikon Z8 ブラックレベル修復](docs/images/nikon-bl-fix.png)

- **「ブラックレベル異常」とは？**
  Nikon Z8 / Z9の特定のISO感度では、RAWデータ内で「最も暗い黒の基準値」がごくわずかにズレることがあり、R/G/B画素ごとにズレ方が不均一になります。明るい写真ではほとんど目立ちませんが、**ブラックウォーター、ナイトダイブ、黒抜き写真**などをLightroomでシャドウの持ち上げやノイズ除去を行うと、**不自然な緑やマゼンタの色かぶり、暗部の段差・カラーノイズ**として現れることがあります。
- **`rawpicker`が自動で検出・修復します**：
  - グリッド一覧で該当ファイルを自動的に見つけ出し、アンバー色の`Z8 BL`バッジで表示するため、目視で探す手間がかかりません。
  - ビューアー上でリアルタイムに補正表示できるほか、1枚ずつ・一括、または`Move Picked`の実行時に、元ファイルを残したまま**ロスレス修復済み`.NEF`**（画質劣化なし／EXIF・ピクチャーコントロール・埋め込みプレビューを完全保持）を書き出せます。Lightroomで暗部を持ち上げる前に安心して修復しておけます。

---

### 旅行中のクラウドバックアップ（Google Drive）

ダイブクルーズ船やホテルのWi-Fiに接続したら、右上`···`メニューの`Backup to Google Drive...`からフォルダ全体、または採用カットだけをお使いのGoogle Driveへバックアップできます。

- EXIFの撮影日に基づき、自動で日付ごとのフォルダに振り分けます（`<バックアップ先>/<年>/<YYYY-MM-DD>/<ファイル名>`）。
- SHA-256による重複チェックとアップロード後の整合性確認を備えているため、回線が途切れても重複なしで安全に再開できます。
- 最小権限（`drive.file`）で動作し、ローカルの写真フォルダへ書き込むことはありません。

---

## 実測ベンチマークと高速化の仕組み

`rawpicker`の軽快な操作感は、単なる埋め込みJPEG表示ではなく次の4つの設計に基づいています。

- **ヘッダーのみ読み込むグリッド一覧**：カタログ作成や全RAWデコードを行わず、ファイル先頭の埋め込みプレビューとEXIFだけを抽出して一覧表示します。
- **独自Rust RAWデコーダー**：Nikon / Sony / Canon / OM SYSTEMの主要なロスレス／タイル圧縮RAW向けに専用デコード経路を実装し、汎用`rawler`経路比で約20%〜37%短縮しています（Sonyタイル圧縮`.ARW`はマルチコア並列デコード対応）。
- **方向適応プリフェッチ＋多層キャッシュ**：閲覧方向に合わせて前後カット（`+1` / `+2` / `-1`）をバックグラウンドで先読みし、GPU VRAMスロットリングとCPU LRUに保持します。キャッシュヒット時は再デコードなしで切り替わります。
- **GPUゼロリードバック現像＆オンデマンド計算**：16-bit BayerをGPUへ転送して`Rgba16Float`ミップマップを生成し、拡大・移動・`Tone`仮調整をすべてGPUシェーダー上で処理します。鮮鋭度ヒートマップは`H`キーを押したときだけ計算するため、通常のコマ送り負荷を増やしません。

### 実測データ

測定環境：Windows（x86_64）、AMD Ryzen 7 3700X（8C/16T）、NVIDIA GeForce RTX 2070 SUPER（Vulkan）、ローカルドライブ（OSファイルキャッシュ温状態）。ヘッダー抽出・RAWデコード・GPU転送現像は5回測定の中央値、GPU鮮鋭度ヒートマップは3回測定の中央値です。

| 機種・テストファイル | 画素数 / 容量 | ヘッダーサムネイル＋EXIF | `rawpicker` デコード<br>（`rawler` 比較） | GPU 転送＋ミップマップ現像 | GPU 鮮鋭度ヒートマップ<br>（`H` 実行時のみ） |
| --- | --- | ---: | ---: | ---: | ---: |
| **Sony A7R V**（`DSC09047.ARW`） | 61.2 MP / 61.5 MB | 0.09 ms | 44.9 ms（`53.9 ms`、1.20×） | 24.3 ms | 42.0 ms |
| **Sony A7S III**（`DSC01381.ARW`） | 12.2 MP / 12.8 MB | 0.07 ms | 13.2 ms（`12.1 ms`、0.91×*） | 6.6 ms | 11.3 ms |
| **Nikon Z 8**（`_UMA1196` / `_BWD1286.NEF`） | 45.7 MP / 51–53 MB | 0.07 ms | 180–187 ms（`280–298 ms`、1.56–1.59×） | 18.7–19.1 ms | 32.3–35.5 ms |
| **Canon EOS 5D IV**（`5F1A6868.CR2`） | 31.3 MP / 35.7 MB | 0.07 ms | 152.0 ms（`228.3 ms`、1.50×） | 14.0 ms | 24.5 ms |
| **Nikon D300S**（`DSC_3485` / `DSC_3504.NEF`） | 12.5 MP / 8.9–9.3 MB | 0.26–0.29 ms | 44.2–44.8 ms（`68.5–69.1 ms`、1.54–1.55×） | 5.5–5.6 ms | 10.0–11.0 ms |

> **測定条件と既知の制約**：
> - `*` `rawpicker`のデコード計測にはEXIF／MakerNoteのAF枠解析、カラーマトリクス計算、ブラックレベル補正準備まで含まれる一方、`rawler`基準は画素デコードのみのため、12.2 MPの小容量ファイルでは約1 msの差が出ています。
> - **コールド読み込みとリーダーI/O**：上記はローカルドライブのキャッシュ温状態での実測です。低速なSDカードリーダーや外付けドライブからの初回読み込みはストレージI/O速度に律速されます。
> - **先読み範囲を超えた連続送り**：背景プリフェッチ範囲（`+1` / `+2` / `-1`）を上回る速度で連打した場合、45 MP単一ストリップのロスレスRAW（Z8 NEFなど）では約180〜200 msのデコード待ちが発生します。
> - **ハードウェア・形式ごとの差**：ハードウェアGPUがない環境（ソフトウェアレンダリング）ではGPU現像・ヒートマップ処理が大きく遅くなります。またNikon `HE`/`HE*`やCanon `C-RAW`は高速デコード対象外のため、互換エンジンまたは埋め込みJPEG表示へ切り替わります。
> - **他ソフトとの速度比較について**：上記は本アプリの独自デコーダーと汎用`rawler`経路の比較であり、LightroomやPhoto Mechanic、FastRawViewerとの実測比較を示すものではありません。

---

## お使いのカメラは対応していますか？

`rawpicker`は`.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF`の5種類のRAW形式に対応しています。主要なロスレス圧縮／圧縮RAWは高速GPU現像でそのまま表示され、その他の対応機種も内蔵の互換エンジン（フォールバック）で現像されます。未対応の特殊圧縮形式は自動的に埋め込みJPEGプレビューへ安全に切り替わるため、閲覧やセレクトを途切れず続けられます。

| メーカー・形式 | 主な対応機種 | セレクト機能・メーカー純正対応 | 既知の制限・互換動作 |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z ミラーレス**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` など<br>**一眼レフ**：`D850`、`D750`、`D500`、`Df`、`D7000`〜`D7500`、`D3`/`D700`/`D300` など | 12/14-bit ロスレス・ロッシー高速デコード、Z／一眼レフ純正AF枠・合焦状態、`Picture Control`連動`.dcp`自動適用・NX Studio `[RAW]` `.cube` LUT対応、Z8/Z9暗部ブラックレベル自動検出・ロスレス修復、マクロレンズ光学データ内蔵（`Z MC 50`/`105`など） | 高効率RAW（`HE` / `HE*`）は高速デコード対象外（互換エンジンまたは埋め込みJPEGで表示） |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` など<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | ロスレス圧縮・非圧縮16-bit・ARW2高速デコード、高精度なAF枠・実効F値取得、`CreativeStyle`連動`.dcp`、`FE 90mm`/`50mm`マクロレンズ光学データ内蔵 | 旧機種`DSC-R1`は高速デコード対象外（内蔵互換エンジンで処理） |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M ミラーレス**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS 一眼レフ**：`1D X`、`5D`、`6D`、`7D`、`70D`〜`90D`、Kiss / Rebel など | CR2・CR3ロスレス高速デコード、複数の合焦点をまとめたAF枠、`PictureStyle`連動`.dcp`、`RF 100mm`/`EF 100mm`マクロレンズ光学データ内蔵 | `C-RAW`（ロッシー圧縮）は高速デコード対象外（互換エンジンまたは埋め込みJPEGで表示） |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT ミラーレス**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` など<br>**フォーサーズ一眼**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit ロスレス・12-bit Packed高速デコード、純正AFターゲット、`Picture Mode`連動`.dcp`自動適用、マクロ実効F値推定、`M.Zuiko 90mm`/`60mm`/`30mm`マクロレンズ光学データ内蔵 | 非2×2 Bayerや未対応形式は埋め込みJPEGプレビューで表示 |

---

## よく使うショートカット

| ショートカット | 動作 |
| --- | --- |
| `P`または`S` | **Pick（採用）** マークを付ける（もう一度押すと解除） |
| `X` | **Reject（除外）** マークを付ける（もう一度押すと解除） |
| `U` | マーク解除（Unmarked） |
| `G` / `Enter` | グリッド表示（Grid）と1枚表示（Detail）の切り替え |
| `←` / `→`（または`A` / `D`） | 前の写真／次の写真 |
| `Space`または`Z` | AF枠を中心に全体表示（`Fit`）と`100%`をすばやく切り替え |
| `H` | フォーカス鮮鋭度ヒートマップの表示切り替え |
| `F` | 純正AF枠／`MF`バッジの表示切り替え |
| `C` | 14-bit RAW 白飛び・黒つぶれ警告の表示切り替え |
| `R` | GPU RAW現像とカメラ埋め込みJPEGの比較切り替え |
| `0` / ホイール / ピンチ | 全体表示（Fit）にリセット ／ 連続ズーム（`100%`スナップ付き） |

<details>
<summary>すべてのショートカット（段階ズーム・グリッド移動）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓`で選択中の写真を移動し、`Enter`でDetail Viewを開けます。
- **Detail View ズーム段階**：`Ctrl`/`Cmd` + `+`/`=`で1段階拡大、`Ctrl`/`Cmd` + `-`で1段階縮小（`6.25%`〜`400%`）します。ホイール／トラックパッドピンチは滑らかな連続ズーム（`100% ±3%`スナップ付き）です。

</details>

---

## ダウンロードとインストール

**[GitHub Releases 最新版ページ](https://github.com/jyuny1/rawpicker/releases/latest)** から、お使いのOS向けのビルド済みファイルをダウンロードすれば、すぐに使い始められます。

- **Windows（64-bit）**：最新リリースのWindows用`.zip`（`rawpicker-win-x86_64-vX.Y.Z.zip`）を展開して、そのまま起動できます。VulkanまたはDirectX 12対応のGPUドライバーが必要です。
- **macOS**：Apple Silicon（M1–M4 / arm64）ではダウンロードサイズの小さい`rawpicker-macos-apple-silicon-vX.Y.Z.dmg`を推奨します。Intel MacまたはUniversalバイナリが必要な場合は`rawpicker-macos-universal-vX.Y.Z.dmg`（Apple Silicon & Intel Universal）をダウンロードし、`rawpicker.app`をアプリケーションフォルダへドラッグしてください。
  - **初回起動時の注意**：初回起動時にGatekeeperでブロックされた場合は、**システム設定 → プライバシーとセキュリティ → このまま開く** を選択するか、ターミナルで `xattr -cr /Applications/rawpicker.app` を実行してください。署名破損を防ぐため、`rawpicker.app`内部のファイルは変更しないでください。
- **Linux**：下記の開発者向け情報を参考に、ソースコードからビルドしてください。

---

## 高度な設定・開発者向け情報

<details>
<summary>カラープロファイル・3D LUT設定：Adobe `.dcp`・標準 sRGB `.cube`・Nikon NX Studio RAW LUT</summary>

### Adobe `.dcp` カメラプロファイルの取り込み
- **アプリ内取り込み（推奨）**：上部の`DCP: Import...`または`··· → Manage DCP Profiles...`を開くと、ローカルのAdobe Camera Raw / Adobe DNG Converterフォルダを自動検出し、任意の`.dcp`ファイル／フォルダも再起動なしで即時反映できます。
- **コマンドラインからの取り込み**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
プロファイル配置先および環境変数`RAWPICKER_PROFILES`の詳細は [`docs/dcp-library.md`](docs/dcp-library.md) をご覧ください。

### `.cube` 3D LUT の取り込みと作成（標準 sRGB LUT・カメラ専用 RAW LUT）
- **標準 sRGB クリエイティブ `.cube` LUT（全カメラメーカー対応・初期設定オフ）**：上部バーの **`LUT: Off` → `Import .cube LUT...`** から任意の標準3D `.cube`ファイルを取り込めます（`<profiles>/luts/`に保存。`Open LUT Folder...`と`Rescan LUTs`も利用可能）。2段階パイプライン（`DCPまたはリニアマトリクス → sRGB 3D LUT`）で重ね掛けされ、プレビューと`Export JPG`の双方に反映され、選択状態は再起動後も保持されます。
- **カメラ専用 `[RAW]` `.cube` LUT（Nikon NX Studio ピクチャーコントロールなど）**：`clut_tool`を使うと、任意のNikon NX Studioピクチャーコントロールを機種別RAW `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937`パッチ、`shaper_gamma=2.2`、`wb_applied_cam_rgb`）として抽出できます。
1. テンプレートNEFからHALD CLUT `.NEF`を生成します：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. Nikon NX Studioで`<hald.NEF>`を開き、目的のピクチャーコントロールを適用して非圧縮8-bitまたは16-bit RGB `.tif`として書き出します。
3. `.cube`ファイルを抽出します（`--camera-model`で機種名を記録することを推奨します）：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>] [--camera-model "Nikon Z 8"]
   ```
4. **`LUT` → `Import .cube LUT...`** から取り込むと`<profiles>/luts/<Vendor>/<Model>/<name>.cube`へ保存され、`LUT`メニューから`<name> [RAW]`を選択して適用できます（再起動後も記憶され、別カメラ機種の写真では自動的にバイパスされます）。

</details>

<details>
<summary>Google Drive 個人 OAuth 設定・ローカルデータ保存先</summary>

### Google Drive OAuth 初期設定
1. Google Cloud Consoleでプロジェクトを作成し、**Google Drive API**を有効化します。
2. **デスクトップ アプリ**型のOAuthクライアントを作成し、JSONファイルをダウンロードします。
3. バックアップ画面で`Import Client JSON...` → `Sign in with Google`をクリックし、標準ブラウザを使い、`127.0.0.1`のループバック経由で認証します。
4. 最小権限`drive.file`スコープのため、`rawpicker`からアップロードしたファイルのみが重複チェック対象になります。

### ローカルデータ保存先（写真フォルダには一切書き込みません）
- **選別マーク（Triage）の保存先**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（`XDG_DATA_HOME`設定時はそちらを優先）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` または `~/.local/share/rawpicker/triage/`
- **Google Drive トークン・ハッシュキャッシュ**（Unixでは`0o600`保護）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` または `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>開発者向け：純Rustアーキテクチャ、CLIツール一覧、ソースからのビルド</summary>

### 純Rust 高速デコーダー・GPUパイプライン
- **デコード層（`src/decode/`）**：独自実装の`fast_nef.rs`（12/14-bitロスレス単一／連続マルチストリップ・ロッシー）、`fast_arw.rs`（512×512 Rayon並列タイルLJPEG・16-bit非圧縮・ARW2）、`fast_cr2.rs`（64-bit SWARアンスタッフィングLJPEG）、`fast_cr3.rs`（ゼロコピーISOBMFF＋64-bit Rice並列CRX）、`fast_orf.rs`（12/14-bitロスレス・12-bit Packed MSB32）、その他は`rawler 0.8`フォールバック。
- **GPU現像（`src/gpu_raw/`）**：純Rust + `wgpu`共有デバイス・ゼロリードバック設計。Tier 1 VRAM Slot Ring（16-bit Bayer＋`Rgba16Float`ミップマップ`L1..L5`）、Tier 2 CPUデコードLRU・方向適応先読み、1:1 5×5 MHC ROIデモザイク、`Order::G`リニアBayer GPUヒートマップ（`src/focus_gpu.rs`）、CIE 1960 UCS（Robertson）WB演算（`src/wb.rs`）。
- **メタデータ解析（`src/meta/`）**：純Rust TIFF/EXIF/ISOBMFF/MakerNoteパーサー（Nikon `AFInfo2`・Multi-CAM 3500DX/FX 51点グリッド、Sony `0x2027`/`0x2037`/`0x202A`・`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、OlympusサブIFD・`FocalPlaneDiagonal`）。

### バイナリ一覧

| バイナリ | ソース | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | ネイティブ`eframe`/`egui` + `wgpu` RAWビューアー・選別GUI（デフォルトバイナリ、`[folder_or_raw_path]`対応） |
| `focus_map` | `src/bin/focus_map.rs` | バッチCLIフォーカス解析ツール（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix`など） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF`生成（`generate`）・`.cube`抽出（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe Camera Raw `.dcp`インポーター・`index.tsv`ビルダー |

### ソースからのビルド（Windows / macOS / Linux）

Rustツールチェーン（`cargo` / `rustc`）および`wgpu`対応GPUドライバー（Vulkan / DX12 / Metal）が必要です。

```bash
cargo build --release --bin rawpicker
```

- 出力先：`target/release/rawpicker`（Windowsは`target\release\rawpicker.exe`）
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
- 主な使用クレート：[`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster)、[`rfd`](https://crates.io/crates/rfd)。

---

## ライセンス

GNU General Public License v3.0以降（`GPL-3.0-or-later`）の下で公開されています。詳細は [`LICENSE`](LICENSE) および [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) をご覧ください。
