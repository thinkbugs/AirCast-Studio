# AirCast Studio

Windows 上的专业级 AirPlay / DLNA **发送端**（另有 [macOS 版](#macos-版)，能力与缺口见该节）。独立项目，与 `D:\codeX\meeting`（HORIZON 会议白板启动器，接收端）不共享代码，只共享协议。

> 产品名由 AeroSend 更名为 **AirCast Studio**。协议标识（SDP 会话名、`Server: AeroSend/1.0`、防火墙规则名）与包名 `aerosend` 保持不变，避免同一台机器上出现两套身份或重复的防火墙规则。

技术栈：Tauri 2 + React 18 + Vite 6 + Rust（采集/编码/协议全在 Rust 侧）。

## 界面

| 投屏 | 设备 |
| --- | --- |
| ![投屏](docs/shots/ui-cast.jpg) | ![设备](docs/shots/ui-devices.jpg) |

| 媒体 | 设置 · 扩展屏 |
| --- | --- |
| ![媒体](docs/shots/ui-media.jpg) | ![设置](docs/shots/ui-settings.jpg) |

| 接收（本机作为 AirPlay 接收端） | 文件传送 |
| --- | --- |
| ![接收](docs/shots/ui-receiver.jpg) | ![文件](docs/shots/ui-files.jpg) |

| 批注层（全屏透明叠加） | 侧栏批注控制 |
| --- | --- |
| ![批注](docs/shots/annotation-overlay.png) | ![批注侧栏](docs/shots/annotation-sidebar.png) |

## 能力

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 设备发现 | ✅ | mDNS `_airplay._tcp` / `_raop._tcp`，扫描不到时可手填 `ip` 或 `ip:port` |
| 屏幕镜像 | ✅ | AirPlay 2：pair-verify → FairPlay → SETUP(plist) → AES-128-CTR 视频流；DXGI Desktop Duplication → x264（zerolatency）/ NVENC / QSV |
| 镜像音频 | ✅ | 镜像会话内的 stream 96，两种方言按协商结果分派：AirPlay 2（macOS/AppleTV）= WASAPI loopback → s16le → ALAC verbatim（352 采样/包）→ ChaCha20-Poly1305，边界与周期 announce（PTP `0xd7` / NTP `0xd4`），并应答接收端的 `0xd5` 重传请求；AirPlay 1（UxPlay 系）= AAC-LC（1024 采样/包）→ RTP + AES-128-CBC，独立 control socket 每 3 s 发 RTP↔NTP 同步包 |
| 系统音频 | ✅ | RAOP 扬声器通道：WASAPI loopback → s16be → L16（PT 96，44.1 kHz 立体声，明文，352 帧/包）；同时带 RTCP SR 和 SETUP 要求的 control/timing 端口 |
| 媒体投屏（DLNA/UPnP AV） | ✅ | 视频、图片、音乐三类都能投：SSDP 发现渲染器 → SOAP 控制（DIDL 按类型给出 `videoItem`/`imageItem.photo`/`audioItem.musicTrack`）+ 内置 HTTP 媒体服务器（地址自带扩展名，只看 URL 的接收端也能认出类型），接收端自己拉流、自己计时 |
| 批注 / 标注 | ✅ | 独立全屏透明置顶窗口（第二个 webview 文档），7 工具 × 6 色 × 3 笔宽 + undo/clear；Lock 走 `WS_EX_TRANSPARENT` 鼠标穿透；墨迹由桌面复制器随屏幕一起送出去，不加第二条编码链路；导出 PNG 走 Windows 原生保存框 |
| AirPlay 接收 | ✅ | 本机作为接收端：mDNS 广播、RTSP、pair-verify、FairPlay、镜像 TCP；H.264 交给 WebCodecs 解码；RAOP 音频直接出声，镜像音频只统计（既无 AAC-ELD/AAC-LC 解码器，也无 ALAC 解码器） |
| 局域网文件传送 | ✅ | SnapDrop 兼容传送页与 /upload 接口：扫码即用，手机把文件中继到本机或直接 POST；两台装了 AirCast Studio 的电脑通过 mDNS 互相发现，可互发文件；保存目录、设备名与端口可配 |
| 托盘、设置持久化 | ✅ | 双击托盘恢复窗口；`settings.json` 写入-改名原子落盘 |

## 数据链路

**AirPlay 2 镜像（`_airplay._tcp` 且带 `pk`）**

```
DXGI duplication ──► encoder (x264 zerolatency / NVENC / QSV) ──► access units ──► AVCC ──► 密封 ──► TCP 数据口
WASAPI loopback  ──► ffmpeg 重采样/下混 ──► 音频帧 ──► 密封 ──► UDP 数据口（+ control 口 announce / 重传应答）
                                                                                          │
RTSP  GET /info → pair-setup → pair-verify → fp-setup ×2 → SETUP(stream 96 + stream 110) → RECORD ──┘
```

背压：编码输出队列 `MAX_BACKLOG_FRAMES = 6`，超帧丢弃而不是堆积延迟。

stream 96 在两种接收端上是**两套字节**，按握手实际协商的结果分派（`stream/mirror.rs`）：

- **AirPlay 2**（macOS 原生接收端、AppleTV）：`ct=2` 声明 ALAC verbatim，352 采样/包，帧内不带 frame-size 字段；
  每包用 pair-verify 共享密钥前 32 字节做 ChaCha20-Poly1305，nonce 由包序号小端填进 `[4..6]`，AAD 取 RTP 头
  `[4..12]`，密文后附 8 字节 nonce。发送口与 announce 口都是 SETUP 里我们自己绑定并上报的那一对。边界包置 marker，
  并先发 `0xd7`（PTP，28 字节，纳秒 + timeline）或 `0xd4`（NTP，20 字节，32.32 时钟）announce，此后每 900 ms
  （NTP 会话 250 ms）重复一次；`latencyMin` 取 250 ms——浅值（100 ms）下接收端保持收包却不出声。
  接收端在音频 control 口发 `0xd5` 请求重传，本端以 `0xd6` + **原始包字节**应答（保留最近 512 包）。
- **AirPlay 1**（UxPlay 系等按协商值分派的接收端）：FairPlay `ekey`/`eiv` + AAC-LC，每包 1024 采样，
  AES-128-CBC 每包从 `eiv` 重置、只加密整块（尾块与 12 字节 RTP 头明文），独立 control 口每 3 s 收一次
  RTP↔NTP 同步包（没有同步包这类接收端不取音频）。Apple 原厂发送端在该流上用 AAC-ELD，本机 ffmpeg 没有
  AAC-ELD 编码器，因此这条路径协商为 AAC-LC，见「已知限制」。

**RAOP 音频（`_raop._tcp` 扬声器）**

```
WASAPI loopback ──► ffmpeg 重采样 ──► s16be L16（352 帧/包） ──► RTP :44.1kHz ──┐
                                                                                 ├─► 接收端
RTSP  OPTIONS → ANNOUNCE(SDP: L16/PT96) → SETUP → RECORD → … → TEARDOWN ◄────────┘
                                          │
                                          └─ 带 client_port / control_port / timing_port；RTCP SR 发往接收端 control_port
```

`_raop._tcp` 是 AirPlay 的扬声器服务，只承载音频，所以这条通道不发视频；屏幕镜像走上面的 AirPlay 2 通道。`pk` 是判断依据：带 Ed25519 身份广播的设备才能做 pair-verify。

**媒体投屏（DLNA/UPnP AV）**

```
SSDP M-SEARCH ─► 渲染器 ─► GET 设备描述 ─► 解析 3 个 service control URL
                                              │
本地文件 ─► 内置 HTTP 媒体服务器(206/Range/416/HEAD) ◄── SetAVTransportURI(DIDL) ─► AVTransport
URL 直投 ─► 不经本地服务器                                              Play/Pause/Stop/Seek(REL_TIME)
                                                                        RenderingControl Set/GetVolume
                                                                        ConnectionManager GetProtocolInfo
```

关键约束：渲染器是**拉**的一方，所以媒体服务器必须正确实现 Range 分段与 `Content-Range`；播放进度、时长、音量都从设备读回，界面不自己造时钟。供出的地址是 `/m/{id}.{ext}`——扩展名从注册文件带来，只作为提示：不少渲染器（含 HORIZON 中枢）只看地址认类型，MIME 与字节数的权威仍是注册的那份文件。

## 目录

```
design/              图标源文件（app-icon.svg：1024 方图、透明圆角底）
src/                 React 前端（两个文档：index.html 主控 / annotate.html 批注层，样式表互不包含）
  pages/Home         投屏：会话状态与指标、采集源、附近设备
  pages/Receiver     接收：开关、身份、解码预览与链路指标
  pages/Files        文件：二维码、接收列表与保存目录
  pages/Media        媒体投屏：渲染器列表、传输控制与投出类型（视频/图片/音乐）
  pages/Devices      设备发现、手动添加与防火墙引导
  pages/Settings     设置（投屏与协议 / 音频 / 扩展屏 / 编码能力 / 关于）
  pages/AnnotationOverlay  全屏透明批注层
  components/        Sidebar（导航与状态卡）TitleBar（自绘标题栏）StatusBar（底部状态条）PairingDialog FirewallHelp
  styles/globals.css 设计系统：色彩、间距、圆角与全部组件样式
src-tauri/src/
  airplay/           discovery(mDNS) handshake(pair-verify/FairPlay) mirror(加密流) h264 rtp aes
  capture/           screen(DXGI，按主屏桌面矩形选 adapter+output) encoder ffmpeg-sidecar audio(WASAPI) audio_encoder adts
  stream/mirror.rs   AirPlay 2 镜像：握手 → 采集/编码 → AES 加密写入数据口
  stream/mirror_audio.rs 镜像音频（AirPlay 1 方言）：AAC-LC → RTP + AES-128-CBC → stream 96 数据口，control 口发同步包
  stream/ap2_audio.rs  镜像音频（AirPlay 2 方言）：ALAC verbatim → ChaCha20-Poly1305 → stream 96，announce 与重传应答
  stream/session.rs  RAOP 音频：协商 → 采集/重采样 → L16 RTP
  stream/pipeline.rs 镜像与采集共用的编码管线（背压、access unit 分组）
  upnp/              ssdp device xml avt caster media_server http net
  commands/          30 个 Tauri 命令（前端只通过它们访问协议层）
  annotation/        批注窗口生命周期（开 / 关 / 鼠标穿透），墨迹本身在 canvas 里
  receiver/          AirPlay 接收端：airplay/（RTSP/pairing/FairPlay/mirror/L16）+ runtime.rs（生命周期、mDNS、预览通道）
  transfer/          局域网文件传送：server.rs（axum：SnapDrop 页面、WS 中继、/upload）+ 会话内接收列表
tests/               集成与互操作用例
docs/TEST-REPORT-phase4-5.md   音频 + DLNA 那一轮的验证记录
docs/TEST-REPORT-phase6.md     批注层与采集链路加固那一轮的验证记录
docs/TEST-REPORT-phase7.md     AirPlay 2 镜像与 RAOP L16 互操作记录
docs/TEST-REPORT-phase8.md     镜像音频（stream 96）验证记录
docs/TEST-REPORT-phase9.md     前端中文本地化验证记录
docs/TEST-REPORT-performance.md 镜像全链路分阶段耗时与流畅度优化记录
docs/TEST-REPORT-mirror-stall.md 10053 断流、弹窗与中途 refused data 三处根因与修复
docs/TEST-REPORT-media-cast.md  媒体投屏改名与图片/音乐投屏的根因、修复与实测
docs/TEST-REPORT-airplay-pairing.md AirPlay 2 HAP 配对（配码 → 凭据持久化 → 真机会话）
docs/TEST-REPORT-macos-403-and-ui.md macOS 原生接收端 403/密码门与界面这一轮
docs/TEST-REPORT-extended-screen-cast.md 扩展屏投屏与批注落屏的实测
docs/TEST-REPORT-macos-screen-audio.md 镜像音频 AirPlay 2 方言（ALAC + ChaCha20-Poly1305）根因与真机打通
```

## 开发

```bash
npm install
npm run tauri dev            # 开发（vite 已忽略 src-tauri/target，避免 EBUSY）
npm run build                # 前端类型检查 + 打包
npm run tauri build          # 发布安装包
npx tauri icon design/app-icon.svg -o src-tauri/icons    # 改了图标源就重新生成全套（托盘用同一张内嵌图）
```

需要 ffmpeg（`ffmpeg-sidecar` 会自动定位随包或系统 ffmpeg）。编码器可用性不是看 `ffmpeg -encoders` 列没列出来，而是真的喂一帧去打开它——本机就出现过列了 `h264_nvenc` 却在第一帧报 `Cannot load nvcuda.dll` 的情况；`Auto` 会选真正能打开的那个。

## 测试

```bash
cd src-tauri
cargo test                                              # 178 单测 + 集测通过 / 5 忽略
AEROSEND_PEER=127.0.0.1:5000 \
  cargo test --test test_interop_airplay -- --ignored --nocapture --test-threads=1
cargo test --test test_interop_hub_dmr -- --ignored --nocapture --test-threads=1
```

AirPlay 互操作需要 HORIZON 接收端在镜像页在线（RAOP 音频 + AirPlay 2 镜像 + mDNS 能力广播三条）；DLNA 那条需要一个真实渲染器在场（例如 HORIZON 启动器的 `dlna-probe`），它会真的解码我们供出的字节。音频相关用例自带 `ffplay` 声源——WASAPI loopback 只镜像正在播放的声音，空闲机器上采不到东西。

接收与文件传送的链路与实测见 [docs/DESIGN-receiver-and-transfer.md](docs/DESIGN-receiver-and-transfer.md)。

完整结果与限制见 [docs/TEST-REPORT-phase4-5.md](docs/TEST-REPORT-phase4-5.md)、[docs/TEST-REPORT-phase6.md](docs/TEST-REPORT-phase6.md)、[docs/TEST-REPORT-phase7.md](docs/TEST-REPORT-phase7.md)、[docs/TEST-REPORT-phase8.md](docs/TEST-REPORT-phase8.md)、[docs/TEST-REPORT-phase9.md](docs/TEST-REPORT-phase9.md)，以及 [性能](docs/TEST-REPORT-performance.md)、[断流修复](docs/TEST-REPORT-mirror-stall.md)、[媒体投屏](docs/TEST-REPORT-media-cast.md)、[配对](docs/TEST-REPORT-airplay-pairing.md)、[macOS 403 与界面](docs/TEST-REPORT-macos-403-and-ui.md)、[扩展屏](docs/TEST-REPORT-extended-screen-cast.md) 与 [镜像音频 AirPlay 2 方言](docs/TEST-REPORT-macos-screen-audio.md) 各轮。

投照片这一条还依赖接收端：HORIZON 中枢要把 `img-src` 放开到 `http:`，否则图片字节完整到达却渲染不出来（页面源是 `http://tauri.localhost`，局域网地址不属于 `'self'`）。

## 已知限制

- 真实对端已覆盖 macOS 原生接收端（iMac，HAP 配码 + 密码门，镜像画面/延迟/会话结束/重投均实测）与安卓 AirReceiver（RTSP SETUP 方言）；**尚未做过 Apple TV 与第三方电视**，其余对端为 HORIZON 接收端与协议级 fake 设备。
- **AirPlay 1 方言的镜像音频编码格式不是 Apple 原厂的 AAC-ELD**：ffmpeg 官方 Windows 构建没有 AAC-ELD 编码器（需要 libfdk_aac），这条路径按 `ct=4`（AAC-LC，1024 采样/包）协商 stream 96。按协商值分派的接收端（UxPlay 系）可以解，Apple 硬件发送端在该流上固定用 `ct=8`（AAC-ELD，480 采样/包），未在 Apple TV 上验证。HORIZON hub 收下这条流后丢弃，所以「接收端接受」只证明协商与封包格式。AirPlay 2 路径不受这条限制——它按 `ct=2` 发 ALAC verbatim，不需要 AAC 编码器。
- **AirPlay 2 镜像音频在 macOS 上是否出声未经人耳确认**：2026-11-04 一轮实测到的是 stream 96 协商 200 OK、按 352 采样/包实时投递到接收端指定的端口、接收端 20 s 内不拆会话、TEARDOWN 200 OK（见 [镜像音频测试报告 §6](docs/TEST-REPORT-macos-screen-audio.md)）。中枢自研接收端只统计该流字节、无 ALAC 解码器，不能替代这个判断。
- **AirPlay 1 方言的 UDP 丢包不重传**：那条路径不接 retransmit 请求，局域网丢包直接造成音频空洞；A/V 同步只依赖每 3 s 的同步包，未做音视频时间轴校准（AirPlay 2 路径已实现 `0xd5 → 0xd6` 重传应答）。
- **AirPlay 2 路径不做方言降级**：若某接收端在 AirPlay 2 会话里只接受 `ct=4`，当前不会改发 AAC-LC，结果是协商失败后只投画面。
- **RAOP 只承载音频**：`_raop._tcp` 是 AirPlay 的扬声器服务，接收端只解 L16。屏幕画面走 AirPlay 2 镜像通道；不带 `pk` 的设备（或手填地址）只能投音频。
- **批注端到端已实测**（2026-11-03）：投扩展屏时批注窗口落在被投的那块屏（`GetWindowRect` = 扩展屏桌面矩形），墨迹在接收端解码画面的同一归一化坐标出现，见 [扩展屏投屏测试报告 §3.7](docs/TEST-REPORT-extended-screen-cast.md)。批注工具条本身也是屏幕内容，会随画面一起投出去。
- 网络要求：镜像走组播发现，公司网络屏蔽 mDNS/SSDP 时使用手填地址入口。
- 界面文案为中文；协议与采集的深层错误链（RTSP 状态码、DXGI/ffmpeg 报错等）保留英文原文，便于和日志、上游文档对照。

## macOS 版

macOS（Apple Silicon，13.3 及以上）由 GitHub Actions 的 `macos-26` 任务构建，产出 `.app` 与 `.dmg`（ad-hoc 签名、未公证）。

- **首次打开**：右键「打开」，或执行 `xattr -dr com.apple.quarantine "/Applications/AirCast Studio.app"`。
- **发送端**：显示器列表与分辨率直接查询 CoreGraphics（`CGGetActiveDisplayList`，与 ffmpeg 的 `Capture screen N` 同源），采集输入使用字符串形式 `Capture screen N:none`（不依赖摄像头枚举）；屏幕采集需要「屏幕录制」权限（系统设置 → 隐私与安全性 → 屏幕录制，授权后重启 App），ffmpeg 首次运行还可能询问「摄像头」权限（仅用于 AVFoundation 枚举视频设备，不录制画面），两者都请允许。编码优先 `h264_videotoolbox`，其次 `libx264`；FairPlay helper 为同一份 Go 源码的 macOS 构建。
- **扩展屏（macOS）**：设置 → 扩展屏 启用后，应用内通过私有 CoreGraphics `CGVirtualDisplay` 创建一块名为「AirCast Studio 扩展屏」的虚拟显示器（不需要安装驱动，退出应用即移除）；投屏时在「投屏」页选择它即可。分辨率可选 720p / 1080p / 1440p / 4K / 超宽，按 1× 输出（物理像素 = 所选分辨率）。该 API 属私有接口，未来系统升级可能失效；冒烟结果见 `docs/TEST-REPORT-macos-build.md`。
- **AirPlay 接收**：mDNS 5353 与系统 mDNSResponder 通过 `SO_REUSEPORT` 共享；若系统自带 AirPlay 接收器占用 5000 端口，会自动改用随机 RTSP 端口并在 mDNS 广播实际端口。
- **DLNA 接收播放**：使用系统 `AVPlayer` + `AVPlayerView`（`receiver/player_mac.rs`）播放控制器推送的 HTTP 媒体，支持播放/暂停/停止/精确拖动/音量/静音，播放窗口铺满所选显示器；播放结束、停止或出错时自动收起窗口，接收页也可手动「收起画面」，再次投送或点「放到扩展屏」恢复显示；协议信息不再广播 macOS 无法解码的 Matroska/AVI/WMA。已验证 MP4 视频真实解码出画与进度回报，见 `docs/TEST-REPORT-macos-build.md`。
- **DLNA 投送（发送端）**：内置媒体服务器在 macOS 上会把 `accept()` 得到的套接字改回阻塞模式，修复传输约 256 KB 后 `EAGAIN` 截断导致接收端卡在缓冲的问题；已用 22 MB / 15 秒 MP4 验证完整下载与 AVPlayer 连续播放。
- **已知缺口**：
  - 系统音频回环（WASAPI loopback）在 macOS 上不可用：AirPlay 镜像只投画面，RAOP 音频投送会明确报错。
  - AirPlay/浏览器接收端本地音频输出只接了 Windows waveOut：接收画面可看，声音暂不出（不拒绝对话，仅丢弃音频样本）；DLNA 接收播放走 AVPlayer，有声音输出。
  - 更新检查可用，但安装需从发布页手动下载 DMG；首次使用会请求「本地网络」权限（Info.plist 已声明用途）。
- **重建**：推送到 `main` 或手动运行 `macOS build` 工作流；产物在 Actions artifact `AirCast-Studio-macos-arm64`，并自动更新到对应版本的 GitHub Release（arm64 产物会覆盖同名 DMG/zip）。

## 许可

GPL-3.0，见 [LICENSE](LICENSE)。

随包分发的第三方组件保留其原有许可：

- `src-tauri/assets/snapdrop`：Snapdrop 前端页面，GPL-3.0，© Robin Linus。
- `src-tauri/resources/fpsap`：FairPlay SAP helper，LGPL-3.0，来源与许可文本见 [src-tauri/resources/fpsap/NOTICE.txt](src-tauri/resources/fpsap/NOTICE.txt)。
