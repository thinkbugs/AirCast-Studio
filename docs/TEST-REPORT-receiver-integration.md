# AirCast Studio「接收」整合：三来源同页 + 浏览器/DLNA 上扩展屏 验证报告

- 日期：2026-11-06
- 需求原文：「AirCast Studio 的接收里面 浏览器投屏、dlna 可以 像 airplay 投屏一样 支持接收 显示在 扩展屏吗？（目前接收页的三个卡片+播放界面的显示有点复杂，我想把这三个进行一个良好的整合优化，3 个接收端放在下面，3 个卡片在一起，上面是播放界面）」
- DLNA 画面形态的用户选择：「独立窗口，跟随所选显示器」（不塞进投屏窗口，但跟着「投屏窗口放在」那块屏走）
- 被测构建：`D:\codeX\AeroSend\target-lebo\debug\aerosend.exe`，34 477 568 B，2026-11-06 12:33:25（`cargo build` 退出码 0；前端 `dist/index.html` 12:32:42，`npm run build` 干净）
- 机器：i9-14900KF / RTX 5080 / 96 GB / Win11 26200，局域网 192.168.0.27
- 显示器拓扑（本轮实测，`receiver_monitors` 与 Win32 两边一致）：index 0 `\\.\DISPLAY1` 1920×1080（主屏，物理 0,0–1920,1080）、index 1 `\\.\DISPLAY35` 1920×1080（物理 1920,0–3840,1080）
- 素材：`.verify/test.mp4`（2 917 550 B，8 s，h264+aac，testsrc2 带时码）、`.verify/test.h264`（1 793 341 B，Annex-B，1280×720）

## 1. 结论

1. **浏览器投屏：能上扩展屏，而且用的就是 AirPlay 那同一个投屏窗口。** 扩展（本轮用工装 `tools/browser-sender.mjs` 顶替）一连上，应用自己把投屏窗口开到所选显示器并全屏；日志锚点 `2026-11-06T04:46:51.299624Z INFO aerosend::receiver::stage: Receive stage opened on monitor 1`（`.verify/app-dlna-monitor.log`），同一次会话里从 `stage.html` 直接截图 `.verify/browser-stage-on-m1.png` 是解码后的画面，左上角时码 `00:00:02.000 / 30`，画面铺满窗口。
2. **DLNA：能上扩展屏，形态是「系统媒体引擎自己的窗口铺满所选显示器」。** 控制点投放后播放窗口默认在主屏（`hwnd=… rect=0,0,1920,1080`），把「投屏窗口放在」切到 `\\.\DISPLAY35` 再点 DLNA 卡片里的「放到扩展屏」，同一个 hwnd 的 Win32 矩形变成 `1920,0,3840,1080` —— 正好等于 DISPLAY35 的物理边界（`.verify/dlna-monitor-run.log:18`）。窗口像素证据 `.verify/dlna-monitor-playing.png`：解码后的 testsrc2，时码 `00:00:04.667 / 140`，PrintWindow 抓的，1920×1080。
3. **接收页整合完成**：上方一块播放墙（会话头 + 解码面 + 右侧指标/DLNA 摘要 + 打开·收起投屏窗口），中间一条设置（设备名称 / RTSP 端口 / 投屏窗口放在 / 保存），下方三张等宽卡片并排（AirPlay 接收、浏览器投屏、DLNA / UPnP 渲染器）。整页截图 `.verify/receiver-final-cards.png`（墙上还留着最后一帧浏览器画面 + 1280×720 角标，设置条显示 `\\.\DISPLAY35 · 1920×1080`，三张卡片各自的状态与按钮都在）。
4. **墙的来源判定改成了「通道开着就挂解码器」**，不再等状态轮询发现有人在投才挂：`stageArmed = sources.includes(shown)`（[src/pages/Receiver.tsx:216](file:///D:/codeX/AeroSend/src/pages/Receiver.tsx#L216)）。会话中主窗口实测「正在接收画面 / 已收帧 613 / 关键帧 23 / 画面 1280×720 / 解码帧率 11 fps / 丢弃帧 0 / 连接端 192.168.0.27:49548」（`.verify/browser-wall-ui.txt`）。
5. **投屏窗口的空闲提示只剩一处**，且按来源给正确文案：扩展屏墙上的地址与配对码由主窗口注入（`hint`，[src/pages/ReceiveStage.tsx:55](file:///D:/codeX/AeroSend/src/pages/ReceiveStage.tsx#L55)），不再出现两段居中文本叠在一起，也不再出现纯黑无字。
6. 9407 端口被占用时的报错从 `i/o error` 变成可操作的中文（[src-tauri/src/receiver/runtime.rs:378](file:///D:/codeX/AeroSend/src-tauri/src/receiver/runtime.rs#L378)）：「无法启动浏览器投屏接收：…。9407 端口多半已被本机的另一个接收端占用（会议白板，或还开着的另一个 AirCast Studio），先关掉它再试。」这句是安装版 1.1.0 报错那轮改的，本轮在开发实例上确认新文案仍在产品路径里（旧包不含）。
7. **两条腿的「有画面」最终判定仍归用户眼睛。** 上面给的是机器证据：窗口矩形、Win32 截图、画布时码、帧计数与丢弃数，不等于观感与流畅度。

## 2. 扩展屏两条腿的证据链

### 2.1 DLNA（独立窗口跟随所选显示器）

| 步骤 | 实测 |
| --- | --- |
| 上线渲染器 | UI 点「开启 DLNA」→ notice「DLNA 渲染器已广播为「AirCast Studio」，画面将铺满选中的显示器」；日志 `04:39:27 DLNA renderer announced as AirCast Studio at http://192.168.0.27:8290/dd.xml` |
| 控制点投放 | `NO_PROXY="*" node tools/dlna-cast.mjs http://192.168.0.27:8290/dd.xml http://192.168.0.27:8300/test.mp4` → `SetAVTransportURI -> HTTP 200`、`Play -> HTTP 200`（`.verify/dlna-monitor-run.log:1-5`） |
| 默认落位 | 播放窗口 `rect=0,0,1920,1080`（DISPLAY1，与「投屏窗口放在」默认主屏一致） |
| 换屏 | 选择器 index 1（`\\.\DISPLAY35 · 1920×1080`）→ 点「放到扩展屏」→ notice「DLNA 画面已放到选中的显示器；双击画面可收起」 |
| 换屏后 | 同一 hwnd `18092620` `vis=True rect=1920,0,3840,1080`（`.verify/dlna-monitor-run.log:18`），WinForms 侧 DISPLAY35 `bounds={X=1920,Y=0,Width=1920,Height=1080}` 完全吻合 |
| 画面 | `tools/capture-window.ps1 -Class AirCastPlayer` → `.verify/dlna-monitor-playing.png`（1920×1080，501 946 B，解码帧 + 时码 `00:00:04.667 / 140`） |
| 进度回报 | `GetPositionInfo` `RelTime=0:00:08 / TrackDuration=0:00:08`，随后 `CurrentTransportState=STOPPED`（8 秒素材播完） |

### 2.2 浏览器投屏（与 AirPlay 共用投屏窗口）

| 步骤 | 实测 |
| --- | --- |
| 开通道 | UI 点「开启浏览器投屏」→ notice「浏览器投屏已监听 192.168.0.27:9407，配对码 100076」；日志 `04:41:18 Browser receiver listening on 192.168.0.27:9407` |
| 发送端接入 | `tools/browser-sender.mjs ws://192.168.0.27:9407/stream?token=100076 .verify/test.h264 --fps 15`；`browser_status` 直查 `{connected:true, peer:"192.168.0.27:53932", frames:190, keyframes:8, videoBytes:3825220, width:1280, height:720, drops:0}` |
| 墙的来源 | 会话中主窗口标题「正在接收画面」、live-dot 亮、浏览器卡片「状态 扩展已连接」；指标 已收帧 613 / 关键帧 23 / 1280×720 / 11 fps / 丢弃 0 / 连接端 192.168.0.27:49548（`.verify/browser-wall-ui.txt`） |
| 投屏窗口自动开合 | 每次发送端连上都有 `Receive stage opened on monitor auto`，挂断后 `Receive stage closed`（本轮 5 场，`04:41:28 / 04:42:14 / 04:43:16 / 04:44:02 / 04:44:36`）—— 这是既有设计，不是缺陷 |
| 指定扩展屏 | 会话进行中收起再按 index 1 打开 → `04:46:51 Receive stage opened on monitor 1`，`stage.html` 截图 `.verify/browser-stage-on-m1.png` 是满幅解码画面 |

## 3. 本轮改动清单

| 位置 | 改了什么 | 为什么 |
| --- | --- | --- |
| [src-tauri/src/lib.rs:38](file:///D:/codeX/AeroSend/src-tauri/src/lib.rs#L38)、[:223](file:///D:/codeX/AeroSend/src-tauri/src/lib.rs#L223) | 把 `dlna_monitor` 补进 import 和 `invoke_handler` | 命令写在 commands 里但没注册，点「放到扩展屏」报 `Command dlna_monitor not found` |
| [src-tauri/src/commands/receiver.rs:254](file:///D:/codeX/AeroSend/src-tauri/src/commands/receiver.rs#L254)、`monitor_rect`（[:266](file:///D:/codeX/AeroSend/src-tauri/src/commands/receiver.rs#L266)） | `dlna_start` 收 `monitor`、新增 `dlna_monitor`；`monitor_rect` 复用 `receiver_monitors` 的同一套排序 | 页面选择器的 index 和实际落屏必须是同一块屏 |
| [src-tauri/src/receiver/player.rs:268](file:///D:/codeX/AeroSend/src-tauri/src/receiver/player.rs#L268) `cover_monitor`、`Command::Bounds`（[:167](file:///D:/codeX/AeroSend/src-tauri/src/receiver/player.rs#L167) / [:776](file:///D:/codeX/AeroSend/src-tauri/src/receiver/player.rs#L776)）、`WM_LBUTTONDBLCLK`（[:869](file:///D:/codeX/AeroSend/src-tauri/src/receiver/player.rs#L869)） | 播放窗口可按给定矩形铺满（WS_POPUP + HWND_TOPMOST + SWP_NOACTIVATE），只在 Loaded/Playing/Paused 且未内嵌时铺；双击收起 | 让 DLNA 的独立窗口跟随所选显示器，同时给用户一个「叫回来」的手势 |
| [src-tauri/src/receiver/dlna.rs:265](file:///D:/codeX/AeroSend/src-tauri/src/receiver/dlna.rs#L265) `video_bounds`、[runtime.rs:455](file:///D:/codeX/AeroSend/src-tauri/src/receiver/runtime.rs#L455) `start_dlna`/[:513](file:///D:/codeX/AeroSend/src-tauri/src/receiver/runtime.rs#L513) `dlna_bounds` | 把矩形从命令层传到媒体引擎线程 | 引擎跑在自己的消息泵线程上，只能走命令队列 |
| [runtime.rs:378](file:///D:/codeX/AeroSend/src-tauri/src/receiver/runtime.rs#L378) | 9407 绑定失败的解释性中文 | 安装版报 `i/o error` 用户无从下手 |
| [src/pages/Receiver.tsx:212-218](file:///D:/codeX/AeroSend/src/pages/Receiver.tsx#L212)、[:437](file:///D:/codeX/AeroSend/src/pages/Receiver.tsx#L437) | 布局整合为「墙 → 设置条 → 三张等宽卡片」；`stageArmed`（通道开就挂解码器）、`wallLive`（墙上有没有画面）与 DLNA 摘要分开算 | DLNA 不占这面墙的解码器，它的画面就是它自己的窗口 |
| [src/components/MirrorStage.tsx:26](file:///D:/codeX/AeroSend/src/components/MirrorStage.tsx#L26) `hint`、[:51](file:///D:/codeX/AeroSend/src/components/MirrorStage.tsx#L51) 初值 `waiting`、[:67](file:///D:/codeX/AeroSend/src/components/MirrorStage.tsx#L67) | 占位文案可由宿主注入；初始 phase 从 `unsupported` 改 `waiting`，能力检查通过后显式 `waiting` | 见第 4 节缺陷 3 |
| [src/pages/ReceiveStage.tsx:49-55](file:///D:/codeX/AeroSend/src/pages/ReceiveStage.tsx#L49)、[:111](file:///D:/codeX/AeroSend/src/pages/ReceiveStage.tsx#L111) | 谁在投谁占墙、通道开着就 armed；空闲提示按来源给地址/配对码/设备名；删掉自建的第二层覆盖 | 见第 4 节缺陷 1 |
| [src/styles/stage.css](file:///D:/codeX/AeroSend/src/styles/stage.css) | `.stage-window .stage-placeholder` 自带定位、排版与呼吸点动画 | 见第 4 节缺陷 2 |

## 4. 边跑边发现的三个界面缺陷（都已修）

| # | 现象（截图） | 根因 | 修法与复测 |
| --- | --- | --- | --- |
| 1 | 投屏窗口里两段居中文本叠在一起：「等待投屏 / 在 iPhone… 选择本机名称」压在「画面将出现在这里」上（`.verify/stage-idle.png`） | `ReceiveStage` 自己盖了一层 `.stage-window-idle`，`MirrorStage` 的占位也在画 | 覆盖层删掉，占位只留一处，`MirrorStage` 新增 `hint` 由宿主给正确那句；复测 `.verify/stage-fixed.png` 只剩一块 |
| 2 | 合并后投屏窗口整块纯黑、一个字都没有（`.verify/stage-new.png`） | `stage.tsx` 只 import `src/styles/stage.css`，**不加载 globals.css**；`.stage-placeholder` 的定位/字号规则在 globals 里，于是画布把文本顶出视口 | 占位样式在 stage.css 里自带一份（不反向依赖全局表）；复测 `.verify/stage-fixed.png` 文字与呼吸点都在 |
| 3 | 墙上写着「这个 WebView 不支持 WebCodecs」，但同页 `('VideoDecoder' in window) === true` | `MirrorStage` 的 `phase` 初值是 `"unsupported"`，而「通道开着就挂解码器」让 attach 走得更早，能力检查通过后没人把它改回 `waiting` | 初值 `waiting` + 检查通过后显式 `setPhase("waiting")`；复测墙上给的是等待态，会话开始后是画面 |

缺陷 3 是本轮「attach 提前」这个改进暴露出来的：改动之前 attach 只在真的有人在投时才发生，初值错误被掩盖着。

## 5. 已知边界与未覆盖

1. **真人设备没测。** 浏览器腿用工装 `tools/browser-sender.mjs` 顶替扩展，DLNA 腿用 `tools/dlna-cast.mjs` 顶替手机控制点；协议与画面证据都在产品路径上（同一个 9407 服务、同一个 8290 服务、同一个解码面、同一个播放窗口），但手机控制中心 / 真扩展 / 真投屏 App 的观感仍归用户眼睛。
2. **`window.screenX` 不能用来判多屏落位。** 投屏窗口开在 index 1 时页面里读到的仍是 `0,0`（本轮实测），落位以 Rust 日志 `opened on monitor N` 与 Win32 `GetWindowRect` 为准。
3. **`tools/dlna-cast.mjs` 偶发 `UND_ERR_SOCKET`（other side closed）**：undici 复用 keep-alive socket 撞 8290 单连接服务，重跑一次即通；`tools/verify-dlna.mjs` 用 `node:http` 单连接更稳。本轮日志里留了一次现场（`.verify/dlna-monitor-run.log:25-49`）。
4. **本机 `fetch` 走代理 7897**，所有局域网调用必须 `NO_PROXY="*"`（curl 不受影响）。这不是产品问题，是工装环境。
5. **断开后计数保留**：发送端挂断后墙上仍显示最后一次读到的「已收帧 278」，`解码帧率 0fps`；这是计数缓存，不是还在收流。
6. **本轮只跑前端构建与手工路径验证**：`npm run build`（tsc + vite）exit 0；`cargo test --lib` 本轮未重跑（上一轮 405 passed / 0 failed / 6 ignored，见 `docs/TEST-REPORT-browser-and-dlna-receiver.md`），本轮 Rust 侧改动集中在命令注册与窗口几何，没有触碰协议编解码。
7. **1.1.0 安装包不含本轮改动**：没有 `dlna_monitor`，「投屏窗口放在」也不管 DLNA 窗口。人眼判定已于同日给出，本轮改动打成 1.1.1，见第 8 节。

## 6. 复现步骤

```bash
# 0. 私有 target、独立 WebView2 数据目录、CDP 9334
cd /d/codeX/AeroSend
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9334 --remote-allow-origins=*" \
WEBVIEW2_USER_DATA_FOLDER="D:/codeX/AeroSend/.verify/wvdata-lebo" AEROSEND_DLNA_TRACE=1 RUST_LOG=info \
./target-lebo/debug/aerosend.exe > .verify/app-dlna-monitor.log 2>&1 &

node tools/serve-media.mjs 8300 .verify/test.mp4 &          # DLNA 片源

# 1. UI 里点「开启 DLNA」，然后投放
NO_PROXY="*" node tools/dlna-cast.mjs http://192.168.0.27:8290/dd.xml http://192.168.0.27:8300/test.mp4
# 2. 「投屏窗口放在」切到第二块屏 → DLNA 卡片点「放到扩展屏」
powershell -NoProfile -ExecutionPolicy Bypass -File tools/capture-window.ps1 -Class AirCastPlayer \
  -Out "D:/codeX/AeroSend/.verify/dlna-monitor-playing.png"
# 3. 浏览器腿：开通道拿配对码，回放 Annex-B
NO_PROXY="*" node tools/browser-sender.mjs ws://192.168.0.27:9407/stream?token=100076 .verify/test.h264 --fps 15 --seconds 40
CDP_PORT=9334 node tools/cdp-shot.mjs .verify/browser-stage-on-m1.png stage.html
```

主窗口与投屏窗口是两个 URL 前缀相同的页面（`http://tauri.localhost/` 与 `.../stage.html`），`tools/cdp-eval.mjs` 只做子串匹配会挑到投屏窗口，本轮临时用了 `.verify/cdp-page.mjs`（按完整 URL 精确选页）。

## 7. 证据文件

| 文件 | 内容 |
| --- | --- |
| `.verify/dlna-monitor-run.log` | 投放 200 / Play 200 / 两次换屏 notice / `hwnd=18092620 vis=True rect=1920,0,3840,1080` / RelTime 与 TransportState |
| `.verify/dlna-monitor-playing.png` | 换到 DISPLAY35 后的 DLNA 播放窗口像素（1920×1080，时码 `00:00:04.667 / 140`） |
| `.verify/dlna-player-now.png` | 换屏前（主屏）同一路径的画面证据，时码 `00:00:06.133` |
| `.verify/browser-wall-ui.txt` | 会话中主窗口标题/卡片状态/六项指标 + 投屏窗口几何 |
| `.verify/browser-stage-monitor.png` | 投屏窗口里的浏览器画面（带黑边 letterbox，时码 `00:00:01.000 / 15`） |
| `.verify/browser-stage-on-m1.png` | `opened on monitor 1` 那一场，满幅解码画面（时码 `00:00:02.000 / 30`） |
| `.verify/receiver-final-top.png` / `.verify/receiver-final-cards.png` | 整合后的接收页（墙 + 设置条 + 三张卡片） |
| `.verify/stage-idle.png` → `.verify/stage-fixed.png` | 缺陷 1、2 的现场与修好 |
| `.verify/app-dlna-monitor.log` | 通道上线、投屏窗口开合（含 `opened on monitor 1`） |
| `.verify/stage-window-rect.txt` | 全屏可见窗口矩形清单（判落位用） |

## 8. 人眼判定与 1.1.1 打包（2026-11-06 13:40）

用户回报「已经有画面了」，第 1.7 条的保留项解除。随后按约定打 1.1.1（不覆盖已验证的 1.1.0 产物）。

| 步骤 | 结果 |
| --- | --- |
| 版本同步 | `package.json` / `src-tauri/tauri.conf.json` / `src-tauri/Cargo.toml` 三处 1.1.0 → 1.1.1 |
| 前端预检 | `npm run build`（tsc + vite）exit 0，日志 `.verify/npm-build-111.log` |
| Rust 预检 | `cargo check --workspace` exit 0（22.5 s），日志 `.verify/cargo-check-111.log` |
| 打包 | `npm run tauri build` exit 0，日志 `.verify/tauri-build-1.1.1.log` |
| NSIS | `src-tauri/target/release/bundle/nsis/AirCast Studio_1.1.1_x64-setup.exe`，34 723 759 B，13:39:57 |
| MSI | `src-tauri/target/release/bundle/msi/AirCast Studio_1.1.1_x64_en-US.msi`，47 357 952 B，13:38:30 |
| 旧包 | `..._1.1.0_...`（11-06 06:38）与 `..._0.1.0_...`（11-04 13:59）两个共四件原样保留 |

打包产物本身又跑了一遍冒烟（直接起 `src-tauri/target/release/aerosend.exe`，CDP 9335）：接收页 `.source-card` 数量 3、点「放到扩展屏」返回 notice「DLNA 画面已放到选中的显示器；双击画面可收起」，即 `dlna_monitor` 在发布构建里已注册（1.1.0 装好的机器上这一步会报 `Command dlna_monitor not found`）；二进制里 `dlna_monitor`、`无法启动浏览器投屏接收` 两处新串命中，前端中文串在压缩资源段里、grep 不到属正常。截图 `.verify/receiver-111-packaged.png` / `.verify/receiver-111-cards.png`。

安装 1.1.1 后建议按用户视角复看四件事：三张卡片是否在同一排、墙上的画面来源是否正确、DLNA 换屏是否跟手、双击 DLNA 画面能否收起。

