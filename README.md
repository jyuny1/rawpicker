# rawpicker

**繁體中文** | [简体中文](README.zh-CN.md) | [English](README.en.md) | [日本語](README.ja.md)

### 一天 300+ 張、一趟潛旅 3,300+ 張 RAW 不知道怎麼選？進 Lightroom 前的免匯入 RAW 選片工具

潛水回來打開記憶卡，裡面塞滿幾百甚至上千張幾乎長一樣的連拍 RAW：不匯入 Lightroom 看不準焦點與暗部，全部匯入又把筆電拖慢、編目塞爆。用 `rawpicker` 讓你**免匯入、免建編目、絕不動到原檔**，一眼看清哪張真的準焦、哪張水下偏色與暗部拉得回來，兩顆按鍵就能把幾千張篩成幾十張精華，只把真正值得修的照片送進 Lightroom。

**Windows & macOS 原生執行** ｜ **支援 Nikon / Sony / Canon / OM SYSTEM** ｜ **原資料夾 100% 唯讀安全**

👉 **[立即下載最新版（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [效能實測](#效能實測與加速機制) · [我的相機支援嗎？](#我的相機支援嗎) · [常用快速鍵](#常用快速鍵)

> [!IMPORTANT]
> **首次執行注意事項（v1.3.3+ · Windows / macOS）**  
> 本專案為免費開源軟體，預編譯檔皆由 GitHub Actions 公開建置，但尚未付費購買商業程式碼簽章，因此**第一次開啟**會觸發系統安全提醒（只需放行一次，之後即可直接雙擊開啟）：
> - **Windows（SmartScreen 藍色警示視窗）**：看到「Windows 已保護您的電腦」時，點選 **「其他資訊（More info）」→「仍要執行（Run anyway）」**；或對 `rawpicker.exe` 按右鍵 → **內容** → 勾選底部 **「解除封鎖（Unblock）」** 後再開啟。
> - **macOS（Gatekeeper 阻擋）**：將 `rawpicker.app` 拖進「應用程式」並首次開啟後，前往 **系統設定 → 隱私權與安全性** 底部點選 **「仍要打開（Open Anyway）」**，或在終端機執行 `xattr -cr /Applications/rawpicker.app`。

![rawpicker 檢視介面](docs/images/detail-view.png)

## 4 步驟把幾千張篩成精華

### 1. 免匯入直接開看：把資料夾拖進視窗，上岸插卡就能翻片，絕不碰原檔

![開啟或拖放 RAW 資料夾（Welcome 畫面）](docs/images/welcome.png)

![格狀快速瀏覽](docs/images/grid-view.png)

- **免匯入直接開看**：把當天拍的資料夾拖進視窗，僅讀取檔頭即可展開幾百張 RAW 的縮圖與光圈／快門／ISO，不用枯等 Lightroom 跑進度條。
- **專心處理還沒決定的照片**：可依拍攝時間或檔名排序，隨時切換 `All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue`，挑到一半去吃飯或休息，回來也能直接接續。
- **100% 唯讀最安心**：所有 `Pick` / `Reject` 標記都儲存在系統獨立目錄，**絕不在你的記憶卡或原始資料夾寫入雜檔或改寫原圖**。

---

### 2. 連拍 20 張不知道哪張最利？單鍵鎖定對焦點 100% 檢焦＋銳利度熱圖揭曉

![對焦點 100% 檢視與 Pick / Reject 標記](docs/images/focus-zoom-100.png)

![對焦銳利度熱圖](docs/images/focus-heatmap.png)

拍微距或游動中的魚群時，海流晃動加上不到 1 mm 的景深，20 張連拍縮圖看起來一模一樣，但往往只有 1–2 張真正焦點落在眼睛上：

- **一眼看到相機當時對在哪裡**：還原 Nikon / Sony / Canon / OM SYSTEM 原廠 AF 對焦框，並直接標示手動對焦（`MF`）或失焦狀態（`OOF`）。
- **按一下 `Space` 直接檢焦，按 `P` 保留、`X` 淘汰**：不用再用滑鼠放大後到處拖曳——按 `Space` 或 `Z` 直接以對焦點為中心跳到 `100%`，切下一張同樣自動對準，確認準焦就按 `P` 保留、糊掉就按 `X` 淘汰。
- **銳利度熱圖（`[H]`）幫你拍板**：肉眼猶豫兩張誰比較利時，按 `H` 疊加清晰度熱圖，焦平面落在小生物眼睛還是後方礁石上一目了然。
- **水下微距光學與繞射檢查（`Optics Performance`）**：
  - 依水下折射率（`n = 1.333`）自動算出**有效光圈**、**對焦距離**、**放大倍率**與**景深**，並內建濕式近攝鏡（`Diopter`：`+5` / `+10` / `+15` / `+20`）切換。
  - 綠／黃／紅三段式繞射量表依該機身像素間距標示當前有效光圈在 `100%` 原圖下的狀態（`Clear`／`Softening`／`Soft`）；游標懸停於量表上即可進一步查看艾里斑大小，以及 `100%`、`4K` 與 `Phone/Web` 三種輸出尺寸的繞射上限與銳利度評估——不只幫你判斷糊片原因，更能在下一潛前調整光圈。

![水下微距光學與三段式繞射量表提示](docs/images/optics-diffraction.png)

---

### 3. 不確定這張救不救得回來？選片當場試拉水下色溫、直接對齊原廠色彩

![色彩與檢視工具選單](docs/images/pipeline-menu.png)

水下 RAW 直出常偏藍綠、偏暗，或閃燈太近把白沙與海蛞蝓打亮，很多人因為不確定「進 Lightroom 拉不拉得回來」，結果幾百張猶豫片通通留著：

- **現場快速驗證可救性**：右側 `Tone` 面板直接對真實 14-bit RAW 即時調整色溫（`2000K`–`50000K`）、曝光、對比、高光、陰影、白色、黑色。隨手拉一下就看得出暗部細節還在不在、顏色拉回後好不好看，馬上決定留或刪。
- **高光過曝／暗部死黑警示（`[C]`）**：按 `C` 直接標出救不回來的死白（紅）與死黑（藍）區域，不必憑感覺猜。
- **隨時對照機身預覽（`[R]`）**：按 `R` 在「真實 RAW 顯影」與「機身內嵌 JPEG」間快速切換。
- **可選配相機色彩設定檔（`.dcp`）與自訂 3D LUT（`.cube`，皆預設關閉）**：`Camera Matching DCP` 與 `3D LUT` **預設皆關閉**（不影響選片與檢焦流程）；若想在選片時還原 Lightroom 色彩或套用個人調色風格，可從上方工具列匯入並切換原廠／Adobe `.dcp`（自動對應 RAW EXIF 記錄的機身風格檔）以及自選的標準 sRGB 創意 `.cube` LUT（全廠牌適用，支援 `DCP + sRGB LUT` 疊加）或機身校準 `[RAW]` `.cube` LUT，重開 App 後會自動記住你的選擇（詳細步驟見下方）。

> **與 Lightroom 的銜接方式**：右側 `Tone` 試調僅用於選片即時判斷與 `Export JPG`，**不會修改原始 RAW，也不會寫入 Lightroom `.xmp` 星等或調色參數**，讓你把乾淨的原檔交給 Lightroom 精修。

---

### 4. 篩完輕鬆收尾：只把精華送進 Lightroom，或船上直接出圖分享

![整理入選 RAW 至 _Picked_RAWs/](docs/images/move-picked.png)

- **把幾千張收斂成精華資料夾（`Move Picked...`）**：
  - 挑完後按一下，就能把所有 `Picked` 照片整理到 `_Picked_RAWs/` 子資料夾，接著 **Lightroom 只要匯入這幾十張精華就好**，大幅縮短匯入時間，也不會把幾千張廢片塞進編目。
  - 支援 **移動（Move，附 `Undo Move` 還原不怕手滑）** 與 **複製（Copy）** 兩種模式，還能自動帶走既有的 `.xmp`/`.dop` 檔與成對 `.jpg`。

![批次輸出 JPG](docs/images/export-jpg.png)

- **免開 Lightroom，潛旅現場就能先發圖（`Export JPG`）**：
  - 剛潛完上船或在飯店想先挑幾張傳給潛伴、發 IG？直接把 `Picked` 照片套上剛才試調好的 `Tone` 色溫與明暗，批次輸出高畫質 JPEG。
  - 可自選 `sRGB` / `Display P3` / `Adobe RGB`（自動嵌入 ICC 色彩設定檔）、長邊縮放尺寸（原尺寸 / 4K / 2560 / 2048 / 1920）、螢幕銳化，並完整保留原始 EXIF 與 GPS。

---

## 照片多到不知道怎麼選？為什麼不直接在電腦資料夾或進 Lightroom 挑？

常拍照的潛水攝影師一天 3–4 支氣瓶輕鬆就破 300 張，一趟船宿或潛旅下來，記憶卡裡累積 3,300 張以上 RAW 根本是家常便飯。真正讓人選到想放棄的，往往不是「手速太慢」，而是**「每張縮圖看起來都差不多，卻不知道哪張才值得留」**：

- **直接用電腦資料夾選**：翻 RAW 卡頓、看不到對焦框，畫面又只是壓縮過的水下藍綠預覽圖——既不確定魚眼有沒有準焦，也不知道暗部拉不拉得回來，結果不是誤刪好照片，就是怕刪錯乾脆全留。
- **全部匯入 Lightroom 再選**：幾千張還沒開始挑，就得先枯等匯入與產生預覽；挑完後，數千張失焦、水霧廢片還卡在編目裡佔硬碟，事後清起來更累。

`rawpicker` 把這兩種做法最花時間的關卡一次拿掉，專心幫你**在進 Lightroom 前快速決定留或刪**：

| 選片時最常卡關的地方 | 直接在電腦資料夾看圖<br>（Finder / 檔案總管） | 全部匯入 Lightroom 再選片 | 先用 `rawpicker` 選片，<br>精選再進 Lightroom |
| --- | --- | --- | --- |
| **打開幾百／幾千張的等待** | 常缺原生 RAW 支援或縮圖載入慢，連拍切圖卡頓 | 得先建編目、全部匯入並等預覽生成 | 資料夾拖進來就能看，僅讀取檔頭即可展開縮圖與 EXIF（實測熱快取 < 0.3 ms/張），免匯入 |
| **連拍幾十張，分不出哪張真準焦** | 沒有相機對焦框，每張都要手動放大、拖曳找眼睛 | 預設不顯示各廠牌原生 AF 對焦框，也沒有銳利度熱圖 | 直接顯示原廠 AF 框，`Space` 單鍵 100% 鎖定對焦點，`H` 開啟銳利度熱圖一眼分高下 |
| **水下又暗又偏藍，不確定救不救得回** | 只看機身內嵌 JPEG，很難判斷暗部細節與過曝邊界 | 得等全部匯入完才能進修圖模式試拉 | 直接顯影真實 RAW，選片當場就能試拉色溫與曝光，按 `C` 馬上看出哪裡真的爆掉 |
| **選完整理怕手滑、怕塞爆編目** | 手動挑檔複製容易漏掉成對 JPG 或修圖附檔 | 數千張廢片全進編目佔空間，事後還得再刪一次 | 選片標記存在外部目錄，絕不更動原資料夾；`Move Picked`（附 Undo）輕鬆整理 `_Picked_RAWs/` |
| **最適合用在什麼時候** | 臨時確認單張檔案 | 精修調色、成片管理、最終交付 | **潛水回來第一關：有根據地快速汰弱留強** |

---

## 潛旅額外實用工具

### 還原 Lightroom 色彩與自訂 3D LUT：在 App 內匯入 `.dcp` 與 `.cube`（預設皆關閉）

> **為什麼預設不開啟 DCP 與 3D LUT？**  
> `rawpicker` **預設不會開啟 `Camera Matching DCP` 與 `3D LUT`**（也不內建第三方 `.dcp` 或 `.cube` 檔），因為這兩項並非核心選片與檢焦的必要條件——不裝任何設定檔就能直接開看、檢焦並判斷曝光與白平衡。若想還原 Lightroom 色彩或套用個人水下／風格 3D LUT，只要在 App 內匯入即可（匯入後自動開啟，也能隨時從上方工具列或右上角 `···` 選單開關）。

不需要開終端機，在 App 內照下面步驟即可匯入並切換：

![Color Profiles (DCP) 管理視窗](docs/images/dcp-import-modal.png)

1. **開啟 DCP 設定檔管理視窗**：還沒匯入前，上方工具列會直接顯示 **`DCP: Import...`**，按一下就能打開 `Color Profiles (DCP)` 視窗（之後也能隨時從右上角 **`··· → Manage DCP Profiles...`** 打開）。
2. **依你的電腦環境匯入 `.dcp`**（匯入完馬上套用到畫面，不用重開 App，也絕不動到你原本的 Adobe 資料夾）：
   - **電腦已經裝了 Lightroom / Adobe CameraRaw**：系統會自動偵測本機設定檔資料夾，直接按 **`Import from Adobe`** 就搞定（可勾選只匯入 Nikon / Sony / Canon / OM SYSTEM，更省空間）。
   - **旅途筆電沒裝 Lightroom**：不用緊張！視窗裡直接提供免費的 **`Download Adobe DNG Converter`** 入口（不用付費訂閱 Creative Cloud），裝好後按 `Re-scan` → `Import from Adobe` 就能拿到全套原廠設定檔（匯入完就能安心把 DNG Converter 移除）。
   - **有自己做的水下校色或第三方 `.dcp`**：直接按 **`Import from Folder...`** 或 **`Import .dcp Files...`** 載入。

![頂部工具列切換相機 DCP 色彩設定檔](docs/images/dcp-profile-picker.png)

3. **看圖時隨時切換相機 DCP 色彩風格**：匯入完成後，`DCP` 下拉選單會自動讀取 RAW 檔 EXIF 內記錄的機身色彩風格（Nikon `Picture Control`／Sony `Creative Style`／Canon `Picture Style`／Olympus & OM SYSTEM `Picture Mode`），並直接於上方工具列顯示目前套用的簡稱（例如 `DCP: Standard`、`DCP: FL`、`DCP: Natural`），可隨時在 `Off`、`Match Camera EXIF` 與各機身手動覆寫設定檔間切換。

![頂部工具列匯入與切換 .cube 3D LUT](docs/images/lut-picker.png)

4. **自由疊加標準 sRGB 創意 `.cube` LUT 或機身 `[RAW]` LUT**：點擊上方工具列 **`LUT: Off`** → **`Import .cube LUT...`**（或透過 **`Open LUT Folder...`** 批次放入後按 **`Rescan LUTs`**）即可載入任意標準 3D `.cube` 檔（全廠牌通用，疊加於 DCP 或線性矩陣之後並同步套用於 `Export JPG`），或機身校準 `[RAW]` `.cube` LUT（例如 Nikon Z8 的 `NX_Studio.cube`，瀏覽其他機身時會自動安全略過）。`LUT` 預設關閉且沒有模糊的 Auto 模式，所選 LUT 會於重新啟動後自動記住。
   - **同時選取 `DCP` 與 `LUT` 會發生什麼？**
     - **DCP + 標準 sRGB 創意 LUT（`profiles/luts/*.cube`）→ 兩段疊加**：先由 DCP 完成相機色彩還原與色調曲線，轉至 sRGB 後再套用 3D LUT 調色（即時預覽與 `Export JPG` 一致），上方 `DCP:` 與 `LUT:` 皆維持啟用亮白狀態，可隨時獨立切換。

       ![同時開啟 DCP 與標準 sRGB 3D LUT 兩段疊加](docs/images/dcp-lut-stack.png)

     - **DCP + 機身校準 `[RAW]` LUT（`profiles/luts/<Vendor>/<Model>/*.cube`）→ `[RAW]` LUT 接管並暫時旁路 DCP**：`[RAW]` LUT 直接處理白平衡後的感測器原生訊號，因此會暫時跳過 DCP（上方 `DCP:` 變灰並於懸停提示旁路狀態，不關閉原本的 DCP 設定）；切到其他機身照片時 `[RAW]` LUT 自動旁路並無縫改走 DCP，若在 `[RAW]` LUT 生效時主動點選任一 DCP 則會自動將 LUT 切為 `Off` 讓 DCP 立即生效。

       ![機身校準 RAW LUT 生效時暫時旁路 DCP](docs/images/dcp-lut-raw-bypass.png)

---

### Nikon Z8 / Z9 專屬：暗部偏色／噪點異常自動揪出與無損修復

![Nikon Z8 黑電平修復](docs/images/nikon-bl-fix.png)

- **什麼是「黑電平異常」？**
  Nikon Z8 / Z9 在部分 ISO 下，RAW 檔裡「最暗部（純黑基準點）」的數值偶爾會出現微小偏移，而且紅、綠、藍畫素偏移的程度不一致。平常拍亮景幾乎看不出來，但拍**黑水（Blackwater）、夜潛或深色背景**，進 Lightroom 拉亮暗部或降噪時，就很容易冒出**不自然的偏色（偏綠／偏紫）、暗部斷層或異常色噪**。
- **`rawpicker` 幫你自動排雷**：
  - 格狀瀏覽時會自動抓出中招的檔案並亮起琥珀色 `Z8 BL` 標記，不用靠肉眼大海撈針。
  - 看圖時即時套用修正，且可在單張匯出、批次匯出，或執行 `Move Picked` 時自動產出**無損修復版 `.NEF`**（原檔保留不覆寫，完整保留原始 EXIF、機身設定與內嵌預覽），讓你在進 Lightroom 拉暗部前先把問題修好。

---

### 潛旅雲端防呆備份（Google Drive）

在船宿或飯店連上 Wi-Fi 後，點開右上角 `···` 選單中的 `Backup to Google Drive...`，就能把整夾照片或「僅入選照片」備份到自己的 Google Drive：

- 自動依 EXIF 拍攝日期分夾歸檔（`<備份資料夾>/<年>/<YYYY-MM-DD>/<檔名>`）。
- 內建 SHA-256 去重檢查與上傳後校驗，網路斷線重傳也不會重複佔空間。
- 採用最小權限（`drive.file`），只存取 `rawpicker` 上傳的檔案，絕不改動本機相片資料夾。

---

## 效能實測與加速機制

`rawpicker` 的流暢度來自四項具體架構設計，而非單純仰賴縮圖預覽：

- **僅讀檔頭建立格狀縮圖**：開啟資料夾時不建編目、不解碼全尺寸 RAW，僅抽取檔頭內嵌預覽與 EXIF。
- **自研純 Rust RAW 解碼器**：針對 Nikon / Sony / Canon / OM SYSTEM 主流無失真與分塊壓縮格式實作快速解碼路徑（對比通用 `rawler` 引擎可減少約 20%–37% 解碼時間；Sony 分塊 `.ARW` 並以多核心平行解碼）。
- **方向適應性預讀＋多層快取**：背景執行緒依翻片方向自動預讀相鄰照片（`+1` / `+2` / `-1`），搭配 Tier 1 GPU VRAM 快取槽與 Tier 2 CPU 解碼 LRU；預讀命中時切圖可直接從 VRAM 顯示，不需重解 RAW。
- **GPU 零回讀顯影與按需熱圖**：16-bit Bayer 上傳 GPU 後直接產生 `Rgba16Float` 多級 Mipmap，縮放、拖曳與 `Tone` 試調全在 GPU 著色器即時完成；對焦銳利度熱圖採按需計算，未按 `H` 不會拖慢一般翻片。

### 本機實測數據

測試環境：Windows（x86_64）、AMD Ryzen 7 3700X（8C/16T）、NVIDIA GeForce RTX 2070 SUPER（Vulkan）、本機硬碟（作業系統檔案快取熱態），檔頭與解碼／GPU 上傳各測 5 次取中位數，GPU 銳利度熱圖測 3 次取中位數。

| 機型與測試檔 | 像素 / 大小 | 檔頭縮圖＋EXIF | `rawpicker` 解碼<br>（對照 `rawler`） | GPU 上傳＋Mipmap 顯影 | GPU 銳利度熱圖<br>（按 `H` 才算） |
| --- | --- | ---: | ---: | ---: | ---: |
| **Sony A7R V**（`DSC09047.ARW`） | 61.2 MP / 61.5 MB | 0.09 ms | 44.9 ms（`53.9 ms`，1.20×） | 24.3 ms | 42.0 ms |
| **Sony A7S III**（`DSC01381.ARW`） | 12.2 MP / 12.8 MB | 0.07 ms | 13.2 ms（`12.1 ms`，0.91×*） | 6.6 ms | 11.3 ms |
| **Nikon Z 8**（`_UMA1196` / `_BWD1286.NEF`） | 45.7 MP / 51–53 MB | 0.07 ms | 180–187 ms（`280–298 ms`，1.56–1.59×） | 18.7–19.1 ms | 32.3–35.5 ms |
| **Canon EOS 5D IV**（`5F1A6868.CR2`） | 31.3 MP / 35.7 MB | 0.07 ms | 152.0 ms（`228.3 ms`，1.50×） | 14.0 ms | 24.5 ms |
| **Nikon D300S**（`DSC_3485` / `DSC_3504.NEF`） | 12.5 MP / 8.9–9.3 MB | 0.26–0.29 ms | 44.2–44.8 ms（`68.5–69.1 ms`，1.54–1.55×） | 5.5–5.6 ms | 10.0–11.0 ms |

> **測試前提與已知限制**：
> - `*` `rawpicker` 解碼計時包含完整 EXIF / MakerNote 原廠 AF 框解析、色彩矩陣與黑電平掃描準備，而 `rawler` 基準僅計算純像素解碼，因此 12.2 MP 小檔相差約 1 ms。
> - **冷啟動與讀卡機 I/O**：上表為本機硬碟熱快取數據；直接讀取慢速 SD 讀卡機或外接硬碟冷啟動時，開夾與首次載入仍受限於儲存介面速度。
> - **超出預讀視窗的冷切圖**：快速連按方向鍵超過背景預讀緩衝（`+1` / `+2` / `-1`）時，45 MP 單條帶無失真 RAW（如 Z8 NEF）仍會出現約 180–200 ms 的解碼等待。
> - **硬體與格式差異**：未配備獨立 GPU 或在無硬體加速環境退回軟體渲染器時，GPU 顯影與熱圖耗時會明顯增加；Nikon `HE`/`HE*` 與 Canon `C-RAW` 則改走備援或顯示內嵌 JPEG。
> - **無跨軟體實測宣稱**：上表僅對照本專案自研解碼器與 `rawler` 預設路徑，未包含與 Lightroom、Photo Mechanic 或 FastRawViewer 的實測跑分比較。

---

## 我的相機支援嗎？

`rawpicker` 支援掃描並開啟 `.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF` 五種副檔名。主流無失真／壓縮 RAW 都會直接進入高速 GPU 顯影；其餘受支援機型由內建引擎自動備援；少數不支援的特殊壓縮格式會自動安全顯示內嵌 JPEG 預覽，依然可以正常瀏覽與選片。

| 廠牌與格式 | 代表支援機型 | 選片體驗與原生功能 | 已知限制與降級說明 |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z 無反**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` 等<br>**DSLR**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3`/`D700`/`D300` 等 | 12/14-bit 無失真與有失真高速解碼、Z/DSLR 原生對焦框與合焦狀態、依 `Picture Control` 自動對應 `.dcp`、支援 NX Studio `[RAW]` `.cube` LUT、Z8/Z9 暗部黑電平自動標記與無損修復、內建微距鏡規格（`Z MC 50`/`105` 等） | 高效率 RAW（`HE` / `HE*`）不在高速解碼範圍內，將交由備援或安全降級顯示內嵌 JPEG 預覽 |
| **Sony** (`.ARW`) | **Alpha / ZV / Cinema**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` 等<br>**DSLR / SLT**：`SLT-*`、`DSLR-*` | 無失真壓縮、未壓縮 16-bit、ARW2 高速解碼；精確 AF 框與有效光圈讀取；依 `CreativeStyle` 自動對應 `.dcp`；內建 `FE 90mm`/`50mm` 微距鏡規格 | 舊款 `DSC-R1` 不走未壓縮高速路徑，改由內建備援處理 |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M 無反**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS DSLR**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、Rebel / Kiss 等 | CR2 與 CR3 無失真高速解碼、多點合焦整合主對焦框、依 `PictureStyle` 自動對應 `.dcp`、內建 `RF 100mm`/`EF 100mm` 微距鏡規格 | `C-RAW`（有失真壓縮）不在高速解碼範圍內，將交由備援或降級顯示內嵌 JPEG 預覽 |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **MFT 無反**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` 等<br>**Four Thirds DSLR**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit 無失真與 12-bit Packed 高速解碼、原生 AF 目標點、依 `Picture Mode` 自動對應 `.dcp`、微距有效光圈估算、內建 `M.Zuiko 90mm`/`60mm`/`30mm` 微距鏡規格 | 非標準 2×2 Bayer 或特殊格式將自動降級顯示內嵌 JPEG 預覽 |

---

## 常用快速鍵

| 快速鍵 | 功能 |
| --- | --- |
| `P` 或 `S` | 標記為 **Pick（保留）**（再按一次取消） |
| `X` | 標記為 **Reject（淘汰）**（再按一次取消） |
| `U` | 清除標記（Unmarked） |
| `G` / `Enter` | 切換格狀檢視（Grid）與單張檢視（Detail） |
| `←` / `→`（或 `A` / `D`） | 上一張／下一張照片 |
| `Space` 或 `Z` | 以對焦點為中心，在 `Fit` 與 `100%` 之間快速切換 |
| `H` | 開關對焦銳利度熱圖 |
| `F` | 開關原廠 AF 對焦框／`MF` 徽章 |
| `C` | 開關 14-bit RAW 高光過曝／暗部死黑裁切警示 |
| `R` | 切換真實 RAW 顯影與機身內嵌 JPEG 對照 |
| `0` / 滾輪 / 雙指縮放 | 重設縮放為 Fit ／ 連續縮放（附 `100%` 吸附） |

<details>
<summary>查看完整快速鍵（含鍵盤縮放級距與格狀方向鍵）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓` 移動選取格位，`Enter` 開啟單張檢視。
- **Detail View 縮放預設**：`Ctrl`/`Cmd` + `+`/`=` 放大一級、`Ctrl`/`Cmd` + `-` 縮小一級（`6.25%` – `400%`）；滾輪／雙指支援連續指數縮放（`100% ±3%` 自動吸附）。

</details>

---

## 下載與安裝

前往 **[GitHub Releases 最新版本頁面](https://github.com/jyuny1/rawpicker/releases/latest)** 下載對應系統的預編譯檔案（解壓縮或拖進應用程式即可使用）：

- **Windows（64-bit）**：下載最新 Release 中的 Windows 壓縮檔（或執行檔）直接執行。需要支援 Vulkan 或 DirectX 12 的顯示卡驅動。
- **macOS**：Apple Silicon（M1–M4 / arm64）推薦下載體積較小的 `rawpicker-macos-apple-silicon-vX.Y.Z.dmg`，Intel Mac 或跨架構使用可下載 `rawpicker-macos-universal-vX.Y.Z.dmg`（Apple Silicon & Intel Universal），開啟後將 `rawpicker.app` 拖入「應用程式」即可。
  - **首次開啟提示**：首次開啟若出現 macOS Gatekeeper 阻擋，請至 **系統設定 → 隱私權與安全性 → 仍要打開**，或在終端機執行 `xattr -cr /Applications/rawpicker.app`。請勿修改 `.app` 套件內部檔案以免破壞簽章。
- **Linux**：請參考下方開發者專區從原始程式碼編譯。

---

## 進階設定與開發者專區

<details>
<summary>設定色彩設定檔與 3D LUT：匯入 Adobe `.dcp`、標準 sRGB `.cube` 與 Nikon NX Studio RAW LUT</summary>

### 匯入 Adobe `.dcp` 相機色彩設定檔
- **在 App 內直接匯入（推薦）**：點選頂部 `DCP: Import...` 或 `··· → Manage DCP Profiles...`，會自動偵測本機 Adobe CameraRaw / Adobe DNG Converter 的設定檔資料夾，也支援手動選擇自訂 `.dcp` 檔案或資料夾，匯入後即時生效免重開。
- **命令列匯入**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
預設設定檔庫位置與環境變數 `RAWPICKER_PROFILES` 說明請參閱 [`docs/dcp-library.md`](docs/dcp-library.md)。

### 匯入與製作 `.cube` 3D LUT（全廠牌標準 sRGB LUT 與機身校準 RAW LUT）
- **標準 sRGB 創意 `.cube` LUT（適用所有相機廠牌，預設關閉）**：點選上方工具列 **`LUT: Off` → `Import .cube LUT...`** 即可匯入任意標準 3D `.cube` 檔（存於設定檔庫 `luts/` 資料夾，也可直接用 `Open LUT Folder...` 放入後按 `Rescan LUTs`）。選用後以兩段式管線（`DCP 或線性矩陣 → sRGB 3D LUT`）疊加，即時同步於檢視與 `Export JPG`，且重啟後會記住你的選擇。
- **機身校準 `[RAW]` `.cube` LUT（如 Nikon NX Studio Picture Control）**：使用 `clut_tool` 可將任意 Nikon NX Studio Picture Control（含自訂 Creative Picture Control）擷取為機身專屬 RAW `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` 個色塊、`shaper_gamma=2.2`、`wb_applied_cam_rgb`）：
1. 從範本 NEF 產生 HALD CLUT `.NEF`：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. 於 Nikon NX Studio 開啟 `<hald.NEF>`，套用目標 Picture Control 並匯出為未壓縮 8-bit 或 16-bit RGB `.tif`。
3. 擷取 `.cube` 檔（建議加上 `--camera-model` 標記機身型號）：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>] [--camera-model "Nikon Z 8"]
   ```
4. 透過 **`LUT` → `Import .cube LUT...`** 匯入（自動歸檔至 `<profiles>/luts/<Vendor>/<Model>/<name>.cube`），從 `LUT` 下拉選單選取 `<name> [RAW]` 即可套用並跨重啟記住；瀏覽其他機身照片時會自動安全略過（不誤套）。

</details>

<details>
<summary>設定 Google Drive 個人 OAuth 備份與本機資料儲存路徑</summary>

### Google Drive OAuth 設定步驟
1. 在 Google Cloud Console 建立專案並啟用 **Google Drive API**。
2. 建立類型為 **Desktop app** 的 OAuth 用戶端並下載 JSON 檔。
3. 在 `rawpicker` 備份視窗點選 `Import Client JSON...`，再點選 `Sign in with Google` 透過系統瀏覽器與 `127.0.0.1` loopback 完成授權。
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
<summary>給開發者：純 Rust 解碼架構、CLI 工具清單與從原始程式碼建置</summary>

### 純 Rust 快速解碼與 GPU 管線細節
- **解碼層（`src/decode/`）**：自研 `fast_nef.rs`（12/14-bit 無失真單條帶／連續多條帶與有失真壓縮）、`fast_arw.rs`（512×512 分塊 LJPEG Rayon 平行解碼、16-bit 未壓縮、ARW2）、`fast_cr2.rs`（64-bit SWAR 反填充 LJPEG）、`fast_cr3.rs`（零複製 ISOBMFF + 64-bit Rice 平行 CRX）、`fast_orf.rs`（12/14-bit 無失真與 Packed MSB32），其餘格式交由 `rawler 0.8` 備援。
- **GPU 顯影管線（`src/gpu_raw/`）**：以純 Rust + `wgpu` 共用裝置零回讀設計，含 Tier 1 VRAM Slot Ring（16-bit Bayer + `Rgba16Float` Mipmap `L1..L5`）、Tier 2 CPU 解碼 LRU 與方向適應性預讀、1:1 5×5 MHC ROI 去馬賽克，以及 `Order::G` 線性 Bayer 對焦熱圖（`src/focus_gpu.rs`）與 CIE 1960 UCS（Robertson）白平衡（`src/wb.rs`）。
- **中繼資料解析（`src/meta/`）**：純 Rust TIFF / EXIF / ISOBMFF / MakerNote 解析（Nikon `AFInfo2` 與 Multi-CAM 3500DX/FX 51 點格網、Sony `0x2027`/`0x2037`/`0x202A`、`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、Olympus 子 IFD 與 `FocalPlaneDiagonal`）。

### 執行檔（Binaries）

| 執行檔 | 原始程式碼 | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | 原生 `eframe`/`egui` + `wgpu` RAW 檢視與選片 GUI（預設執行檔，可傳入 `[folder_or_raw_path]`） |
| `focus_map` | `src/bin/focus_map.rs` | 批次 CLI 對焦分析工具（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 產生器（`generate`）與 `.cube` 擷取器（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe CameraRaw `.dcp` 匯入與 `index.tsv` 建立工具 |

### 從原始程式碼建置（Windows / macOS / Linux）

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

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）—Nikon Z8/Z9 各 CFA 通道黑電平 `-1 LSB` 缺口偵測與修復演算法。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）—Nikon 無失真 Huffman 編解碼與 NEF TIFF/SubIFD 重編碼架構。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)**—Nikon `AFInfo2` 對焦點視覺化設計靈感。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)**—兩鍵選片流程與非對稱預讀設計靈感。
- 使用 [`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster) 與 [`rfd`](https://crates.io/crates/rfd) 建置。

---

## 授權條款

本專案採用 GNU General Public License v3.0 或更新版本（`GPL-3.0-or-later`）授權，詳見 [`LICENSE`](LICENSE) 與 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)。
