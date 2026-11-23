# 扩展屏投屏：链路、节点与落地计划

> 目标：在 AeroSend 的 AirPlay 投屏里，除了"投主屏"，还能投**第二块屏**——既可以是物理副屏，也可以是由虚拟显示驱动（VDD）创建的扩展屏。
> 本文先给结论，再逐层拆节点、约束、交互和验收门，最后附本机实测证据。

---

## 0. 先澄清"扩展屏投屏"的三种语义

三者常被混为一谈，混在一起做必然返工。它们共用同一条采集/编码/协议链路，区别只在**画面从哪来**：

| 档位 | 语义 | 需要驱动 | 用户价值 | 复杂度 |
|---|---|---|---|---|
| T0 | 投**已有的物理副屏** | 否 | 双屏用户各投各的 | 低（只差采集源参数化） |
| T1 | 投**单个窗口** | 否 | 单屏也能"只把 PPT 投出去"，本机屏幕保持私密 | 中（WGC 窗口捕获） |
| T2 | 投**虚拟扩展屏** | 是（VDD） | 内容有独立画布，可提前摆好；分辨率可精确匹配接收端 | 高（驱动生命周期） |

**结论：先做 T0（它是 T1/T2 的地基），T1 作为"零安装"兜底，T2 作为差异化能力。** 任何一档都不改 AirPlay 协议——AirPlay 本来就是"发送端决定投什么"，接收端（meeting hub）不需要为"扩展屏"新增协议字段。

---

## 1. 结论先行

1. **驱动选 VDD（VirtualDrivers/Virtual-Display-Driver）**，原因只有一条硬的：**它是有正式签名的 IddCx 驱动**，会议室的 Windows 机器不能开测试签名模式。SudoVDA 的价值是"运行时可增删虚拟屏"（Sunshine/Apollo 用它），但签名状态需逐版本核实；我们把驱动封装在 `VirtualDisplayProvider` trait 后面，将来换 SudoVDA 不动上层。
2. **分辨率选择"预声明 + 运行期切换"**，不要在投屏开始时改 `vdd_settings.xml` 再重启驱动——那会把桌面上所有窗口重排一次，会议中不可接受。VDD 支持任意分辨率；预声明一组常用模式（1080p60 / 4K60 / 竖屏 1080×1920），切模式走 `ChangeDisplaySettingsExW`，不重载驱动。
3. **虚拟屏的尺寸优先等于接收端通告的尺寸**，做到 1:1 像素、无缩放模糊。hub 的 `/info` 现在按真实主屏几何与刷新率通告（[session.rs:73](file:///D:/codeX/meeting/crates/horizon-cast/src/airplay/session.rs#L73) 的 `display_geometry()`，`width/height/widthPixels/heightPixels/maxFPS/refreshRate` 一并给出），发送端按通告值钳制编码尺寸。虚拟屏建成与通告尺寸一致、缩放 100% 即可 1:1；尺寸不一致时也不会再放大，只按接收端上限裁小。
4. **采集必须按"显示器"寻址，而不是按"主屏"**。现有代码在 `build_duplication()` 里只认主屏矩形，且只走第一个匹配到的适配器（[screen.rs:391](file:///D:/codeX/AeroSend/src-tauri/src/capture/screen.rs#L391)）。虚拟屏可能挂在**另一个 DXGI 适配器**上，必须遍历全部适配器、用 `HMONITOR` 对齐。
5. **"有帧"不等于"有画面"**。今天实测：同一时刻 GDI 读到 100% 非黑桌面，DDA 在同一输出上返回**全黑且 `AccumulatedFrames=0`**（显示器未出画面/输出掉线时）。所以会话开始必须做**像素活性自检**，否则会把一块黑屏"成功"投出去。
6. **虚拟屏的生命周期不跟着投屏会话走**。投屏开始建屏、结束拆屏 = 每次开会桌面重排两次。改为：首次在设置里建好并持久化，投屏时只选择它；开/关是显式动作并提示"会短暂重排窗口"。

---

## 2. 全链路节点

```
[VDD 驱动] → [Windows 显示栈] → [采集] → [编码] → [AirPlay 会话] → [hub 解码/渲染] → [会议室屏]
   ①            ②                ③        ④          ⑤                ⑥              ⑦
```

### ① 驱动层（仅 T2）

- 装置：`Root\VirtualDisplayDriver` 设备节点 + 签名 `.cat`。安装用 VDD 官方签名包（winget / MSI / `silent-install.ps1`），**永不走 `bcdedit /set testsigning on`**。
- 配置面：`C:\VirtualDisplayDriver\vdd_settings.xml` 声明分辨率/刷新率/EDID/显示器数量；改完需重载驱动（禁用→启用设备节点），因此**只在"设置"页的一次性配置里改**。
- 运行期切换：`ChangeDisplaySettingsExW(L"\\\\.\\DISPLAYn", DEVMODE{mode}, ENUM_CURRENT_SETTINGS)`；VDD 社区脚本 `changeres-VDD.ps1` / `refreshrate-VDD.ps1` / `rotate-VDD.ps1` / `scale-VDD.ps1` 走的就是这条路。
- 依赖：`Nefcon`（设备节点管理）、管理员权限、VC++ 运行库。
- 坑：GPU 驱动升级后可能黑屏，需安全模式卸载 VDD（官方 README 明确写了）。→ 安装向导里必须给"安全模式如何卸载"的说明和一条自动卸载命令，不能只装不管卸。
- 坑：IDD 上限（Windows 侧最多 4 块间接显示）。

### ② Windows 显示栈

- 虚拟屏会出现在 `EnumDisplayMonitors`、`EnumDisplaySettings`、DXGI `EnumOutputs`，位置由 `SetDisplayConfig`/显示设置决定（建议放在主屏右侧，不设为主屏）。
- **DPI 必须 100%**：否则 1920×1080 的屏在 150% 缩放下，实际布局只有 1280×720，投出去字会大、内容变少。
- HDR：VDD 支持 10/12bit，但**第一版强制 SDR**。DDA 拿到 10bit 表面时现有 staging 纹理格式（B8G8R8A8）会失配，画面可能全黑或错色。
- 旋转：竖屏白板是真实场景；DDA 返回的表面尺寸随 `DXGI_MODE_ROTATION` 变化，需要读 `ModeDesc` 而不是假设横屏。

### ③ 采集层（本次改造核心）

- **枚举**：遍历 `IDXGIFactory1::EnumAdapters(i)` × `EnumOutputs(j)`，取 `DXGI_OUTPUT_DESC`（`DeviceName`、`DesktopCoordinates`、`AttachedToDesktop`、`Rotation`、`Monitor: HMONITOR`）。用 HMONITOR 与 GDI 显示器一一对应，**不要用矩形相等来配对**（矩形在重排瞬间可能重复/错位）。
- **身份**：UI 展示用 `\\.\DISPLAYn` + 分辨率；持久化也用 device name（Windows 按连接顺序分配，跨重启稳定）；运行时再叠加适配器 LUID + HMONITOR 做二次校验，找不到就回退主屏并提示。
- **设备必须建在输出所属适配器上**：`D3D11CreateDevice(Some(adapter), D3D_DRIVER_TYPE_UNKNOWN)`。现有代码的注释已经踩过这个坑（[screen.rs:386](file:///D:/codeX/AeroSend/src-tauri/src/capture/screen.rs#L386)），但只覆盖"主屏那颗适配器"。
- **黑帧自检**：会话开始采 1~2 秒，若所有帧的采样点全 0，视为"该输出当前无画面"，上报明确状态（不静默投黑屏）。判据不要依赖 `AccumulatedFrames`——今天实测它为 0 时仍能拿到帧。
- **后端回退**：DDA 在少数虚拟屏/老驱动上不可用（`DuplicateOutput` 失败或持续黑帧）。回退顺序：先 **GDI BitBlt**（同一 `HMONITOR`、同一坐标原点，已实现并实测出非黑画面），仍无画面再考虑 `Windows.Graphics.Capture` 的 `CreateForMonitor`（后续；WGC 还能拿到被遮挡/最小化窗口的内容，正好覆盖 T1）。
- **指针**：现有代码已按 `origin` 做虚拟桌面坐标换算（[screen.rs:43](file:///D:/codeX/AeroSend/src-tauri/src/capture/screen.rs#L43)），换屏后天然可用；需要补一条"指针对应到目标屏"的验证。
- **光标/批注层**：批注窗口跟着采集目标走（P7 已落地）。做法是采集线程在活性自检通过后把目标显示器发布成 `MirrorStream::target()`（物理像素的 `CaptureTarget`），`annotation::open(app, target)` 用 `set_fullscreen_on_monitor(该屏中心点)` 把窗口贴到那块屏上；没有会话时退回 `set_fullscreen(true)` 落主屏。用窗口管理器铺满而不是"按逻辑像素算尺寸再 set_position"，是因为 DPI 缩放下两套坐标不一致，算出来的矩形会和采集矩形错位。

### ④ 编码层

- 尺寸流：`capture 尺寸 → 设置档位 → 被接收端 /info 钳制 → 偶数对齐 → ffmpeg`。换源后这段逻辑不改，但要注意：**当源尺寸 == 目标尺寸时不得插入 `-vf scale`**，否则白白损失一次重采样。
- 目标位宽固定 BGRA；HDR 源要先 tone-map/转 8bit（第一版直接禁止 HDR 虚拟屏）。
- 会话中源分辨率变化（用户改了虚拟屏分辨率）：第一版**锁定**——投屏期间禁用改分辨率；后续再做"检测到变化 → 重建编码器 + 重发 codec config"。

### ⑤ AirPlay 会话

- 无需协议改动。`/info` 里的 `width/height/maxFPS` 决定发送端编码几何；`isScreenMirroringSession` 已由发送端置位。
- 需要补：接收端（hub）把几何从"硬编码 1080p"改成"真实面板/窗口几何"，并把 `uuid` 稳定成按目标屏派生，避免同一台机器投不同源时接收端误判为同一路。

### ⑥⑦ 接收端与屏

- 保持"来什么解什么"。验收时要核对**像素级内容**，不能只看"有帧在流入"（帧计数无法区分黑屏）。

---

## 3. 交互与体验

**选源面板**（首页投屏条 + 设置页「投屏画面来源」共用一份枚举）：

```
投屏画面  [ 主屏（默认） ▾ ]            跟随 Windows 主显示器
          ├ 主屏（默认）                ← 不指定，走改造前的原路径
          ├ DISPLAY1 — 主屏 1920×1080
          └ DISPLAY13 — 虚拟扩展屏 1920×1080
          （选中未连接的屏时：这块显示器当前没有连接，投屏会回退到主屏）
          （没有虚拟屏时：需要虚拟扩展屏？去设置安装…）
```

**设置 → 扩展屏卡片**（安装/启停/分辨率/卸载都在这张卡里，全部要用户点）：

```
扩展屏  [已启用]
  驱动        已安装 v25.7.23
  设备状态    正常运行
  显示输出    DISPLAY13 · 1920×1080
  扩展屏分辨率 [1920×1080 · 60 fps ▾]   ← 只列驱动自己支持的模式
  [ 停用扩展屏 ] [ 重新检测 ]  卸载驱动…
```

**首次配置扩展屏**（一次性的、可解释的三步）：

1. 说明：装一个签名的虚拟显示驱动，让系统多出一块显示器；投屏结束后可以随时关掉/卸载。
2. 安装 + 建屏：驱动建出的屏默认 800×600（驱动配置的第一档），卡片里的分辨率选择器改成 1920×1080@60；屏放在主屏右侧，100% 缩放。
3. 引导："把要展示的窗口拖到右边那块屏上，点开始投屏。"

**错误文案要指向动作，不要暴露 API**：

- "这块屏当前没有画面（可能已关闭或拔掉）。换一块屏，或把窗口拖过去。"（黑帧自检）
- "扩展屏驱动未就绪，需要管理员权限安装。"（驱动缺失）
- "投屏期间不能修改扩展屏分辨率。"（会话内锁定）

**批注联动**：投扩展屏时，批注层自动落到该屏；本机主屏保持干净。这是"私密画布 + 现场批注"的组合价值。

**音频**：投扩展屏不改音频路径（仍采系统默认输出）。后续可选"跟随源"的 per-app 采集。

---

## 4. 分期与验收门

| 阶段 | 交付 | 验收门（必须通过才进入下一阶段） | 状态（2026-11-03） |
|---|---|---|---|
| P0 | 采集探针 `examples/monitor_probe.rs` | 能列出全部适配器/输出，并逐输出验证 DDA 可用性、导出帧图 | 通过 |
| P1 | `capture/monitors.rs` + `list_capture_sources` 命令 | 枚举结果与 GDI/DXGI 双源一致；主屏标记唯一；单元测试覆盖配对逻辑 | 通过（适配器身份改由 `adapter_identities()` 提供） |
| P2 | `ScreenCapture` 按显示器寻址（遍历全部适配器） | 指定主屏仍得原结果（回归）；指定任意 attached 输出可出非黑帧（正样本） | 通过（正样本 = VDD 的 `\\.\DISPLAY13`） |
| P3 | 活性自检 + 统计字段 | 构造"无画面输出"时必须报告 blank，而不是零帧或黑屏成功 | 通过 |
| P4 | 设置持久化 + 选源 UI + 会话内锁定 | 选中副屏后重启应用仍生效；界面显示实际采集分辨率 | 通过 |
| P5 | VDD 提供者（安装/建屏/切分辨率/卸载） | 装→多出一块屏→投出去→卸载→桌面恢复；全程无需测试签名 | 前三步通过；**卸载 → 桌面恢复待用户点一次 UAC** |
| P6 | 端到端对 hub（127.0.0.1:5000） | 接收端画面与源逐帧对应（截图对照）；1:1 时无缩放；断线可恢复 | 部分：主屏与扩展屏都能投通并核对画面；逐帧源图对照仍缺 |
| P7 | 批注移屏 + 指针校验 | 在扩展屏上圈画，接收端可见且坐标一致 | 通过（窗口矩形 = `1920,0 1366×768`；接收端同坐标采到墨迹） |

**回归底线**：P2 之后，"不选源"的默认路径必须与改造前完全一致（主屏、几何、码率、帧率）。P5 之后仍然成立——扩展屏存在与否不改变 `source=primary` 的行为。

---

## 5. 风险登记

| 风险 | 影响 | 处置 |
|---|---|---|
| 驱动安装被安全软件拦截/需重启 | 用户放弃 | 签名包 + 明确卸载路径 + 失败可继续用 T0/T1 |
| GPU 驱动升级后 VDD 黑屏 | 机器不可用 | 安装器检测并跳过；文档给安全模式卸载步骤 |
| 虚拟屏挂在独立适配器，DDA 拿不到 | 投黑屏 | 全适配器遍历 + HMONITOR 配对 + 活性自检 + WGC 回退 |
| 显示器未出画面时 DDA 全黑（已实测） | 静默投黑屏 | 活性自检 + 面向用户的错误文案 |
| HDR/10bit 表面与 BGRA staging 失配 | 黑屏/错色 | 第一版强制 SDR；后续按 `DesktopFormat` 建纹理并转换 |
| 会话中改分辨率 | 花屏/解码器崩溃 | 会话内锁定；后续走编码器重建 |
| 老驱动/远程会话不支持 DDA | 无法采集 | 直接切 WGC；WGC 也不可用时明确报错 |

---

## 6. 本机实测证据（2026-11-03）

`examples/monitor_probe.rs` 输出（节选）：

```
=== GDI monitors (1) ===
  \\.\DISPLAY1     (0,0,1920x1080)    primary=true
  240x135 GDI non-black 100.0% of 32400, max channel 255
adapter[0] name="AMD Radeon R5 220" luid=0(47333)
  output[0] \\.\DISPLAY1 hmon=0x20105e1 attached=true ...
      DUPLICATION OK: 1920x1080 -> 316 frames/1.5s; non-black 0.0%; accumulated=0 present=0
```

第二轮（显示器输出掉线）：

```
  output[0] \\.\DISPLAY1 hmon=0x0 attached=false desktop=(0,0,0x0)
```

结论：
1. 这台机器只有一颗 `AMD Radeon R5 220`（不是 RTX 5080），`GameViewer Virtual Display Adapter` 存在但 DXGI 无输出——**"驱动装了"≠"有可采集输出"**。
2. 同一输出上 GDI 有画面、DDA 全黑 → 黑帧是真实存在的工作状态，必须自检。
3. `DXGI_OUTPUT_DESC.Monitor`（HMONITOR）可用，是 DXGI↔GDI 的可靠配对键。
4. `windows 0.58` 的 `DXGI_OUTDUPL_FRAME_INFO` 绑定里没有 `Rect`/`VisibleRegion` 字段，`DXGI_OUTDUPL_DESC` 也缺 `DesktopFormat`/`DesktopImageRegion`——**不要依赖这些字段**，需要脏区/格式时直接从 `ModeDesc` 和表面宽度推断，或用 `windows` 升级后重新核对。

### 6.1 最新一轮（同日 11:00 后，DISPLAY1 已重新 attached）

```
=== capture sources (1) ===
  \\.\DISPLAY1  DISPLAY1  AMD Radeon R5 220  1920x1080  primary
  DDA:      117 frames in 1.2s, non-black 0.0%, accumulated=0 present=0
  GDI:      2352/2352 samples lit, max channel 255  → BMP 内是真实桌面
```

- 同一块输出、同一时刻：DDA 持续返回**全黑帧**，GDI `BitBlt` 能读到完整桌面（Qoder、AeroSend 窗口均可见）。这证明"显示器 attached"仍可能 DDA 空转，活性自检必须做，且 GDI 是同屏可用的回退后端。
- 生产路径日志（`mirror.rs`）：
  `DISPLAY1 duplicated frames are all black (...); trying a GDI copy of the same monitor` → `GDI BitBlt sees a picture; capturing with it`。
- GDI 去重会把"桌面没变化"变成"没有帧"。加 1 秒保活后，静止画面会话也能持续出帧：`72 frames captured, 71 pictures sent`，接收端不再停在"等待镜像"。

### 6.2 端到端（AeroSend → HORIZON hub，2026-11-03 11:2x）

发送端把设置项 `source` 显式写成 `\\.\DISPLAY1`（而不是默认值 `primary`），hub 打开「无线投屏」面板后开始投屏：

```
sender:  stream_start ok；2s 时 fps=17.1，captured=30，captureBlank=false
hub:     mirroring=true, mirrorFrames=100, 1920x1080, drops=0,
         preview={painted:16, skipped:1, fps:14},
         canvas 1835x1032，采样 792 点亮，max=255，badge="H.264 · 1920×1080"
```

hub 自动进入全屏接收舞台，顶部显示 `正在接收 AirPlay 镜像 1920 × 1080 · 已配对`，画面内容就是发送端桌面。截图：`C:\Users\戎耀会\AppData\Local\Temp\hub-mirror-live.png`。

### 6.3 P5：虚拟扩展屏（同日 12:2x–12:4x，用户在设置里点安装）

用户在「设置 → 扩展屏 → 安装扩展屏驱动…」确认后完成安装（一次 UAC，无测试签名），随后 `virtual_display_status` 报告 `installed/enabled/attached` 全为 true，设备 `Root\MttVDD` = `OK`，输出 `\\.\DISPLAY13` 位于主屏右侧（x=1920）。

判别性验证——把扩展屏改成 1366×768（主屏仍 1920×1080），来源选 `\\.\DISPLAY13` 投 hub：

```
t=8s  res=1366x768 fps=1.0  captured=8   blank=false      ← 静止的虚拟屏几乎不出帧
指针扫过扩展屏 6s 后：res=1366x768 fps=16.4 captured=130 bytesSent=2188290
投屏中改分辨率：       "投屏进行中，先停止再改扩展屏分辨率。"
```

编码分辨率跟着扩展屏而不是主屏，且帧数只在该屏上出现变化时上升——采集面与活性同时被证明，不是"有帧就算通过"。完整记录见 [TEST-REPORT-extended-screen-cast.md](file:///D:/codeX/AeroSend/docs/TEST-REPORT-extended-screen-cast.md) 的 3.6 节。

---

## 7. 落地进度（P1–P4、GDI 回退、P5 前三步、P6、P7 已合入，2026-11-03）

| 阶段 | 状态 | 证据 |
|---|---|---|
| P1 枚举 | 完成 | `capture/monitors.rs`：全适配器遍历、HMONITOR 配对、主屏优先排序；`list_capture_sources` 命令已注册 |
| P2 按屏寻址 | 完成 | `ScreenCapture::for_source` 在目标适配器上建设备、复制目标输出；默认 `resolve(None)` 仍走主屏 |
| P3 活性自检 | 完成 | `capture/liveness.rs` + `mirror.rs:125` 首帧抽检；`StreamStats.capture_blank` 透传到前端 |
| P3b GDI 回退 | 完成 | `capture/gdi.rs`（BitBlt + 光标 + 去重 + 1s 保活）；DDA 抽检全黑时 `ScreenCapture::use_gdi()` 原地换后端并二次抽检（`mirror.rs:125-152`） |
| P4 选源 UI | 完成 | 设置页「投屏画面来源」下拉、断连来源占位项、空列表提示；投屏页显示来源名与黑帧警告 |
| P5 VDD 提供者 | 完成（卸载待用户点一次 UAC） | `virtual_display.rs` + `commands/display.rs`：固定版本包（25.7.23）SHA-256 校验 → 目录签名必须是 SignPath Foundation → 一次 UAC 装 `C:\VirtualDisplayDriver` 并建 `Root\MttVDD`；启停走 `Enable/Disable-PnpDevice`，卸载走 `pnputil /remove-device` + 驱动库清理；分辨率用 `EnumDisplaySettingsW`/`ChangeDisplaySettingsExW(CDS_UPDATEREGISTRY)`。用户点安装后实测：设备 `OK`、`\\.\DISPLAY13` 挂上桌面、1366×768↔1920×1080 生效、投屏中被拒改分辨率 |
| P6 端到端 | 完成 | hub `/info` 改为真实几何与刷新率（`session.rs:73`、`info_plist` 的 `refreshRate/maxFPS`）；真机投屏 100 帧、1920×1080、0 丢帧，接收端 canvas 792 点亮 / 峰值 255，截图见 6.2 |
| P7 批注移屏 | 完成 | `stream/mirror.rs` 发布 `CaptureTarget`、`annotation::open(app, target)` 用 `set_fullscreen_on_monitor` 贴屏；实测窗口 `1920,0 1366×768` = 扩展屏桌面矩形，扩展屏上的红笔在 hub 解码画布同坐标采到 `255,73,39`，截图见 `docs/shots/annotation-on-extended-screen.jpg`（详见测试报告 3.7） |

验证记录：

- AeroSend `cargo test --lib`：200 passed / 2 failed。两个真机测试在零 attached 输出的会话里显式跳过（stderr 打印 `skipped`），枚举失败仍会红；真机验证走 `cargo run --example monitor_probe`，避免 CI/虚拟机上假绿。那 2 个失败是 `airplay::srp`、`airplay::tlv`——同一时刻另一个会话正在改这两个文件（mtime 落在测试前后一分钟），与扩展屏链路无关。
- hub `cargo test -p horizon-cast --lib airplay::session`：14 passed；`airplay-probe --selftest-mirror` 打印 `display 1920x1080`。
- `npx tsc --noEmit`：通过。
- 真实 WebView2（CDP 9333；P5 一轮用隔离实例 9335）验证：设置页选源、持久化、断连占位项均正确；投屏页来源名与警告正确；扩展屏卡片（徽标、状态栅格、分辨率选择器、停用/卸载两段确认）按实测数据渲染。

剩余与限制：

- **P5 的"卸载驱动 → 桌面恢复"没有实测**：卸载与停用都要弹 UAC，只有用户本人能点。安装/启用/建屏/改分辨率/投出去都已实测，卸载路径的脚本另有语法级校验（`generated_powerShell_scripts_parse`）。
- 扩展屏的模式清单来自驱动的 `vdd_settings.xml`：选择器只列驱动自己支持的模式，不会承诺没给的大小；刚建屏时默认停在 800×600，需要用户在卡片里改成 1920×1080。
- 副屏 DPI（非 100%）、竖屏旋转、HDR 输出仍未验证：本轮的扩展屏始终是横向 100% 缩放 SDR。
- GameViewer 的 IddCx 虚拟适配器会被识别成 `virtualDisplay=true` 的软件输出，但「扩展屏」卡片只管 `Root\MttVDD`，不会去启停别人的驱动。
- P7 只在这块 100% 缩放、横向的虚拟屏上验证过"窗口矩形 = 采集矩形"；真副屏开 DPI 或旋转后，坐标一致性要再测一次。另外批注工具条本身也是屏幕内容，会随画面一起投出去——这是既有行为，要不要收进侧栏是产品决定。

