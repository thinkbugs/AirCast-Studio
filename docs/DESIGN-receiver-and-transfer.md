# 接收与文件传送：链路、边界与验证

- 日期：2026-11-03
- 范围：AirCast Studio 新增的两个角色——**AirPlay 接收端**（`src-tauri/src/receiver/`）与**局域网文件传送**（`src-tauri/src/transfer/`）
- 来源：从 `D:\codeX\meeting` 移植。接收引擎来自 `crates/horizon-cast` 的 `airplay` 模块，传送服务来自 `src-tauri/src/snapdrop_server.rs`；两者都改为本仓库自有的模块，不再依赖 meeting 的 crate。

## 1. 为什么能移植

`horizon-cast` 的 AirPlay 模块只依赖三样东西：一个错误类型、四个组播/网卡工具函数、以及 Windows CNG 与 waveOut。它在协议层不引用 Tauri、不引用 Media Foundation 的解码器、也不引用 meeting 的播放器——**解密后的 H.264 帧通过 `FrameSink` trait 交出去**，由外壳决定怎么显示。所以移植边界是干净的：

| 层 | 处理 |
|---|---|
| `airplay/{rtsp,pairing,fairplay,crypto,mirror,mdns,plist,session,nacl}` | 原样复制，仅改模块路径 |
| `error.rs` | 原样复制为 `receiver::error` |
| `discovery` 的四个符号 | 重写为 `receiver::discovery`：`primary_interface` 用 UDP 路由探测，`multicast_socket` 用 socket2 在每个网卡上 join，网卡枚举改用仓库已有的 `if-addrs` |
| FairPlay 表（10 个 `.bin` + `vectors.txt`）、bplist 夹具 | 复制到 `src-tauri/resources/`，测试夹具也带过来 |
| windows 0.61 → 0.58 | 只需要改 `waveOutOpen` 的两个空回调参数（`None` → `0`）；其余 API 签名一致，省掉一整份 windows crate |

移植后 **74 个单测通过、2 个忽略**（忽略的两个需要真实声卡），包括脚本化 sender 完成 pair+mirror 的整段握手。

## 2. 接收链路（逐节点）

```
iOS/Mac 控制中心
   │  ① mDNS：_airplay._tcp（带 pk，可镜像）+ _raop._tcp（<MAC>@<name>，音频）
   ▼
[Responder 线程] ── 5353 组播，每个网卡 join 一次，TTL 255
   │  ② TCP 5000：OPTIONS → GET /info（bplist：codecs/features/model/pk）
   ▼
[RTSP 会话线程] accept_until(stats, stop)
   │  ③ /pair-setup + /pair-verify（Ed25519/X25519，状态位 paired）
   │  ④ /fp-setup（FairPlay 164/164，状态位 fairplay；解锁视频密钥流）
   │  ⑤ SETUP：音频端口 + 镜像 streamConnectionID（回数据端口）
   │  ⑥ RECORD
   ├── 音频：UDP L16（或 RSA 包着的 AES-128-CBC）→ 重排 → 大端转小端 → waveOut（默认输出）
   └── 视频：mirror TCP → AES-128-CTR → Annex-B 帧 → FrameSink
                                    │
                                    ▼
                        [FrameHub] 24 字节头 + payload
                         · 队列 16 帧；溢出丢最早并打"有洞"标记（bit 2）
                         · join 缓冲：从最近 IDR 起 120 帧 / 16 MB，供中途挂上的预览回放入口
                                    │  Tauri Channel（每帧一条 ArrayBuffer）
                                    ▼
                        [MirrorStage] WebCodecs VideoDecoder
                         · 从 SPS 取 avc1.PPCCLL，configure 不带 description（Annex-B）
                         · 先软件解码；失败一次换硬件；delta 遇洞跳过等 IDR
                         · rAF 只画最新一帧；backing store 跟随源分辨率
```

界面上的每个数字都来自引擎的原子计数器：`mirrorFrames / keyframes / width×height / latency / gap / drops`；「解码帧率」来自预览自己的 paint 计数，二者分开，避免把"网络到帧率"和"画面刷新率"混成一个数。

**身份与自发现**：接收端广播后，发送端自己的 mDNS 浏览器会立刻看到它——而且是两条（airplay 与 raop，后者显示为模型名 `AppleTV3,2`）。因此 `get_devices` 同时按**服务名**和**地址+端口**过滤自己，实测列表从 6 条回到 4 条，且不再出现本机。

## 3. 文件传送链路

```
手机摄像头 → ② 扫码打开 http://<lan-ip>:7878（axum 静态页，assets/snapdrop）
   │
   ├─ ① 页面连 /server/webrtc：桌面以 rtcSupported:false 出现在 peer 列表
   │    选中桌面 → header / 二进制分片 / partition / partition-received 中继
   │    → 每片直接落盘 → 收齐后发 transfer-complete
   │
   └─ ③ 任意客户端 POST /upload（multipart，流式写盘，16 GB 上限）
                                    │
                                    ▼
                    保存目录（默认 %USERPROFILE%\Downloads\AirCast Studio）
                                    │  transfer-file 事件 + Transfer::record
                                    ▼
                     文件页：「本次收到的文件」实时插入（名称/大小/时间/路径）
```

QR 由 `qrcode` 生成 **SVG data URL**（不再依赖 image/PNG 编码器），端口默认 7878，设备名与保存目录持久化在应用的配置目录 `transfer.json`。停止服务走 axum 的 graceful shutdown，端口立刻可再次绑定。

## 4. 实测（2026-11-03，本机）

| 验证项 | 操作 | 结果 |
|---|---|---|
| 接收端启动 | `receiver_start` | `192.168.0.27:5000`，广播名 `AirCast Studio`，服务实例 `4E4F4CC502C0@AirCast Studio` |
| mDNS 可见 | 观察发送端发现日志 | `Device found: AirCast Studio._airplay._tcp.local. at 192.168.0.27:5000`，同时出现 raop 条目 |
| 不自列 | `get_devices` | 开启接收后列表仍为 4 条，本机两项被过滤（`selfListed=false`） |
| 真实投屏 | 用本应用作为发送端投到本机接收端 | `connected=true, paired=true, fairplay=true, mirroring=true`，`keyframes=1, 1920×1080, latency≈6–8 ms`，发送端 12–14 fps |
| 画面解码 | 接收页 canvas 采样 | `1920×1080`，4004 个采样点中 2589 点亮、峰值 255（截图 `docs/shots/ui-receiver.jpg`） |
| 传输中计时 | 会话头 | 由连接时刻起跳（引擎的 `seconds` 只统计音频帧，镜像会话会恒为 00:00，已改为 UI 时钟） |
| 传送页 | `GET /` | `200 text/html 12338 b` |
| 文件上传 | `POST /upload`（multipart） | `成功保存 1 个文件`，落盘 `Downloads\AirCast Studio\transfer-probe-2.txt`，界面列表即时出现 |
| QR | `transfer_start` | 返回 `data:image/svg+xml;base64,…`，页面正常渲染（截图 `docs/shots/ui-files.jpg`） |

## 5. 已知边界

1. **镜像音频不播**：AirPlay 2 镜像的音频是 AAC-ELD，接收引擎只统计不解码；RAOP（扬声器）通道的 L16 会真实播放。发送端同理。
2. **WebRTC 中继路径未做端到端自动化**：手机浏览器 ↔ 本机 `/server/webrtc` 的中继逻辑与 meeting 版同一份代码（那边有 HTTP/WS 测试），本轮只验证了 `GET /` 与 `POST /upload`；真机扫码传文件仍需一次人工复跑。
3. **同一台机器只能有一个接收端占用 5000**：启动时若端口被占用会回退到系统分配的端口，界面显示实际端口，但此时旧设备书签会失效。
4. **接收端身份不持久**：每次启动生成新的 Ed25519 身份，发送端会重新走 pair-verify（AirPlay 1 的 pairing 本来就是会话级，不影响使用）。
5. **文件传送是明文 HTTP**：仅在局域网使用；不做鉴权，和 SnapDrop 的定位一致。

## 6. 应用互为客户端（两台电脑互传）

参考 meeting 浏览器扩展的发现思路，但换成更适合桌面端的做法：**mDNS 广播 + 直接 HTTP 上传**，不再做网段扫描。

```
实例 A 开启传送                             实例 B 开启传送
  │ ① mdns-sd 注册 _aircast._tcp             │ 同样注册
  │    TXT: id=<uuid> / name / v=1           │
  │ ② 浏览 _aircast._tcp → ServiceResolved   │ 浏览到 A
  │    选地址：优先与本机同 /16 的 IPv4        │   （避开 Hyper-V/VPN 虚拟网卡与 IPv6 链路本地）
  ▼                                          ▼
「文件」页 → 发送文件…  →  ③ POST /upload（15 分钟前那条 multipart 门）→ 落盘 + transfer-file 事件
```

- **身份**：每条广播带 `id`（每次启动的 UUID），UI 用它去重、排序与过滤自己；显示名可以两台都叫「AirCast Studio」，id 不会重复。
- **为什么不复用 SnapDrop 的 peer 列表**：那是浏览器页面之间的中继协议，要求两边都跑那个页面；桌面端之间直接 POST 更短，且复用同一落盘路径与同一个事件，接收端无论来自手机还是另一台电脑，界面表现一致。
- **客户端实现**：`transfer/client.rs` 用 `tokio::net::TcpStream` 手写一次流式 multipart POST（256 KB 分块），不引入 HTTP 客户端依赖；只解析状态行，200 才算送达。
- **失败处理**：对端不在列表 → 「这台设备已经不在列表里了」；连接失败/非 200 会带回原始状态码；广播失败不影响本机作为服务端使用（只记日志）。

**实测（同一台机器跑两个实例，7878 ↔ 7879）**：

| 验证项 | 结果 |
|---|---|
| 双向发现 | A 看到 `192.168.0.27:7879`，B 看到 `192.168.0.27:7878`，各 1 台 |
| 地址选择（修复前） | 曾选中 `fe80::…` 与 `172.19.224.1`（Hyper-V），连接会打空；改为优先同 /16 后回到 192.168.0.27 |
| 发送 2 MB 二进制 | A → B，回执「成功保存 1 个文件」 |
| 完整性 | 源与目标 SHA-256 一致 `f24008b9…8b842`（2,000,000 字节） |
| 接收端列表 | B 的「本次收到的文件」出现 `p2p-probe.bin / 2000000 B`，`peers=1` |
| 界面 | 「发送到另一台 AirCast Studio · 1 台在线」，行内「发送文件…」（截图 `docs/shots/ui-files-p2p.jpg`） |

边界：两台都开启传送才会互相出现（服务随开关注册/注销）；同一台机器多实例需要不同端口（测试用 7878/7879）；跨 VLAN 时 mDNS 不通，仍可用「按地址」思路——把对端 `http://ip:端口/upload` 交给任意 HTTP 客户端。

## 7. 投屏窗口独立全屏

投屏不是一个嵌在主界面里的预览框。第一帧到达时，应用新开一个**独立的投屏窗口**（label `receive-stage`），在选定的显示器上无边框全屏并置顶；主窗口保持原有大小，可以在另一块屏上继续操作。

- 位置：接收页「投屏窗口放在」下拉列出全部显示器，默认选非主屏那块（副屏或虚拟扩展屏）。
- 窗口：`WebviewWindowBuilder` + `set_fullscreen_on_monitor(该屏中心点)`，与批注层同一套贴屏做法，避免 DPI 缩放下逻辑像素与物理像素错位。
- 解码：投屏窗口自己通过 `receiver_preview` 挂上帧通道（FrameHub 同一时刻只服务一个预览）；主窗口在投屏窗口打开期间显示「画面在投屏窗口中」，不重复解码。
- 退出：窗口内 Esc 或「关闭」；接收页可随时「打开投屏窗口」把它叫回来。关闭投屏窗口不结束接收。

实测（本机两块显示：`.DISPLAY1` 主屏、`.DISPLAY13` 虚拟扩展屏，源自投 1920×1080）：会话中 `mirroring=true`、`stageOpen=true`、投屏窗口 `isFullscreen=true` 且落在 monitor 1（DISPLAY13），而**主窗口 `isFullscreen=false`**；接收页显示占位与「收起 / 打开投屏窗口」。

已知干扰：验收期间另一个并行会话同时在这台机器上驱动同一实例（停止会话、按 Esc），会把这个窗口关掉；窗口的开/关与接收状态无关，重新打开即可。

### 7.1 沿用 meeting 的全屏机制

+ 进入全屏前  记住最大化状态、位置与客户区尺寸，退出时还原（tao 退出全屏不会恢复原矩形，会停在覆盖整屏的尺寸上）；
+ 全屏期间把窗口提到置顶层，压住不让位的任务栏；退出时先清置顶；
+ 被系统快捷键踢出全屏时，窗口事件里检测到「不全屏」就自动掉出置顶层；
+ 舞台窗口初始尺寸改为 1280×720，所以 F11 退出全屏后是一个可用的普通窗口，而不是 1×1；
+ F11 切换全屏（与主窗口同一习惯），Esc 仍只关窗口。

实测（自发自收）： → 切  后窗口恢复为 1280×720 → 再切回 。
