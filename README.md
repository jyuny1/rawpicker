# rawpicker

**繁體中文** | [English](README.en.md) | [日本語](README.ja.md)

### 一天 300+ 張、一趟潛旅超過 3,300 張照片不知道怎麼選？進 Lightroom 前的極速選片工具

潛水回來面對記憶卡裡幾百甚至上千張幾乎長一樣的連拍 RAW：不匯入 Lightroom 看不準焦點與暗部，全匯入又把筆電拖慢、編目塞爆。`rawpicker` 讓你**免匯入、免建編目、不改動原檔**，直接看清哪張真的準焦、哪張暗部與色偏救得回來，用兩個按鍵把幾千張篩成幾十張精華，只把真正值得修的照片送進 Lightroom。

**Windows & macOS 原生執行** ｜ **支援 Nikon / Sony / Canon / OM SYSTEM** ｜ **原資料夾 100% 唯讀安全**

👉 **[立即下載最新版（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [我的相機支援嗎？](#我的相機支援嗎) · [常用快捷鍵](#常用快捷鍵)

> **3 步驟把幾千張篩成精華**：`1.` 拖放相片資料夾直接開看 → `2.` 按 `Space` 一秒鎖焦確認有沒有糊、用 `P` 保留／`X` 淘汰 → `3.` 點擊 `Move Picked` 把入選照片集中到 `_Picked_RAWs/`，只把這一包匯入 Lightroom 修圖。

![rawpicker 檢視介面](docs/images/detail-view.png)

---

## 照片一多就不知道怎麼選？為什麼不直接在資料夾或進 Lightroom 挑？

高產潛水攝影師每天 3–4 支氣瓶就能拍出 300 多張，一趟船宿或潛旅下來累計超過 3,300 張 RAW 稀鬆平常。真正拖慢選片的，往往不是「滑鼠點太慢」，而是**「每張縮圖看起來都差不多，卻不知道哪張才值得留」**：

- **在系統資料夾選**：翻 RAW 卡頓、沒有對焦框，看到的又只是壓縮過的水下藍綠預覽圖——不知道魚眼有沒有準焦、也不知道暗部拉不拉得回來，結果要嘛誤刪神照、要嘛不敢刪。
- **全匯入 Lightroom 再選**：幾千張還沒篩就先等匯入與建預覽，挑完之後數千張失焦、水霧廢片還卡在編目裡佔硬碟，整理起來更累。

`rawpicker` 把這兩邊最花時間的步驟全部砍掉，專注幫你**在進 Lightroom 前快速做出決定**：

| 選片時卡住的地方 | 直接在系統資料夾看圖<br>（Finder / 檔案總管） | 全部匯入 Lightroom 再選片 | 先用 `rawpicker` 選片，<br>精選再進 Lightroom |
| --- | --- | --- | --- |
| **打開幾百／幾千張的等待** | 常缺原生 RAW 支援或縮圖載入慢，連拍切圖卡頓 | 必須先建編目、全部匯入並等預覽生成 | 拖放資料夾即開看，只讀檔頭秒出縮圖與 EXIF，免匯入 |
| **連拍幾十張，不知道哪張真準焦** | 沒有相機對焦框，每張都要手動放大、拖曳找眼睛 | 預設不顯示各廠牌原生 AF 對焦框，也沒有銳利度熱圖 | 直接顯示原廠 AF 框、`Space` 一鍵 100% 鎖焦、`H` 開啟銳利度熱圖一眼分高下 |
| **水下又暗又偏藍，不知道救不救得回** | 只看機身內嵌 JPEG，很難判斷暗部細節與過曝邊界 | 得等全數匯入完才能進修圖模式試拉 | 直接顯影真實 RAW，選片當下試拉色溫／曝光，按 `C` 馬上看出哪裡真的爆掉 |
| **選完整理怕手滑、怕塞爆編目** | 手動挑檔複製容易漏掉成對 JPG 或 sidecar | 數千張廢片全進編目佔空間，事後還得再刪一次 | 標記外存絕不改原資料夾；`Move Picked`（附 Undo）一鍵打包 `_Picked_RAWs/` |
| **最適合做什麼** | 臨時確認單張檔案 | 精修調色、成片管理、最終交付 | **拍攝歸來第一關：有依據地快速汰弱留強** |

---

## 照片這麼多怎麼選？四步幫你果斷篩出精華

### 1. 先把「開圖與翻片」變快：上岸插卡即看，零等待、不動原檔

![格狀快速瀏覽](docs/images/grid-view.png)

- **免匯入直接瀏覽**：把當天拍的資料夾拖進視窗，幾百張 RAW 立刻展開縮圖與光圈／快門／ISO，不必等 Lightroom 跑進度條。
- **隨時篩選，專心處理還沒決定的照片**：可依拍攝時間或檔名排序，隨時切換 `All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue`，挑到一半中斷也不怕迷路。
- **100% 唯讀最安心**：所有 `Pick` / `Reject` 標記都存在系統獨立目錄，**絕不在你的記憶卡或原始資料夾寫入雜檔或修改原圖**。

---

### 2. 不知道哪張最銳利？1 秒鎖定對焦點＋熱圖直接告訴你答案

![對焦銳利度熱圖](docs/images/focus-heatmap.png)

拍微距或動態魚群時，海流晃動加上不到 1 mm 的景深，20 張連拍縮圖看起來一模一樣，但可能只有 1–2 張真正焦點在眼睛上：

- **一眼看到相機當時對在哪裡**：還原 Nikon / Sony / Canon / OM SYSTEM 原廠 AF 對焦框，並標示手動對焦（`MF`）或失焦狀態（`OOF`）。
- **按一下 `Space` 直接檢查焦點**：不用再用滑鼠放大後到處拖曳——按 `Space` 或 `Z` 直接以對焦點為中心跳至 `100%`，切下一張同樣自動對準，連拍挑準焦片快好幾倍。
- **銳利度熱圖（`[H]`）幫你拍板**：肉眼猶豫哪張比較利時，按 `H` 疊加清晰度熱圖，焦平面落在小生物眼睛還是後方礁石上一目了然。
- **水下微距光學檢查（`Optics Performance`）**：
  - 依水下折射率（`n = 1.333`）自動算出**有效光圈**、**對焦距離**、**放大倍率**與**景深**，並內建濕式近攝鏡（`Diopter`：`+5` / `+10` / `+15` / `+20`）切換。
  - 三段式繞射量表直接告訴你這張圖在 `100%` 原圖、`4K` 螢幕或 `手機／社群` 尺寸下是否因縮光圈繞射而變軟——幫你果斷淘汰糊片，也能在下一潛前立刻調整光圈。

---

### 3. 不知道這張救不救得回來？選片當場試拉水下色溫與曝光

![色彩與檢視工具選單](docs/images/pipeline-menu.png)

水下 RAW 直出常偏藍綠、偏暗，或閃燈太近把白沙／海蛞蝓打亮，很多人因為不確定「進 Lightroom 拉不拉得回來」而把幾百張猶豫片全都留著：

- **2 秒驗證可救性**：右側 `Tone` 面板直接對真實 14-bit RAW 即時調整色溫（`2000K`–`50000K`）、曝光、對比、高光、陰影、白色、黑色。隨手拉一下就看得出暗部細節還在不在、顏色拉回後好不好看，馬上決定留或刪。
- **高光過曝／暗部死黑警示（`[C]`）**：按 `C` 直接標出無法救回的死白（紅）與死黑（藍）區域，不再憑感覺猜。
- **隨時對照相機預覽（`[R]`）**：按 `R` 在「真實 RAW 顯影」與「機身內嵌 JPEG」間即時切換。
- **在 App 內一鍵套用原廠發色**：支援直接從內建介面（`Profile: Import...` / `··· → Manage DCP Profiles...`）匯入本機 Adobe CameraRaw / DNG Converter 的 `.dcp` 色彩設定檔，Nikon 亦支援自動套用 NX Studio `.cube` 色調，讓你選片時看到的發色貼近進修圖軟體後的基準。

> **與 Lightroom 的銜接方式**：右側 `Tone` 試調僅用於選片即時判斷與 `Export JPG`，**不會修改原始 RAW，也不會寫入 Lightroom `.xmp` 星等或調色參數**，讓你把乾淨的原檔交給 Lightroom 精修。

---

### 4. 篩完一鍵收尾：只把精選送進 Lightroom，或船上直接出圖分享

![整理入選 RAW](docs/images/move-picked.png)

- **一鍵把幾千張收斂成精華資料夾（`Move Picked...`）**：
  - 挑完後點一下，直接把所有 `Picked` 照片整理到 `_Picked_RAWs/` 子資料夾，接著 **Lightroom 只要匯入這幾十張精華就好**，大幅縮短匯入時間，也不會把幾千張廢片塞進編目。
  - 支援 **移動（Move，附一鍵 `Undo Move` 還原不怕手滑）** 與 **複製（Copy）** 兩種模式，並可自動帶走既有的 `.xmp`/`.dop` 檔與成對 `.jpg`。

![批次輸出 JPG](docs/images/export-jpg.png)

- **免開 Lightroom，潛旅現場先發圖（`Export JPG`）**：
  - 剛潛完上船或在飯店想先挑幾張傳給潛伴、發 IG？直接把 `Picked` 照片帶上你剛試調的 `Tone` 色溫與明暗，批次輸出高畫質 JPEG。
  - 可選 `sRGB` / `Display P3` / `Adobe RGB`（自動嵌入 ICC 色彩設定檔）、長邊縮放尺寸（原尺寸 / 4K / 2560 / 2048 / 1920）、螢幕銳化，並完整保留原始 EXIF 與 GPS。

---

## 潛旅額外實用工具

### 讓選片發色跟 Lightroom 一致：App 內一鍵匯入相機色彩設定檔（`.dcp`）

想讓選片畫面看起來更接近進 Lightroom 後習慣的原廠發色（或套用自己做的水下校色 `.dcp`）？免開終端機，在 App 內 2 步就能匯入：

1. 點擊上方工具列的 **`Profile: Import...`**（或右上角 **`··· → Manage DCP Profiles...`**）開啟 `Color Profiles (DCP)` 視窗。
2. 依你的電腦環境選擇匯入方式（匯入完成會即時套用到畫面，不需重新啟動，且絕不改動原有 Adobe 資料夾）：
   - **已安裝 Lightroom / Adobe CameraRaw**：系統會自動偵測本機設定檔位置，直接按 **`Import from Adobe`** 即可（可勾選僅匯入 Nikon / Sony / Canon / OM SYSTEM 節省空間）。
   - **旅途筆電沒裝 Lightroom**：視窗內直接提供免費 **Adobe DNG Converter** 下載入口（免付費訂閱），安裝後點 `Re-scan` → `Import from Adobe` 就能取得全套原廠色彩設定檔（匯入後可視需要移除 DNG Converter）。
   - **自訂或第三方 `.dcp`（如校色卡／水下專用檔）**：點擊 **`Import from Folder...`** 或 **`Import .dcp Files...`** 直接載入。

### Nikon Z8 / Z9 專屬：暗部偏色／噪點異常自動揪出與無損修復

![Nikon Z8 黑電平修復](docs/images/nikon-bl-fix.png)

- **什麼是「黑電平異常」？**
  Nikon Z8 / Z9 在部分 ISO 下，RAW 檔中「最暗部（純黑基準點）」的數值偶爾會出現微小偏移，且紅、綠、藍像素偏移程度不一致。平常亮景看不出來，但拍**黑水（Blackwater）、夜潛或深色背景**，進 Lightroom 拉亮暗部或降噪時，就容易冒出**不自然的偏色（偏綠／偏紫）、暗部斷層或異常色噪**。
- **`rawpicker` 幫你自動排雷**：
  - 格狀瀏覽時自動抓出中招的檔案並亮起琥珀色 `Z8 BL` 標記，不用靠肉眼大海撈針。
  - 檢視畫面即時套用修正，且可在單張匯出、批次匯出、或執行 `Move Picked` 時自動產出**無損修復版 `.NEF`**（原檔保留不覆寫，完整保留原始 EXIF、機身設定與內嵌預覽），讓你在進 Lightroom 修暗部前先把這顆地雷拆掉。

### 潛旅雲端防呆備份（Google Drive）

在船宿或飯店連上 Wi-Fi 後，點開右上角 `···` 選單中的 `Backup to Google Drive...`，即可把整夾照片或「僅入選照片」備份到自己的 Google Drive：

- 自動依 EXIF 拍攝日期分夾歸檔（`<備份資料夾>/<年>/<YYYY-MM-DD>/<檔名>`）。
- 內建 SHA-256 去重檢查與上傳後校驗，網路中斷重傳也不會重複佔空間。
- 採用最小權限（`drive.file`），只存取 `rawpicker` 上傳的檔案，絕不改動本機相片資料夾。

---

## 我的相機支援嗎？

`rawpicker` 支援掃描並開啟 `.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF` 五種副檔名。主流無損／壓縮 RAW 皆直接進入高速 GPU 顯影；其餘受支援機型由內建引擎自動備援；少數不支援的特殊壓縮變體會自動安全顯示內嵌 JPEG 預覽，仍可正常瀏覽與選片。

| 廠牌與格式 | 代表支援機型 | 選片體驗與原生功能 | 已知限制與降級說明 |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z 無反**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` 等<br>**DSLR**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3`/`D700`/`D300` 等 | 12/14-bit 無損與有損高速解碼、Z/DSLR 原生對焦框與合焦狀態、`.dcp` 與 NX Studio `.cube` 自動套用、Z8/Z9 暗部黑電平自動標記與無損修復、內建微距鏡規格（`Z MC 50`/`105` 等） | 高效率 RAW（`HE` / `HE*`）不在高速解碼範圍內，將交由備援或安全降級顯示內嵌 JPEG 預覽 |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` 等<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | 無損壓縮、未壓縮 16-bit、ARW2 高速解碼；精確 AF 框與有效光圈讀取；依 `CreativeStyle` 自動對應 `.dcp`；內建 `FE 90mm`/`50mm` 微距鏡規格 | 舊款 `DSC-R1` 不走未壓縮高速路徑，改由內建備援處理 |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M 無反**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS DSLR**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、Rebel / Kiss 等 | CR2 與 CR3 無損高速解碼、多點合焦整合主對焦框、依 `PictureStyle` 自動對應 `.dcp`、內建 `RF 100mm`/`EF 100mm` 微距鏡規格 | `C-RAW`（有損壓縮）不在高速解碼範圍內，將交由備援或降級顯示內嵌 JPEG 預覽 |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT 無反**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` 等<br>**Four Thirds DSLR**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit 無損與 12-bit Packed 高速解碼、原生 AF 目標點、`.dcp` 對應、微距有效光圈估算、內建 `M.Zuiko 90mm`/`60mm`/`30mm` 微距鏡規格 | 非標準 2×2 Bayer 或特殊格式將自動降級顯示內嵌 JPEG 預覽 |

---

## 常用快捷鍵

| 快捷鍵 | 功能 |
| --- | --- |
| `P` 或 `S` | 標記為 **Pick（保留）**（再按一次取消） |
| `X` | 標記為 **Reject（淘汰）**（再按一次取消） |
| `U` | 清除標記（Unmarked） |
| `G` / `Enter` | 切換格狀檢視（Grid）與單張檢視（Detail） |
| `←` / `→`（或 `A` / `D`） | 上一張／下一張照片 |
| `Space` 或 `Z` | 以對焦點為中心，在 `Fit` 與 `100%` 之間瞬間切換 |
| `H` | 開關對焦銳利度熱圖 |
| `F` | 開關原廠 AF 對焦框／`MF` 徽章 |
| `C` | 開關 14-bit RAW 高光過曝／暗部死黑裁切警示 |
| `R` | 切換真實 RAW 顯影與機身內嵌 JPEG 對照 |
| `0` / 滾輪 / 雙指縮放 | 重設縮放為 Fit ／ 連續縮放（附 `100%` 吸附） |

<details>
<summary>查看完整快捷鍵（含鍵盤縮放級距與格狀方向鍵）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓` 移動選取格位，`Enter` 開啟單張檢視。
- **Detail View 縮放預設**：`Ctrl`/`Cmd` + `+`/`=` 放大一級、`Ctrl`/`Cmd` + `-` 縮小一級（`6.25%` – `400%`）；滾輪／雙指支援連續指數縮放（`100% ±3%` 自動吸附）。

</details>

---

## 下載與安裝

前往 **[GitHub Releases 最新版本頁面](https://github.com/jyuny1/rawpicker/releases/latest)** 下載對應系統的預編譯檔案（解壓或拖進應用程式即可使用）：

- **Windows（64-bit）**：下載最新 Release 中的 Windows 壓縮檔（或執行檔）直接執行。需要支援 Vulkan 或 DirectX 12 的顯示卡驅動。
- **macOS（Apple Silicon & Intel Universal）**：下載 `rawpicker-macos-universal.dmg`，將 `rawpicker.app` 拖入「應用程式」即可。
  - **首次開啟提示**：首次開啟若出現 macOS Gatekeeper 阻擋，請至 **系統設定 → 隱私權與安全性 → 仍要打開**，或在終端機執行 `xattr -cr /Applications/rawpicker.app`。請勿修改 `.app` 套件內部檔案以免破壞簽章。
- **Linux**：請參考下方開發者專區從原始碼編譯。

---

## 進階設定與開發者專區

<details>
<summary>設定原廠發色：匯入 Adobe `.dcp` 與製作 Nikon NX Studio `.cube` 3D LUT</summary>

### 匯入 Adobe `.dcp` 相機色彩設定檔
- **在 App 內直接匯入（推薦）**：點擊頂部 `Profile: Import...` 或 `··· → Manage DCP Profiles...`，會自動偵測本機 Adobe CameraRaw / Adobe DNG Converter 的設定檔資料夾，也支援手動選擇自訂 `.dcp` 檔案或資料夾，匯入後即時生效免重開。
- **命令列匯入**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
預設設定檔庫位置與環境變數 `RAWPICKER_PROFILES` 說明請參閱 [`docs/dcp-library.md`](docs/dcp-library.md)。

### 製作 Nikon NX Studio `.cube` 3D LUT
使用 `clut_tool` 可將任意 Nikon NX Studio Picture Control（含自訂 Creative Picture Control）擷取為 `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` 個色塊、`shaper_gamma=2.2`）：
1. 從範本 NEF 產生 HALD CLUT `.NEF`：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. 於 Nikon NX Studio 開啟 `<hald.NEF>`，套用目標 Picture Control 並匯出為未壓縮 8-bit 或 16-bit RGB `.tif`。
3. 擷取 `.cube` 檔：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>]
   ```
4. 將 `<PictureControlName>.cube` 放入設定檔目錄（`profiles/` 或 `RAWPICKER_PROFILES`），`rawpicker` 會自動不分大小寫對應每張 NEF 的 `PictureControlName` / `PictureControlBase`。

</details>

<details>
<summary>設定 Google Drive 個人 OAuth 備份與本機資料儲存路徑</summary>

### Google Drive OAuth 設定步驟
1. 在 Google Cloud Console 建立專案並啟用 **Google Drive API**。
2. 建立類型為 **Desktop app** 的 OAuth 用戶端並下載 JSON 檔。
3. 在 `rawpicker` 備份視窗點擊 `Import Client JSON...`，再點擊 `Sign in with Google` 透過系統瀏覽器與 `127.0.0.1` loopback 完成授權。
4. 因採用最小權限 `drive.file` scope，僅能檢視由 `rawpicker` 上傳的檔案；手動上傳的檔案不會被去重偵測。

### 本機資料目錄（100% 不寫入相片資料夾）
- **選片標記（Triage）**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（若設 `XDG_DATA_HOME` 則優先）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` 或 `~/.local/share/rawpicker/triage/`
- **Google Drive 授權與雜湊快取**（Unix 權杖權限 `0o600`）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` 或 `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>給開發者：純 Rust 解碼架構、CLI 工具清單與從原始碼建置</summary>

### 純 Rust 快速解碼與 GPU 管線細節
- **解碼層（`src/decode/`）**：自研 `fast_nef.rs`（12/14-bit 無損單條帶／連續多條帶與有損壓縮）、`fast_arw.rs`（512×512 分塊 LJPEG Rayon 平行解碼、16-bit 未壓縮、ARW2）、`fast_cr2.rs`（64-bit SWAR 反填充 LJPEG）、`fast_cr3.rs`（零拷貝 ISOBMFF + 64-bit Rice 平行 CRX）、`fast_orf.rs`（12/14-bit 無損與 Packed MSB32），其餘格式交由 `rawler 0.8` 備援。
- **GPU 顯影管線（`src/gpu_raw/`）**：以純 Rust + `wgpu` 共用裝置零回讀設計，含 Tier 1 VRAM Slot Ring（16-bit Bayer + `Rgba16Float` Mipmap `L1..L5`）、Tier 2 CPU 解碼 LRU 與方向自適應預讀、1:1 5×5 MHC ROI 去馬賽克，以及 `Order::G` 線性 Bayer 對焦熱圖（`src/focus_gpu.rs`）與 CIE 1960 UCS（Robertson）白平衡（`src/wb.rs`）。
- **中繼資料解析（`src/meta/`）**：純 Rust TIFF / EXIF / ISOBMFF / MakerNote 解析（Nikon `AFInfo2` 與 Multi-CAM 3500DX/FX 51 點格網、Sony `0x2027`/`0x2037`/`0x202A`、`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、Olympus 子 IFD 與 `FocalPlaneDiagonal`）。

### 執行檔（Binaries）

| 執行檔 | 原始碼 | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | 原生 `eframe`/`egui` + `wgpu` RAW 檢視與選片 GUI（預設執行檔，可傳入 `[folder_or_raw_path]`） |
| `focus_map` | `src/bin/focus_map.rs` | 批次 CLI 對焦分析工具（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 產生器（`generate`）與 `.cube` 擷取器（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` 匯入與 `index.tsv` 建立工具 |

### 從原始碼建置（Windows / macOS / Linux）

需安裝 Rust 工具鏈（`cargo` / `rustc`）及支援 `wgpu`（Vulkan / DX12 / Metal）的顯示卡驅動：

```bash
cargo build --release --bin rawpicker
```

- 輸出執行檔位於 `target/release/rawpicker`（Windows 為 `target\release\rawpicker.exe`）。
- 加上 `--features mcp` 可啟用 `egui_mcp` 自動化測試與擷圖介面。
- **WSL2 / Linux 交叉編譯 Windows**：
  ```bash
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
  cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker
  ```

</details>

---

## 致謝與參考

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）— Nikon Z8/Z9 各 CFA 通道黑電平 `-1 LSB` 缺口偵測與修復演算法。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）— Nikon 無損 Huffman 編解碼與 NEF TIFF/SubIFD 重編碼架構。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)** — Nikon `AFInfo2` 對焦點視覺化設計靈感。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)** — 兩鍵選片流程與非對稱預讀設計靈感。
- 使用 [`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster) 與 [`rfd`](https://crates.io/crates/rfd) 建置。

---

## 授權條款

本專案採用 GNU General Public License v3.0 或更新版本（`GPL-3.0-or-later`）授權，詳見 [`LICENSE`](LICENSE) 與 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)。
