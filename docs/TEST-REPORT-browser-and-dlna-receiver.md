# AeroSend「接收」：浏览器投屏与 DLNA 投屏移植落地验证报告

- 日期：2026-11-05
- 需求原文：「aircast studio 的接收里面目前只有 airplay，考虑把浏览器投屏和 dlna 投屏也接入进来，我们在 HORIZON meeting 会议白板启动器的 windows 版（D:\codeX\meeting）里面已经完全打通并验证成熟了，你可以移植过来。并验证打通落地」
- 被测构建：`D:\codeX\AeroSend\target-lebo\release\aerosend.exe`，21 669 888 B，2026-11-05 22:12:32（`cargo build --release`，前端 `dist` 22:10:27 已内嵌）
- 对照构建（中枢，移植来源）：`D:\codeX\meeting`，浏览器投屏与 DLNA 接收端已在那里验证成熟
- 机器：i9-14900KF / RTX 5080 / 96 GB / Win11 26200，局域网地址 192.168.0.27
- 素材：`.verify/test.h264`（1 793 341 B，Annex-B，90 个访问单元，3 个 IDR，1280×720）、`.verify/test.mp4`（2 917 550 B，8 s，h264+aac，testsrc2 带时码）

## 1. 结论

1. **两条腿都在真实产品路径上跑通了。** 浏览器投屏：扩展协议 WebSocket 收流 → 与 AirPlay 镜像共用的 24 字节帧头 → WebCodecs 解码 → 投屏窗口画出画面；DLNA：SSDP 发现 → dd.xml/SCPD → SOAP `SetAVTransportURI`+`Play` → `IMFMediaEngine` 独立窗口播放，进度与时长正确回报。
2. **投屏窗口由应用自己打开**（`--auto` 模式：脚本一次都没调用 `receiver_stage_open`；应用日志给出开与关的锚点 `2026-11-05T14:13:09Z INFO aerosend::receiver::stage: Receive stage opened on monitor auto` 与发送端挂断后的 `14:13:23 Receive stage closed`，见 `.verify/app-run2.log:34`），并且浏览器来源和 AirPlay 来源共用同一个解码面，谁在投谁占墙。
3. 浏览器腿画面证据：投屏窗口画布 `1280×720`，采样亮度 126–130（非黑帧），截图里是解码出来的 testsrc2 帧，左上角时码 `00:00:04.933 / 74` 与发送侧一致 —— 见 `.verify/browser-stage.png`。
4. 浏览器腿计数证据（14 s，15 fps）：已收帧 182、关键帧 7、视频 3.64 MB、**丢弃帧 0**、画面 1280×720、连接端 `192.168.0.27:56068`；接收页指标为「已收帧 72 / 关键帧 3 / 画面 1280×720 / 解码帧率 10 fps / 丢弃帧 0 / 视频 1.5 MB」，徽标「WebSocket 监听 / 扩展已连接 / 配对码 100076」—— 见 `.verify/browser-page.png`。
5. DLNA 腿证据：`dlna_start` 返回 `location = http://192.168.0.27:8290/dd.xml`；控制点从 dd.xml 解析出 `controlURL = http://192.168.0.27:8290/ctl/AVTransport`；`SetAVTransportURI`/`Play` 均 HTTP 200；`phase` 从 `playing` 走到 `ended`，`position` 0.24 → 4.30 → 8.02，`duration` 8.0；`GetPositionInfo` 实测 `RelTime=0:00:03 / TrackDuration=0:00:08`，再查 `RelTime=0:00:07`；播放窗口 `PrintWindow` 截图 `.verify/dlna-player2.png` 是解码后的画面，时码 `00:00:07.207 / 218`。
6. 单测：`cargo test --lib` 退出码 0，**405 passed / 0 failed / 6 ignored**；`npm run build`（tsc + vite）干净。
7. **两条腿的「有画面」最终判定仍需要人眼。** 本报告给出的是机器证据（像素亮度、解码帧计数、时码一致性、窗口截图），不等于用户视角的流畅度与观感。

## 2. 浏览器腿曾经不出画面：根因在测试工装，不在接收端

第一轮（`browser-run1.log`，日志内时间 13:55，UTC；本机 21:55）接收端计数完全正常（发送侧 sent 156 frames，接收端 156 帧 / 6 关键帧 / 3 145 938 B / **丢弃 0**），但投屏窗口停在「预览解码失败」，投屏侧还收到 14 次 `{"type":"keyframe"}`。把投屏窗口的 `console.error` 用 CDP 抓出来后只有一句话：

```
DataError: Failed to execute 'decode' on 'VideoDecoder':
A key frame is required after configure() or flush().
If you're using AVC formatted H.264 you must fill out the description field in the VideoDecoderConfig.
```

即：解码器在 configure() 之后**没有从第一个 chunk 里认出一个随机接入点**。接收端代码与中枢逐行等价（`avc1.<sps[1..3]>`、不传 `description`、Annex-B 入流），所以问题只可能在喂进去的字节。

根因是 `tools/browser-sender.mjs` 的访问单元切分：它记录的是「下一个起始码之后的位置」，却拿这个位置当上一个 NAL 的结束，于是**每个 NAL 尾部都多带了下一段的 4 字节起始码**，IDR 的最后一个 slice 后面挂着 `00 00 00 01`，Chrome 的 Annex-B 分支就再也认不出这是一个干净的 IDR。改成同时记录「起始码位置」和「NAL 本体位置」、按前者截断后，自检探针直接证明打包正确：

```
probe key=true nalTypes=7,8,6,5 head=000000016742c01fda014016 tail=d75d75d75d75d780
```

（SPS/PPS/SEI/IDR 四段，尾部是 slice 的真实字节而不是起始码。）修完再投，投屏窗口第 1 秒采样就是 1280×720 的解码画面，丢弃帧 0，`{"type":"keyframe"}` 请求为 0 次（run2–run5 全为 0）。**结论：接收端无需改动，这条腿的解码路径本来就是对的。**

## 3. 验证中发现并修掉的三个界面问题

| 问题 | 现象 | 修法 |
| --- | --- | --- |
| DLNA 卡片「设备地址」显示的是设备名 | 卡片写 `AirCast Studio:8290`，而控制点真正要用的是 IP:端口 | [src/pages/Receiver.tsx:629](file:///D:/codeX/AeroSend/src/pages/Receiver.tsx#L629) 新增 `hostOf()`，取 `dlna.location` 的 `host:port`，完整 URL 放 `title`；实测卡片现在是「设备地址 192.168.0.27:8290 / 播放状态 播放中 / 正在播 test.mp4」 |
| 预览通道接不上被说成「解码失败」 | AirPlay 接收端没开时投屏窗口报「预览解码失败 / 本页不再画图」，误导用户以为解码器坏了 | [src/components/MirrorStage.tsx:223](file:///D:/codeX/AeroSend/src/components/MirrorStage.tsx#L223) attach 被拒只表示这条通道没开：`setPhase("waiting")` + `console.warn`，真正的解码异常仍走 `recover()` 的 error 分支 |
| 投屏窗口抢跑了一个错误的来源 | 窗口刚起来时两个状态都还没读到，默认按 AirPlay attach，于是白报一次「请先开启接收」，空闲提示也写着「在 iPhone 控制中心里选择…」 | [src/pages/ReceiveStage.tsx:42](file:///D:/codeX/AeroSend/src/pages/ReceiveStage.tsx#L42) 改为**只有真的在投的那条腿才挂解码器**（`active = mirroring || connected`），空闲提示按「只开了浏览器通道」给扩展地址；重测后投屏窗口 console 一条告警都没有 |

## 4. 移植内容清单（本轮及前几轮，接收页三来源）

- `src-tauri/src/receiver/browser.rs`（53 260 B）—— 手写 RFC 6455 的 9407 端口 WebSocket 接收端：`GET /stream?token=<6 位码>`、`hello`/`welcome`/`keyframe` 文本帧、24 字节小端媒体头。`info_reply` 保留 `"service": "horizon-browser"`，中枢验证过的 MV3 扩展不需要改就能发现 AeroSend。
- `src-tauri/src/receiver/dlna.rs`（117 716 B）—— SSDP NOTIFY/M-SEARCH、`/dd.xml`、`/scpd/*`、`/ctl/*` SOAP、`/evt/*` GENA，固定 8290 端口，`SERVER = Windows/10.0 UPnP/1.1 AirCast-Studio/1.0`，`AEROSEND_DLNA_TRACE=1` 出请求级日志。
- `src-tauri/src/receiver/player.rs`（31 671 B）—— `IMFMediaEngine` 独立 UI 线程 + `AirCastPlayer` 窗口；windows 0.58 没有 `*_Impl` trait，通知回调是手写的 `IMFMediaEngineNotify_Vtbl` + `#[repr(C)]` 对象。
- `src-tauri/src/receiver/runtime.rs` —— 两条镜像腿共用一个 `FrameHub`，`BrowserStatus` / `DlnaStatus` 给界面。
- `src-tauri/src/commands/receiver.rs` + `lib.rs` —— 注册 `browser_start/stop/status/code/preview/preview_stop/keyframe` 与 `dlna_start/stop/status`。
- `src/pages/Receiver.tsx` —— 接收页改成三来源：来源切换（AirPlay / 浏览器）、共用解码面、各自的指标组与两张来源卡片（浏览器投屏、DLNA 渲染器）。
- 工装：`tools/browser-sender.mjs`（回放 Annex-B）、`tools/verify-browser.mjs`（CDP 驱动 + 截图 + 控制台抓取，`--auto` 走应用自动开窗路径）、`tools/verify-dlna.mjs`（用 `node:http` 单连接做 SOAP，绕开 undici 双连接）、`tools/cdp-console.mjs`、`tools/serve-media.mjs`、`tools/capture-window.ps1`。

## 5. 已知边界与下一步

1. **浏览器腿画面证据此前只用工装覆盖，本轮补上了真实扩展。** `tools/browser-sender.mjs` 回放文件验证协议与解码面；随后用户拿中枢那份 MV3 扩展直连 `ws://192.168.0.27:9407/stream?token=100076`，`app-run2.log:333-338` 记录了两次真会话（本机 22:31:08 起 46 秒、22:36:43 起 **169 秒**），投屏窗口都由应用自动开合。同一次测试里用户也撞到过一个报「连接接收端超时」的失败：根因在发送端扩展自己（局域网扫描把浏览器连接池占死，投放的 WebSocket 拿不到 socket，接收端连 SYN 都没收到），不在 AeroSend —— 逐条证据与修复见中枢仓库 `D:\codeX\meeting\docs\verification-2026-11-05-browser-cast-timeout.md`。
2. **两条腿同时投时只有一面墙**：AirPlay 在镜像时优先占墙，浏览器画面排队等下一次（这是移植过来的既有约定，中枢同款）。
3. `cargo test --workspace` 现在编译不过 `examples/mirror_perf.rs` 与 `examples/media_probe.rs`（`MirrorWriter::connect` 多了一个参数，是 AirPlay 发送侧在改的接口），与本次接收端移植无关，本轮只跑 `cargo test --lib`。
4. 投屏窗口在扩展断开后按既有约定自动关闭；主窗口指标里的「解码帧率」是主窗口自己那个解码面的速率（本轮实测 10 fps，发送侧 15 fps），不是墙上的速率。

## 6. 复现步骤

```bash
# 1. 起接收端（私有 target、独立 WebView2 数据目录、CDP 9334）
cd /d/codeX/AeroSend
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9334 --remote-allow-origins=*" \
WEBVIEW2_USER_DATA_FOLDER="D:/codeX/AeroSend/.verify/wvdata-lebo" AEROSEND_DLNA_TRACE=1 \
./target-lebo/release/aerosend.exe

# 2. 浏览器腿：不碰投屏窗口，让应用自己开
CDP_PORT=9334 node tools/verify-browser.mjs --auto --seconds 14 --fps 15

# 3. DLNA 腿：先起媒体源，再走一遍控制器
node tools/serve-media.mjs 8399 .verify/test.mp4 &
CDP_PORT=9334 node tools/verify-dlna.mjs --media http://192.168.0.27:8399/test.mp4 --hold 12
powershell -NoProfile -ExecutionPolicy Bypass -File tools/capture-window.ps1 AirCastPlayer .verify/dlna-player2.png
```

原始日志：`.verify/browser-run5.log`（修好后，`--auto`）、`.verify/browser-run1.log` / `.verify/browser-run2.log`（工装打包 bug 现场）、`.verify/dlna-run2.log` / `.verify/dlna-run4.log`、`.verify/app-run2.log`（应用侧开/关投屏窗口与接收端日志）、`.verify/sender-probe.log`（修好后重跑 `SENDER_PROBE=1` 的打包自检，与上文引用的三行一致）。
截图：`.verify/browser-stage.png`（墙上的画面）、`.verify/browser-page.png`（接收页指标）、`.verify/dlna-player2.png`（DLNA 播放窗口）。

## 7. 1.1.0 打包记录（2026-11-06）

本机已安装的 1.0.0（`%LOCALAPPDATA%\AirCast Studio\aerosend.exe`，2026-11-04 22:53）不含浏览器投屏与 DLNA 接收，本轮改动打成了 1.1.0。

| 步骤 | 结果 |
| --- | --- |
| 版本同步 | `src-tauri/tauri.conf.json` / `package.json` / `src-tauri/Cargo.toml` 三处 1.0.0 → 1.1.0（无 UI 硬编码版本） |
| Rust 预检 | `cargo check --workspace` exit 0，日志 `.verify/cargo-check-packaging.log` |
| 前端预检 | `npm run build`（tsc + vite）exit 0，日志 `.verify/npm-build-packaging.log` |
| 打包 | `npm run tauri build` exit 0，4m 44s，日志 `.verify/tauri-build-1.1.0.log` |
| NSIS | `src-tauri/target/release/bundle/nsis/AirCast Studio_1.1.0_x64-setup.exe`，34 687 864 B，11-06 06:38 |
| MSI | `src-tauri/target/release/bundle/msi/AirCast Studio_1.1.0_x64_en-US.msi`，47 251 456 B，11-06 06:37 |
| 旧包 | 11-04 的 `..._0.1.0_...` 两个文件原样保留，未被覆盖 |

包内确实带上了两条新腿：构建日志编译了 `src-tauri/src/receiver/`（`.verify/tauri-build-1.1.0.log:813` 处的告警锚在这个模块），且 `target/release/aerosend.exe` 里 `{"type":"keyframe"}`、`urn:schemas-upnp-org:device:MediaRenderer:1`、`SetAVTransportURI`、`browser_status`、`dlna_status` 全部命中；`horizon-browser` 整串搜不到，但字节流里 `-browser` 与 `horizo` 相邻出现、中间夹着指令字节，是字面量在代码段被拆开，不是缺失。这个 1.1.0 exe 本身没有重跑运行时 `/info`（上一轮的真应答是 `target-lebo` 构建做的），装好后请以实际应答为准。

安装后需要人眼确认的两件事：接收页「浏览器扩展」开关能否连上并出画面，「DLNA」开关能否被媒体投屏搜到并播起来。浏览器腿的发送端扩展不在这个安装包里（它在会议白板启动器一侧），所以本机仍需要 0.5.2 的 hub 包或「加载已解压的扩展程序」指向 `D:\codeX\meeting\extension`。
