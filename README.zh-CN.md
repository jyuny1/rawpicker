# rawpicker

[繁體中文](README.md) | **简体中文** | [English](README.en.md) | [日本語](README.ja.md)

### 一天 300+ 张、一趟潜旅 3,300+ 张 RAW 挑花眼？进 Lightroom 前的免导入 RAW 选片工具

潜水回来打开存储卡，里面塞满几百甚至上千张几乎一模一样的连拍 RAW：不导入 Lightroom 看不清焦点和暗部细节，全部导入又会把笔记本拖慢、把目录撑爆。使用 `rawpicker`，**无需导入、无需建目录、绝不改动原文件**，一眼看清哪张真正合焦、哪张水下偏色和暗部拉得回来，两个按键就能把几千张筛成几十张精选，只把真正值得修的照片送进 Lightroom。

**Windows & macOS 原生运行** · **支持 Nikon / Sony / Canon / OM SYSTEM** · **原文件夹 100% 只读安全**

**[立即下载最新版（Windows / macOS）](https://github.com/jyuny1/rawpicker/releases/latest)** · [性能实测](#性能实测与加速机制) · [我的相机支持吗？](#我的相机支持吗) · [常用快捷键](#常用快捷键)

> [!IMPORTANT]
> **首次运行注意事项（v1.3.3+ · Windows / macOS）**  
> 本项目为免费开源软件，预编译包均由 GitHub Actions 公开构建，但尚未购买商业代码签名证书，因此**首次打开**会触发系统安全提示（仅需放行一次，之后即可直接双击打开）：
> - **Windows（SmartScreen 蓝色提示窗）**：看到“Windows 已保护你的电脑”时，点击 **“更多信息（More info）”→“仍要运行（Run anyway）”**；或右键 `rawpicker.exe` → **属性** → 勾选底部 **“解除锁定（Unblock）”** 后再运行。
> - **macOS（Gatekeeper 拦截）**：将 `rawpicker.app` 拖入“应用程序”并首次打开后，前往 **系统设置 → 隐私与安全性** 底部点击 **“仍要打开（Open Anyway）”**，或在终端执行 `xattr -cr /Applications/rawpicker.app`。

![rawpicker 视图界面](docs/images/detail-view.png)

## 4 步从几千张水下 RAW 中果断筛出精选

### 1. 免导入直接浏览：拖入文件夹即可翻片，绝不碰原文件

![打开或拖放 RAW 文件夹（Welcome 欢迎页）](docs/images/welcome.png)

![网格快速浏览](docs/images/grid-view.png)

- **免导入直接浏览**：把当天拍的文件夹拖进窗口，仅读取文件头即可展开几百张 RAW 的缩略图及光圈／快门／ISO，无需苦等 Lightroom 跑进度条。
- **专注处理未决定的照片**：支持按拍摄时间或文件名排序，随时切换 `All` / `Picked` / `Rejected` / `Unmarked` / `BL Issue`，选到一半去吃饭或休息，回来也能无缝续选。
- **100% 只读更安心**：所有 `Pick` / `Reject` 标记均保存在系统独立应用数据目录中，**绝不会往存储卡或原文件夹里写入多余文件，也不会修改原图**。

---

### 2. 连拍 20 张哪张最实？一键锁定对焦点 100% 验焦 + 锐度热图揭晓

![对焦点 100% 放大查清晰度与 Pick / Reject 标记](docs/images/focus-zoom-100.png)

![对焦锐度热图](docs/images/focus-heatmap.png)

拍摄微距或游动中的鱼群时，水流晃动加上不足 1 mm 的景深，20 张连拍在缩略图上几乎看不出差别，但往往只有 1–2 张真正把焦点落在了眼睛上：

- **一眼看到相机当时的合焦位置**：直接叠加显示 Nikon / Sony / Canon / OM SYSTEM 原厂 AF 对焦框，并明确标示手动对焦（`MF`）或未合焦状态（`OOF`）。
- **按一下 `Space` 快速验焦，按 `P` 保留、`X` 淘汰**：告别逐张鼠标放大、四处拖拽——按下 `Space` 或 `Z` 直接以对焦点为中心跳至 `100%` 视图，切换下一张同样自动对准新对焦点，确认清晰按 `P` 保留、跑焦按 `X` 淘汰。
- **锐度热图（`[H]`）一锤定音**：肉眼在两张相近画面间犹豫不决时，按 `H` 叠加对焦锐度热图，焦点峰值落在生物眼睛还是身后珊瑚上一目了然。
- **水下微距光学与衍射检查（`Optics Performance`）**：
  - 结合水下折射率（`n = 1.333`）自动计算**有效光圈**、**对焦距离**、**放大倍率**与**景深**，内置水下湿式微距镜（`Diopter`：`+5` / `+10` / `+15` / `+20`）切换。
  - 绿／黄／红三段式衍射量表按机身像素间距直观标示当前有效光圈在 `100%` 原图下的状态（`Clear`／`Softening`／`Soft`）；鼠标悬停在量表上还能查看艾里斑尺寸，以及 `100%`、`4K` 与 `Phone/Web` 三种输出尺寸的衍射上限与锐度评估——不仅帮你判断画面变软原因，也方便在下一潜前调整光圈。

![水下微距光学与三段式衍射量表提示](docs/images/optics-diffraction.png)

---

### 3. 暗部偏青救不救得回？选片现场直接试拉 RAW 色温与原厂色彩

![色彩与视图工具菜单](docs/images/pipeline-menu.png)

水下 RAW 直出常常偏蓝绿、欠曝，或者闪光灯距离太近导致白沙和海兔过曝。很多人因为不确定“进 Lightroom 能不能拉回来”，结果把几百张“待定片”全都留了下来：

- **现场快速验证可救性**：右侧 `Tone` 面板基于完整 RAW 数据实时调节色温（`2000K`–`50000K`）、曝光、对比度、高光、阴影、白色与黑色。随手拉一下就能确认暗部细节是否健在、色彩能否自然还原，随即果断按 `P` 保留或 `X` 淘汰。
- **高光过曝／暗部死黑警示（`[C]`）**：按 `C` 立即高亮标出已经溢出的死白（红）与死黑（蓝）区域，无需凭感觉猜测。
- **一键对比机身预览（`[R]`）**：随时按 `R` 在“实时 RAW 渲染”与“机身内嵌 JPEG”之间切换对照。
- **可选配相机色彩配置文件（`.dcp`）与自定义 3D LUT（`.cube`，均默认关闭）**：`Camera Matching DCP` 与 `3D LUT` **默认均关闭**（不影响快速过片与验焦流程）；如果希望还原 Lightroom 色彩或预览个人调色风格，可直接从顶部工具栏导入原厂／Adobe `.dcp`（自动匹配 RAW EXIF 记录的机身色彩风格），并按需选用标准 sRGB 创意 `.cube` LUT（全品牌通用、支持 `DCP + sRGB LUT` 叠加）或机身校准 `[RAW]` `.cube` LUT，重启后自动记住你的选择（详见下方步骤）。

> **与 Lightroom 的衔接方式**：右侧 `Tone` 试调仅用于选片时的实时判断及 `Export JPG` 导出，**不会改动原始 RAW，也不会写入 Lightroom `.xmp` 星级或修图参数**，保证导入 Lightroom 的是完全干净的原文件。

---

### 4. 筛选完毕轻松收尾：只把精选送进 Lightroom，或在船上直接出图分享

![整理入选 RAW 至 _Picked_RAWs/](docs/images/move-picked.png)

- **把几千张收拢为一个精选文件夹（`Move Picked...`）**：
  - 选完一键即可将所有 `Picked` 照片归集到 `_Picked_RAWs/` 子文件夹，接下来 **Lightroom 只需导入这几十张精选即可**，大幅缩短导入耗时，避免数千张废片塞满目录。
  - 支持 **移动（Move，带一键 `Undo Move` 撤销不怕误操作）** 与 **复制（Copy）** 两种模式，并可一并带上已有的 `.xmp`/`.dop` 附属文件及成对 `.jpg`。

![批量导出 JPG](docs/images/export-jpg.png)

- **无需打开 Lightroom，潜旅现场即可出图分享（`Export JPG`）**：
  - 刚上船或在酒店想先挑几张发给潜伴或分享到社交平台？直接把 `Picked` 照片连同刚才试调好的 `Tone` 色温与明暗效果，批量导出为高画质 JPEG。
  - 支持自选 `sRGB` / `Display P3` / `Adobe RGB`（自动嵌入 ICC v2 配置文件）、长边缩放尺寸（原尺寸 / `3840` / `2560` / `2048` / `1920`）与屏幕锐化，并完整保留原始 EXIF 与 GPS 信息。

---

## 照片多到无从下手？为什么不直接在系统文件夹或 Lightroom 里选？

高产的水下摄影师一天 3–4 潜轻松拍出 300+ 张，一趟船宿或潜旅下来，存储卡里攒下 3,300+ 张 RAW 是家常便饭。真正让选片耗时的往往不是手速，而是**“缩略图看起来都差不多，却拿不准哪张值得留”**：

- **直接在系统文件夹选片**：翻看 RAW 卡顿、看不到对焦框，显示的也只是压缩过的水下蓝绿预览图——既不确定鱼眼有没有合焦，也看不出暗部拉不拉得回来，最后不是误删好片，就是怕删错干脆全留。
- **全部导入 Lightroom 再选片**：几千张还没开始挑，就得先干等导入和生成预览；选完后，数千张跑焦、满屏浮游物的废片还留在目录里占硬盘，事后清理更折腾。

`rawpicker` 一次消除了这两种流程的痛点，专注帮你在**进 Lightroom 之前果断决定留还是删**：

| 选片时最容易卡壳的环节 | 系统文件夹看图<br>（Finder / 文件资源管理器） | 全部导入 Lightroom 再选片 | 先用 `rawpicker` 选片，<br>精选再进 Lightroom |
| --- | --- | --- | --- |
| **打开几百／几千张照片的等待时间** | 常缺原生 RAW 支持或缩略图加载慢，连拍切图卡顿 | 需先建目录、全部导入并等待预览生成 | 拖入文件夹即可浏览，仅读取文件头展开缩略图与 EXIF（实测热缓存 < 0.3 ms/张），无需导入 |
| **连拍几十张，分不清哪张最锐** | 没有相机对焦框，每张都要手动放大、拖动找眼睛 | 默认不显示各家原厂 AF 对焦框，也没有锐度热图 | 直接显示原厂 AF 框，`Space` 一键 100% 锁定对焦点，`H` 开启锐度热图一眼分高下 |
| **水下又暗又偏青，拿不准救不救得回** | 只看机身内嵌 JPEG，很难判断暗部细节与过曝边界 | 必须等全部导入完成才能进修改照片模块试调 | GPU 实时渲染真实 RAW，选片现场就能试拉色温与曝光，按 `C` 立即看出哪里真正溢出 |
| **选完整理怕手滑、怕撑爆目录** | 手动挑文件复制容易漏掉成对 JPG 或附属文件 | 数千张废片全进目录占空间，事后还得再删一遍 | 选片标记存于外部目录，绝不改动原文件夹；`Move Picked`（支持 Undo）轻松归集 `_Picked_RAWs/` |
| **最适合的环节** | 临时查看单张文件 | 精修调色、成片管理、最终交付 | **潜水归来第一关：有依据地快速去粗取精** |

---

## 潜旅内置实用工具

### 还原 Lightroom 色彩与自定义 3D LUT：应用内导入 `.dcp` 与 `.cube`（默认均关闭）

> **为什么默认不开启 DCP 与 3D LUT？**  
> `rawpicker` **默认不会开启 `Camera Matching DCP` 与 `3D LUT`**（也不内置第三方 `.dcp` 或 `.cube` 文件），因为这两项并非核心选片与验焦的必要条件——不装任何配置文件也能直接浏览、验焦并判断曝光与白平衡。如果你想还原 Lightroom 色彩或预览个人水下／风格 3D LUT，只需在应用内导入即可（导入后自动开启，之后也可通过顶部工具栏或右上角 `···` 菜单随时开关）。

无需命令行操作，在界面内按以下步骤即可导入并切换：

![Color Profiles (DCP) 管理窗口](docs/images/dcp-import-modal.png)

1. **打开 DCP 配置文件管理窗口**：未导入前，顶部工具栏会直接显示 **`DCP: Import...`**，点击即可打开 `Color Profiles (DCP)` 窗口（之后也可随时通过右上角 **`··· → Manage DCP Profiles...`** 打开）。
2. **按你的电脑环境导入 `.dcp`**（导入后立即热重载生效，无需重启应用，绝不修改原有 Adobe 文件夹）：
   - **电脑已安装 Lightroom / Adobe Camera Raw**：自动检测本机 Adobe 配置文件目录，直接点击 **`Import from Adobe`** 即可完成（可勾选 `Supported brands only` 仅导入支持的四大品牌，更省空间）。
   - **出行笔记本未安装 Lightroom**：窗口内直接提供免费的 **`Download Adobe DNG Converter`** 入口（Adobe 官方免费工具，无需订阅 Creative Cloud），安装后依次点击 `Re-scan` → `Import from Adobe` 即可获取全套原厂配置（导入完成后可放心卸载 DNG Converter）。
   - **自制水下校色或第三方 `.dcp`**：直接点击 **`Import from Folder...`** 或 **`Import .dcp Files...`** 加载。

![顶部工具栏切换相机 DCP 色彩配置文件](docs/images/dcp-profile-picker.png)

3. **看图时实时切换相机 DCP 色彩风格**：导入完成后，**`DCP`** 下拉菜单会自动匹配每张 RAW 文件 EXIF 中记录的机身色彩配置（Nikon `Picture Control`／Sony `Creative Style`／Canon `Picture Style`／Olympus & OM SYSTEM `Picture Mode`），并直接在顶部工具栏显示当前匹配名称（如 `DCP: Standard`、`DCP: FL`、`DCP: Natural`），可随时在 `Off`、`Match Camera EXIF` 及各机身手动覆盖配置间切换。

![顶部工具栏导入与切换 .cube 3D LUT](docs/images/lut-picker.png)

4. **按需叠加标准 sRGB 创意 `.cube` LUT 或机身 `[RAW]` LUT**：点击顶部工具栏 **`LUT: Off`** → **`Import .cube LUT...`**（或通过 **`Open LUT Folder...`** 批量放入后点击 **`Rescan LUTs`**），即可加载任意标准 3D `.cube` 文件（全品牌通用，叠加在 DCP 或线性矩阵之后并同步应用于 `Export JPG`）或机身校准 `[RAW]` `.cube` LUT（如 Nikon Z8 的 `NX_Studio.cube`，查看其他机身照片时自动安全旁路）。`LUT` 默认关闭且无模糊的 Auto 模式，重启后会自动记住你选择的 `.cube` LUT。
   - **同时选中 `DCP` 与 `LUT` 时会发生什么？**
     - **DCP + 标准 sRGB 创意 LUT（`profiles/luts/*.cube`）→ 两段叠加**：先由 DCP 完成相机色彩还原与色调曲线并转至 sRGB，再叠加第二段 3D LUT 调色（实时预览与 `Export JPG` 完全一致）；顶部 **`DCP:`** 与 **`LUT:`** 均保持启用亮白状态，可随时独立切换。

       ![同时开启 DCP 与标准 sRGB 3D LUT 两段叠加](docs/images/dcp-lut-stack.png)

     - **DCP + 机身校准 `[RAW]` LUT（`profiles/luts/<Vendor>/<Model>/*.cube`）→ `[RAW]` LUT 接管并暂时旁路 DCP**：`[RAW]` LUT 直接处理白平衡后的传感器原始信号，因此会暂时跳过 DCP（顶部 **`DCP:`** 变灰并在悬停时提示旁路状态，不清除原本的 DCP 开关）；切换至其他机身照片时 `[RAW]` LUT 自动旁路并无缝改走 DCP，而在 `[RAW]` LUT 生效时主动点选任一 DCP 会自动将 LUT 切为 `Off` 使 DCP 立即生效。

       ![机身校准 RAW LUT 生效时暂时旁路 DCP](docs/images/dcp-lut-raw-bypass.png)

---

### Nikon Z8 / Z9 专属：暗部偏色与黑电平异常自动检测及无损修复

![Nikon Z8 黑电平修复](docs/images/nikon-bl-fix.png)

- **什么是 Z8 / Z9“黑电平异常”？**
  Nikon Z8 / Z9 在特定 ISO 下，RAW 数据中代表最暗部的黑电平基准值偶尔会出现微小的 `-1` 偏移，且 R/G/B 像素间的偏移并不一致。日常明亮场景下几乎不可察觉，但在拍摄**黑水（Blackwater）、夜潜或纯黑背景**照片时，一旦进 Lightroom 提亮阴影或降噪，就容易冒出**不自然的偏绿／偏品红暗部偏色、色调断层或块状彩噪**。
- **`rawpicker` 自动为你排雷**：
  - 网格视图下会自动检测受影响文件，并显示琥珀色 `Z8 BL` 徽标，无需肉眼逐张排查。
  - 看图时实时应用修正，并支持单张导出、批量导出或在执行 `Move Picked` 时自动生成**比特级无损修复 `.NEF`**（保留原文件不覆盖，100% 保留原始 EXIF、优化校准与内嵌预览），让你在进 Lightroom 拉阴影前彻底解决隐患。

---

### 潜旅云端备份（Google Drive）

在船宿或酒店连上 Wi-Fi 后，打开右上角 `···` 菜单中的 `Backup to Google Drive...`，即可将整个文件夹或仅精选照片备份至个人 Google Drive：

- 自动按 EXIF 拍摄日期分目录归档（`<备份文件夹>/<年>/<YYYY-MM-DD>/<文件名>`）。
- 内置 SHA-256 去重检测与上传后完整性校验，网络中断续传也不会产生重复文件。
- 采用最小权限（`drive.file`），仅访问由 `rawpicker` 上传的文件，绝不写入本地照片文件夹。

---

## 性能实测与加速机制

`rawpicker` 的流畅体验来自四项具体的架构设计，而不是只看缩略图预览：

- **仅读文件头展开网格缩略图**：打开文件夹时不建目录、不解码全尺寸 RAW，仅提取文件头内嵌预览图与 EXIF。
- **自研纯 Rust RAW 解码器**：针对 Nikon / Sony / Canon / OM SYSTEM 主流无损及分块压缩格式实现快速解码路径（对比通用 `rawler` 引擎可减少约 20%–37% 解码耗时；Sony 分块 `.ARW` 还启用多核并行解码）。
- **方向自适应预读 + 多层缓存**：后台线程按浏览方向自动预读相邻照片（`+1` / `+2` / `-1`），配合 Tier 1 GPU 显存缓存槽与 Tier 2 CPU 解码 LRU；命中缓存时切图可直接从显存渲染，无需重复解码。
- **GPU 零回读渲染与按需热图**：16-bit Bayer 上传至 GPU 后直接生成 `Rgba16Float` 多级 Mipmap，缩放、拖拽与 `Tone` 试调均在 GPU 着色器实时完成；对焦锐度热图按需计算，未按 `H` 不影响常规翻片速度。

### 本机实测数据

测试环境：Windows（x86_64）、AMD Ryzen 7 3700X（8 核 16 线程）、NVIDIA GeForce RTX 2070 SUPER（Vulkan）、本地硬盘（系统文件缓存热态）；文件头提取、解码与 GPU 上传各测 5 次取中位数，GPU 锐度热图测 3 次取中位数。

| 机型与测试文件 | 像素 / 大小 | 文件头缩略图 + EXIF | `rawpicker` 解码<br>（对照 `rawler`） | GPU 上传 + Mipmap 渲染 | GPU 锐度热图<br>（按 `H` 才算） |
| --- | --- | ---: | ---: | ---: | ---: |
| **Sony A7R V**（`DSC09047.ARW`） | 61.2 MP / 61.5 MB | 0.09 ms | 44.9 ms（`53.9 ms`，1.20×） | 24.3 ms | 42.0 ms |
| **Sony A7S III**（`DSC01381.ARW`） | 12.2 MP / 12.8 MB | 0.07 ms | 13.2 ms（`12.1 ms`，0.91×*） | 6.6 ms | 11.3 ms |
| **Nikon Z 8**（`_UMA1196` / `_BWD1286.NEF`） | 45.7 MP / 51–53 MB | 0.07 ms | 180–187 ms（`280–298 ms`，1.56–1.59×） | 18.7–19.1 ms | 32.3–35.5 ms |
| **Canon EOS 5D IV**（`5F1A6868.CR2`） | 31.3 MP / 35.7 MB | 0.07 ms | 152.0 ms（`228.3 ms`，1.50×） | 14.0 ms | 24.5 ms |
| **Nikon D300S**（`DSC_3485` / `DSC_3504.NEF`） | 12.5 MP / 8.9–9.3 MB | 0.26–0.29 ms | 44.2–44.8 ms（`68.5–69.1 ms`，1.54–1.55×） | 5.5–5.6 ms | 10.0–11.0 ms |

> **测试前提与已知限制**：
> - `*` `rawpicker` 解码计时包含完整 EXIF / MakerNote 原厂 AF 框解析、色彩矩阵与黑电平检测准备，而 `rawler` 基准仅含纯像素解码，因此 12.2 MP 小文件相差约 1 ms。
> - **冷启动与读卡器 I/O**：上表为本地硬盘热缓存结果；直接读取慢速 SD 读卡器或外接移动硬盘冷启动时，建图与首次加载仍受存储接口速度制约。
> - **超出预读窗口的冷切图**：快速连按方向键超出后台预读窗口（`+1` / `+2` / `-1`）时，45 MP 单条带无损 RAW（如 Z8 NEF）仍会出现约 180–200 ms 的解码等待。
> - **硬件与格式差异**：无独立显卡或在无硬件加速环境下回退至软件渲染器时，GPU 渲染与热图耗时会明显上升；Nikon `HE`/`HE*` 与 Canon `C-RAW` 则改走兼容引擎或显示内嵌 JPEG。
> - **不做跨软件跑分宣称**：上表仅对比本项目自研解码器与 `rawler` 默认路径，未包含与 Lightroom、Photo Mechanic 或 FastRawViewer 的实测对比。

---

## 我的相机支持吗？

`rawpicker` 支持扫描并打开 `.NEF`、`.ARW`、`.CR2`、`.CR3`、`.ORF` 五种 RAW 格式。主流无损／压缩 RAW 会直接进入高速 GPU 渲染管线；其余受支持机型通过内置兼容引擎无缝解码；少数未支持的特殊压缩格式会自动安全回退至内嵌 JPEG 预览，确保浏览与选片不中断。

| 品牌与格式 | 代表支持机型 | 选片体验与原生支持 | 已知限制与回退说明 |
| --- | --- | --- | --- |
| **Nikon** (`.NEF`) | **Z 微单**：`Z 8`、`Z 9`、`Z 6_2`、`Zf`、`Zfc`、`Z30`、`Z50`、`ZR` 等<br>**单反**：`D850`、`D750`、`D500`、`Df`、`D7000`–`D7500`、`D3`/`D700`/`D300` 等 | 12/14-bit 无损与有损高速解码、Z/单反原厂对焦框与合焦状态、按 `Picture Control` 自动匹配 `.dcp`、支持 NX Studio `[RAW]` `.cube` LUT、Z8/Z9 暗部黑电平自动检测与无损修复、内置微距镜头参数（`Z MC 50`/`105` 等） | 高效率 RAW（`HE` / `HE*`）不走高速解码路径，将交由兼容引擎或安全回退显示内嵌 JPEG 预览 |
| **Sony** (`.ARW`) | **Alpha / ZV / 电影机**：`ILCE-7RM5`、`7SM3`、`7M4`、`6xxx`、`ZV-*`、`FX3`、`FX30`、`NEX-*` 等<br>**单反 / 单电**：`SLT-*`、`DSLR-*` | 无损压缩、未压缩 16-bit、ARW2 高速解码；精确 AF 框与有效光圈读取；按 `CreativeStyle` 自动匹配 `.dcp`；内置 `FE 90mm`/`50mm` 微距镜头参数 | 老款 `DSC-R1` 不走未压缩高速路径，改由内置兼容引擎处理 |
| **Canon** (`.CR2`, `.CR3`) | **EOS R / M 微单**：`R1`、`R3`、`R5`、`R6`、`R7`、`R8`、`R10`、`R50`、`R100`、`RP`、`R`、`M*`<br>**EOS 单反**：`1D X`、`5D`、`6D`、`7D`、`70D`–`90D`、Rebel / Kiss 等 | CR2 与 CR3 无损高速解码、多点合焦合并主对焦框、按 `PictureStyle` 自动匹配 `.dcp`、内置 `RF 100mm`/`EF 100mm` 微距镜头参数 | `C-RAW`（有损压缩）不走高速解码路径，将交由兼容引擎或回退显示内嵌 JPEG 预览 |
| **Olympus /<br>OM SYSTEM** (`.ORF`) | **M4/3 微单**：`OM-1`、`OM-5`、`E-M1*`、`E-M5*`、`E-P*`、`PEN-F` 等<br>**4/3 单反**：`E-1`、`E-3`、`E-5`、`E-30`、`E-300` | 12/14-bit 无损与 12-bit Packed 高速解码、原厂 AF 目标点、按 `Picture Mode` 自动匹配 `.dcp`、微距有效光圈估算、内置 `M.Zuiko 90mm`/`60mm`/`30mm` 微距镜头参数 | 非标准 2×2 Bayer 或未支持格式将自动安全回退显示内嵌 JPEG 预览 |

---

## 常用快捷键

| 快捷键 | 功能 |
| --- | --- |
| `P` 或 `S` | 标记为 **Pick（保留）**（再按一次取消） |
| `X` | 标记为 **Reject（淘汰）**（再按一次取消） |
| `U` | 清除标记（Unmarked） |
| `G` / `Enter` | 切换网格视图（Grid）与单图视图（Detail） |
| `←` / `→`（或 `A` / `D`） | 上一张／下一张照片 |
| `Space` 或 `Z` | 以对焦点为中心，在 `Fit` 与 `100%` 之间快速切换 |
| `H` | 开关对焦锐度热图 |
| `F` | 开关原厂 AF 对焦框／`MF` 徽标 |
| `C` | 开关 RAW 高光过曝／暗部死黑裁切警示 |
| `R` | 切换实时 GPU RAW 渲染与机身内嵌 JPEG 对比 |
| `0` / 滚轮 / 双指缩放 | 重置缩放为 Fit ／ 平滑缩放（`100%` 自动吸附） |

<details>
<summary>查看完整快捷键（含键盘分级缩放与网格导航）</summary>

- **Grid View**：`←` / `→` / `↑` / `↓` 移动网格选中项，`Enter` 打开单图视图。
- **Detail View 分级缩放**：`Ctrl`/`Cmd` + `+`/`=` 放大一档、`Ctrl`/`Cmd` + `-` 缩小一档（`6.25%`–`400%`）；鼠标滚轮／触控板双指支持平滑连续缩放（`100% ±3%` 自动吸附）。

</details>

---

## 下载与安装

前往 **[GitHub Releases 最新版本页面](https://github.com/jyuny1/rawpicker/releases/latest)** 下载对应系统的预编译包，开箱即用：

- **Windows（64 位）**：下载并解压 `rawpicker-win-x86_64-vX.Y.Z.zip`，直接运行 `rawpicker.exe`。需要支持 Vulkan 或 DirectX 12 的显卡驱动。
- **macOS**：Apple Silicon（M1–M4 / arm64）推荐下载体积更小的 `rawpicker-macos-apple-silicon-vX.Y.Z.dmg`，Intel Mac 或跨架构使用可下载 `rawpicker-macos-universal-vX.Y.Z.dmg`（Apple Silicon & Intel 通用版），打开后将 `rawpicker.app` 拖入“应用程序”文件夹即可。
  - **首次打开提示**：首次启动如遇 macOS Gatekeeper 拦截，请前往 **系统设置 → 隐私与安全性 → 仍要打开**，或在终端执行 `xattr -cr /Applications/rawpicker.app`。请勿修改 `rawpicker.app` 包内文件，以免破坏代码签名。
- **Linux**：请参考下方开发者专区从源码编译。

---

## 高级设置与开发者专区

<details>
<summary>色彩配置与 3D LUT：导入 Adobe `.dcp`、标准 sRGB `.cube` 与 Nikon NX Studio RAW LUT</summary>

### 导入 Adobe `.dcp` 相机色彩配置文件
- **应用内导入（推荐）**：点击顶部 `DCP: Import...` 或 `··· → Manage DCP Profiles...`，即可自动检测本机 Adobe Camera Raw / Adobe DNG Converter 配置文件目录，也支持手动导入自定义 `.dcp` 文件或文件夹，导入后实时生效无需重启。
- **命令行导入**：
  ```bash
  cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
  ```
配置文件库路径与环境变量 `RAWPICKER_PROFILES` 详情请参阅 [`docs/dcp-library.md`](docs/dcp-library.md)。

### 导入与制作 `.cube` 3D LUT（全品牌标准 sRGB LUT 与机身校准 RAW LUT）
- **标准 sRGB 创意 `.cube` LUT（全相机品牌通用，默认关闭）**：点击顶部工具栏 **`LUT: Off` → `Import .cube LUT...`** 即可导入任意标准 3D `.cube` 文件（保存至 `<profiles>/luts/`，也可通过 `Open LUT Folder...` 放入后点击 `Rescan LUTs`）。采用两段式管线（`DCP 或线性矩阵 → sRGB 3D LUT`），可与相机配置文件自由叠加，实时预览与 `Export JPG` 完全一致，且重启后会自动记住选择。
- **机身校准 `[RAW]` `.cube` LUT（如 Nikon NX Studio 优化校准）**：使用 `clut_tool` 可将任意 Nikon NX Studio 优化校准（含自定义创意优化校准）提取为机身专属 RAW `.cube` 3D LUT（`LUT_3D_SIZE 33`、`35,937` 个色块、`shaper_gamma=2.2`、`wb_applied_cam_rgb`）：
1. 从模板 NEF 生成 HALD CLUT `.NEF`：
   ```bash
   cargo run --release --bin clut_tool -- generate --template <template.NEF> --out <hald.NEF>
   ```
2. 在 Nikon NX Studio 中打开 `<hald.NEF>`，应用目标优化校准并导出为未压缩 8-bit 或 16-bit RGB `.tif`。
3. 提取 `.cube` 文件（建议使用 `--camera-model` 标注机身型号）：
   ```bash
   cargo run --release --bin clut_tool -- extract --tiff <exported.tif> --out <PictureControlName>.cube [--title <name>] [--camera-model "Nikon Z 8"]
   ```
4. 通过 **`LUT` → `Import .cube LUT...`** 导入（自动归档至 `<profiles>/luts/<Vendor>/<Model>/<name>.cube`），在 `LUT` 菜单中选中 `<name> [RAW]` 即可启用并跨重启记住；查看其他机身型号照片时会自动安全旁路。

</details>

<details>
<summary>Google Drive 个人 OAuth 配置与本地数据目录</summary>

### Google Drive OAuth 配置步骤
1. 在 Google Cloud Console 中创建项目并启用 **Google Drive API**。
2. 创建类型为 **桌面应用（Desktop app）** 的 OAuth 客户端并下载 JSON 文件。
3. 在 `rawpicker` 备份窗口点击 `Import Client JSON...`，再点击 `Sign in with Google`，通过系统默认浏览器与 `127.0.0.1` 本地回环完成授权。
4. 采用最小权限 `drive.file` 作用域，仅对由 `rawpicker` 上传的文件可见；手动上传的文件不会参与去重检测。

### 本地数据目录（100% 不写入照片文件夹）
- **选片标记（Triage）存储路径**：
  - Windows：`%LOCALAPPDATA%\rawpicker\triage\`
  - macOS：`~/Library/Application Support/rawpicker/triage/`（如设置 `XDG_DATA_HOME` 则优先使用）
  - Linux：`$XDG_DATA_HOME/rawpicker/triage/` 或 `~/.local/share/rawpicker/triage/`
- **Google Drive 令牌与哈希缓存**（Unix 下令牌权限为 `0o600`）：
  - Windows：`%LOCALAPPDATA%\rawpicker\gdrive\`
  - macOS：`~/Library/Application Support/rawpicker/gdrive/`
  - Linux：`$XDG_DATA_HOME/rawpicker/gdrive/` 或 `~/.local/share/rawpicker/gdrive/`

</details>

<details>
<summary>开发者信息：纯 Rust 解码架构、CLI 工具清单与源码编译</summary>

### 纯 Rust 高速解码与 GPU 渲染管线
- **解码层（`src/decode/`）**：自研 `fast_nef.rs`（12/14-bit 无损单条带／连续多条带及有损压缩）、`fast_arw.rs`（512×512 分块 LJPEG Rayon 并行解码、16-bit 未压缩、ARW2）、`fast_cr2.rs`（64-bit SWAR 反填充 LJPEG）、`fast_cr3.rs`（零拷贝 ISOBMFF + 64-bit Rice 并行 CRX）、`fast_orf.rs`（12/14-bit 无损与 12-bit Packed MSB32），其余格式由 `rawler 0.8` 兼容回退。
- **GPU 渲染管线（`src/gpu_raw/`）**：纯 Rust + `wgpu` 共享设备零回读架构，包含 Tier 1 显存 Slot Ring（16-bit Bayer + `Rgba16Float` Mipmap `L1..L5`）、Tier 2 CPU 解码 LRU 与方向自适应预读、按需 1:1 5×5 MHC ROI 去马赛克、`Order::G` 线性 Bayer GPU 对焦热图（`src/focus_gpu.rs`）以及 CIE 1960 UCS（Robertson）白平衡计算（`src/wb.rs`）。
- **元数据解析（`src/meta/`）**：纯 Rust TIFF / EXIF / ISOBMFF / MakerNote 解析器（Nikon `AFInfo2` 与 Multi-CAM 3500DX/FX 51 点网格、Sony `0x2027`/`0x2037`/`0x202A`、`FNumber2`/`FocusPosition2`、Canon `AFInfo2`/`AFInfo3`、Olympus 子 IFD 与 `FocalPlaneDiagonal`）。

### 可执行文件（Binaries）

| 可执行文件 | 源码路径 | 用途 |
| --- | --- | --- |
| `rawpicker` | `src/main.rs` | 原生 `eframe`/`egui` + `wgpu` RAW 看图与选片 GUI（默认可执行文件，支持传入 `[folder_or_raw_path]`） |
| `focus_map` | `src/bin/focus_map.rs` | 批量 CLI 对焦分析工具（`--manifest`、`--order L\|G`、`--gpu`、`--no-bl-fix` 等） |
| `clut_tool` | `src/bin/clut_tool.rs` | NX Studio HALD CLUT `.NEF` 生成器（`generate`）与 `.cube` 提取器（`extract`） |
| `dcp_import` | `src/bin/dcp_import.rs` | Adobe Camera Raw `.dcp` 导入与 `index.tsv` 构建工具 |

### 从源码编译（Windows / macOS / Linux）

需安装 Rust 工具链（`cargo` / `rustc`）以及支持 `wgpu`（Vulkan / DX12 / Metal）的显卡驱动：

```bash
cargo build --release --bin rawpicker
```

- 编译产物位于 `target/release/rawpicker`（Windows 为 `target\release\rawpicker.exe`）。
- 附加 `--features mcp` 可启用可选的 `egui_mcp` 自动化检测与截图接口。
- **WSL2 / Linux 交叉编译 Windows 版本**：
  ```bash
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
  cargo build --release --target x86_64-pc-windows-gnu --bin rawpicker
  ```

</details>

---

## 致谢与参考

- **[GoldJohnKing/Save_Z8](https://github.com/GoldJohnKing/Save_Z8)** & **y-g-jiang JO**（MIT）：Nikon Z8/Z9 各 CFA 通道黑电平 `-1 LSB` 缺口检测与修复算法。
- **[pimlu/nef-compactor](https://github.com/pimlu/nef-compactor)**（MIT）：Nikon 无损 Huffman 编解码与 NEF TIFF/SubIFD 重编码架构。
- **[FocusPointsLrC/Focus-Points](https://github.com/FocusPointsLrC/Focus-Points)**：Nikon `AFInfo2` 对焦点可视化设计灵感。
- **[jhangyu/halcyon](https://github.com/jhangyu/halcyon)**：双键选片工作流与非对称预读设计灵感。
- 基于 [`rawler`](https://crates.io/crates/rawler)、[`wgpu`](https://crates.io/crates/wgpu)、[`eframe`](https://crates.io/crates/eframe) / [`egui`](https://crates.io/crates/egui)、[`zune-jpeg`](https://crates.io/crates/zune-jpeg)、[`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)、[`rayon`](https://crates.io/crates/rayon)、[`bytemuck`](https://crates.io/crates/bytemuck)、[`pollster`](https://crates.io/crates/pollster) 与 [`rfd`](https://crates.io/crates/rfd) 构建。

---

## 开源协议

本项目基于 GNU General Public License v3.0 或更高版本（`GPL-3.0-or-later`）开源，详见 [`LICENSE`](LICENSE) 与 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)。
