# macOS 构建记录（2026-12-24）

把 AirCast Studio 1.1.1 从 Windows-only 源码移植到 macOS（Apple Silicon），并在 GitHub Actions 的 `macos-26`（arm64）上产出 `.app` 与 `.dmg`。本文件记录**已验证**与**未验证**的边界；没有真机跑过的项一律 NOT-RUN，不用构建成功代替运行成功。

- 代码提交：`46afeab`（仓库 `thinkbugs/AirCast-Studio`，另有 `aee1a3b` 移植主体、`01ca63f` 文档与 sink 修复）
- 工作流：`.github/workflows/macos.yml`，run `51486088924`，`runs-on: macos-26`，`uname -m = arm64`
- 产物：`AirCast.Studio_1.1.1_aarch64.dmg`（30,492,138 B，SHA-256 `adb9dd4952e4e908dc1f19035460359720487621862650fb77a901890c095954`）与 `AirCast-Studio-1.1.1-macos-arm64.zip`（30,371,848 B，SHA-256 `2681a5f4617c3bfb35bd0f8f8069727f66e69819796708b1db00f8cacc2905bf`），均挂在 release `1.1.1` 下。

## 移植内容

| 模块 | 改动 | 验证 |
| --- | --- | --- |
| 接收端加密 `receiver/airplay/crypto.rs` | Windows CNG → RustCrypto（`rsa` OAEP-SHA1 / PKCS#1 v1.5、`aes` CBC/CTR、`sha1`），公开 API 不变 | ✅ Windows `cargo test --lib receiver::airplay::crypto` 12/12 通过（OpenSSL/Node 向量） |
| 配对随机数 `pairing.rs` | `BCryptGenRandom` → `rand::rngs::OsRng` | ✅ 编译 + 上述向量覆盖 AesCtr 续流 |
| 接收端模块门禁 `receiver/airplay/mod.rs` | 去掉整组 `#[cfg(windows)]` | ✅ macOS 目标 `cargo check` 通过 |
| 接收端音频 sink `session.rs` | 非 Windows 不再拒绝 RECORD，改为丢弃音频样本（`NullSink`），画面继续 | ✅ 编译；❌ 真机未跑 |
| 屏幕采集 `capture/screen_mac.rs` | 随包 ffmpeg 的 AVFoundation 屏幕输入（`Capture screen N`），读线程 latest-frame 槽，首帧探活；`monitors_mac.rs` 解析设备表与分辨率 | ✅ 编译；⚠️ 未在真机验证采集/权限 |
| 编码 `capture/encoder.rs` | 探测并优先 `h264_videotoolbox`，否则 `libx264`；去掉 Windows-only `CommandExt` | ✅ macOS 包内 ffmpeg 已断言含 `h264_videotoolbox`/`libx264` |
| 系统音频 `capture/audio_mac.rs` | 不可用，明确报错（不伪装成系统音频） | ✅ 编译；能力缺口 |
| DLNA 接收播放 `receiver/player_mac.rs` | 保留 `Transport`/`PlaybackState`；macOS 改用系统 `AVPlayer` + `AVPlayerView`（`objc2` 绑定），支持播放/暂停/停止/精确 seek/音量/静音，窗口按所选显示器铺满；协议信息按平台裁剪 | ✅ 真机 MP4 解码出画 + 完整控制流程通过（见第 8 节） |
| 虚拟扩展屏 `virtual_display_mac.rs` | `status()` 返回 `deviceStatus: "unsupported"`，写操作拒绝；前端隐藏安装入口 | ✅ 编译 + 前端 `tsc` |
| FairPlay helper `airplay/fpsap.rs` | 助手文件名按平台（`.exe` / 无后缀），候选路径加 `Contents/Resources/fpsap`；CI 用 Go 源码（`DiznyP/AirSpan/tools/fpsap-helper`）构建 darwin 二进制 | ✅ CI 构建出 2.9 MB `fairplay-helper` 并入包 |
| 更新器 `update.rs` | `install()` 非 Windows 返回“请手动下载 DMG”；安装包选择仍只挑 `.exe` | ✅ 编译 |
| 打包 | `tauri.macos.conf.json`：`app`+`dmg`、`externalBin: external/ffmpeg`、`signingIdentity: "-"`、`minimumSystemVersion 13.3`；`Info.plist` 本地网络/麦克风用途；原 Windows ffmpeg 资源移入 `tauri.windows.conf.json` | ✅ CI 产物结构检查 |
| CI | `macos-26` arm64、静态 ffmpeg（`ffmpeg-static b6.1.1` darwin-arm64）、`setup-go`、`.app` 用 `ditto` 打包 zip | ✅ run 成功 |

## 构建产物校验（CI 与本地分别核对）

- `AirCast Studio.app/Contents/MacOS/{aerosend, ffmpeg}`：aerosend 23.4 MB，ffmpeg 45.3 MB（静态，arm64）。
- `Contents/Resources/{assets/snapdrop, fpsap/{fairplay-helper, NOTICE.txt, LICENSE.LGPL-3.0}, icon.icns}`。
- `Info.plist` 含 `NSLocalNetworkUsageDescription` / `NSMicrophoneUsageDescription` / `NSBonjourServices`。
- `codesign -dv`：`Signature=adhoc`、`flags=0x10002(adhoc,runtime)`、`Format=app bundle with Mach-O thin (arm64)`。
- `hdiutil imageinfo`：UDIF read-only compressed。
- 下载 artifact 后本地复算 SHA-256 与 CI 一致；zip 内含 `_CodeSignature/`、可执行权限保留。

## 未在真机验证（NOT-RUN）

以下项目需要一台 Apple Silicon Mac 手动确认，本次未执行，不标记 PASS：

| 项 | 状态 | 说明 |
| --- | --- | --- |
| 应用首次启动、窗口/托盘/自定义标题栏 | NOT-RUN | 无 macOS 运行环境 |
| Gatekeeper 拦截与右键打开 / `xattr` 解除隔离 | NOT-RUN | 仅写入说明 |
| 本地网络权限弹窗（mDNS/SSDP 发现） | NOT-RUN | Info.plist 已声明 |
| 屏幕录制权限要点 + ffmpeg avfoundation 首帧/尺寸解析 | NOT-RUN | 代码按 ffmpeg stderr 格式与测试向量编写；真实 `AVFoundation` 设备列表文案若不同需修正 `monitors_mac.rs` 的 `parse_stream_size` 解析 |
| VideoToolbox 编码 + AirPlay 2 镜像到真实接收端 | NOT-RUN | FairPlay helper 已入包但未做握手实测 |
| 接收端：AirPlay 画面预览（WebCodecs）、DLNA 投送、文件传送 | NOT-RUN | 引擎编译通过、加密向量通过；前端画面未在 WKWebView 实测 |
| 自动更新（macOS 仅检查更新 + 打开发布页） | NOT-RUN | 安装路径明确拒绝并提示手动下载 DMG |

## 已知能力缺口（macOS 首发）

- 系统音频回环（WASAPI loopback 的等价物）未实现：AirPlay 镜像只投画面，RAOP 音频投送会报错。
- 接收端本地音频输出只接了 Windows waveOut：接收画面可看、音频样本被丢弃（不中断会话）。
- 虚拟扩展屏驱动为 Windows 专属。
- 更新需手动下载 DMG。

## 构建环境注意

- GitHub 托管 macOS arm64 池在 2026-12-24 曾容量紧张：`macos-14`/`macos-15` 的作业排队 15 分钟未分配 runner 后被取消（annotation: “The job was not acquired by Runner of type hosted”），换 `macos-26` 后立即分配。工作流已固定在 `macos-26` 并断言 `uname -m = arm64`。
- `macos-26` 镜像没有预装 Go，构建 FairPlay helper 前必须 `actions/setup-go@v5`。
- 发布时未新建 release：DMG/zip 追加到已有的 `1.1.1`，避免把 Windows 更新器读取的 `releases/latest` 指向一个没有 `latest.json`/安装包的新发布。

## 第二轮（2026-12-24 晚）：圆角窗口、AirPlay 接收修复、macOS 虚拟扩展屏

真机反馈带来三项修改，另把工作流改为可按 runner 标签派发并自动适配 arm64/x64。

| 项 | 改动 | 验证 |
| --- | --- | --- |
| 主窗口圆角 | `app.windows` 在 macOS 覆盖为 `decorations: true` + `titleBarStyle: "Overlay"` + `hiddenTitle: true`，圆角/阴影/红绿灯由系统渲染；前端加 `platform-mac` 类隐藏 Windows 三键并给红绿灯留 88px | ✅ 配置经本地 `cargo check` 解析、CI 构建成功；⚠️ 真机外观待用户确认 |
| AirPlay 接收 `i/o error` | 根因不是 5000 端口（`bind` 已有随机端口回退），而是 macOS 5353 需 `SO_REUSEPORT` 才能与系统 mDNSResponder 共享：`discovery.rs` 在 unix 加 `set_reuse_port`；组播 join 失败回退默认接口；socket 失败细节带入 UI 提示 | ✅ Windows/macOS 编译通过；⚠️ 真机接收启动 NOT-RUN（见下） |
| macOS 虚拟扩展屏（方案 A） | `virtual_display_mac.rs` 用 `objc2` 调私有 `CGVirtualDisplay*`：descriptor → `initWithDescriptor:` → 解除镜像（`CGDisplayMirrorsDisplay` 读回，非镜像态容错）→ 1× 模式（`hiDPI=0`，帧缓冲=所选分辨率）→ 持有对象保活、释放即移除。`dispatch_get_main_queue` 是宏：`dlsym` 查 `_dispatch_main_q`（RTLD_DEFAULT → dlopen libdispatch/libSystem）。创建前后 diff ffmpeg 屏幕列表得到 `Capture screen N`，包装为 `CaptureSource{virtual_display:true}`；改分辨率会重建显示器；Settings 显示「内置（CoreGraphics 虚拟显示器）」并隐藏安装/卸载 | ✅ 编译链接通过；✅ CI 冒烟：虚拟屏对象创建成功（displayID=2）、`applySettings` 1920×1080 成功；⚠️ 枚举/采集 NOT-RUN（见下） |
| 工作流 | `workflow_dispatch` 增加 `runner` 输入、并发组按 runner 隔离、按 `uname -m` 自动选择 `aarch64-apple-darwin`/`x86_64-apple-darwin`、ffmpeg 资产与 Go 架构 | ✅ 多次构建成功（`macos-26`、`macos-15`、`macos-15-intel` 入池情况见注意事项） |

最终构建：run `51531918145`（`macos-15`, arm64, commit `91e9c34`），
DMG `AirCast.Studio_1.1.1_aarch64.dmg` 30,736,540 B，SHA-256 `5da44a15b7f4b7fa2c29f3ed69527d46fcfcf0158b731b19b9dd1df26225a4b9`；
zip `AirCast-Studio-1.1.1-macos-arm64.zip` 30,619,369 B，SHA-256 `c4bd16c46cc378e8102f7ea52269e45a07f484c62989026c456300688b3968ff`。均挂在 release `1.1.1`。

### 冒烟（`examples/vd_smoke.rs`）在 CI runner 上的结果

```
vd_smoke: before Ok((false, None))
vd_smoke: enable FAILED: 虚拟显示器已创建，但随包 ffmpeg 的屏幕列表里没有出现新屏
  （displayID=2 pixels=1920x1080 cg_active=[1] cg_online=[1] ffmpeg=[error: AVFoundation 没有列出任何屏幕（ffmpeg 输出：Input/output error …）] before=[]）
```

可确认的部分：Runner 的 WindowServer 接受并创建了 `CGVirtualDisplay`（displayID=2），`applySettings` 生效（`CGDisplayPixelsWide/High` = 1920×1080），解除镜像步骤通过（容错分支）。

Runner 环境限制导致无法在 CI 完成的部分：
- 虚拟屏不在 `CGGetOnlineDisplayList`（`cg_online=[1]`）——runner 为非交互会话，WindowServer 未把虚拟屏挂入桌面。
- `vd_smoke` 子进程再启动 `ffmpeg -f avfoundation -list_devices` 报 `Input/output error` 且只列出音频设备；**同一步里 shell 直接跑同一个 ffmpeg 能列出 `[0] Capture screen 0`**（TCC/会话归属差异）。探测参数已与 shell 成功调用对齐（去掉 `-nostdin` 与显式 loglevel），runner 上仍如此。

因此以下项目仍为 **NOT-RUN**，必须在真机确认：
| 项 | 状态 |
| --- | --- |
| 圆角/红绿灯/阴影、标题栏拖拽与双击缩放 | NOT-RUN（真机待确认） |
| AirPlay 接收启动（5353 `SO_REUSEPORT` 是否生效）、mDNS 发现、镜像预览 | NOT-RUN |
| 设置 → 扩展屏：启用后虚拟屏挂入桌面、被「投屏」页列为 AirCast Studio 扩展屏、ffmpeg 能枚举并采集它、切换分辨率重建、停用/退出后消失 | NOT-RUN |
| 若真机 ffmpeg AVFoundation 不枚举虚拟屏：回退方案是按 `CGDirectDisplayID` 用 ScreenCaptureKit/CGDisplayStream 采集（未实现） | 风险项 |

### 构建环境注意（补充）

- 托管 arm64 池容量呈阵发：同一标签可能在数分钟内秒分配，也可能排队 15 分钟被取消（`runner_id=0`，annotation “The job was not acquired by Runner of type hosted”）。`macos-15` 与 `macos-26` 都各有秒分配和被饿死的时候；工作流支持 `gh workflow run macos.yml -f runner=macos-15-intel` 等换成 x64 池（产物名带 `x64`）。
- Tauri 链接带 `-nodefaultlibs`：`-ldispatch` 在该 SDK 不存在，`dispatch_get_main_queue` 是宏（`&_dispatch_main_q`），必须运行时 dlsym 数据符号。
- CI 冒烟步骤 `continue-on-error: true`：`grep VD_SMOKE_OK` 失败不会让 job 变红，结果看 job 日志第 14 步与 artifact 里的 `vd_smoke.log`。

## 第三轮（2026-12-24 深夜）：真机 `AVFoundation 没有列出任何屏幕` 修复

真机报错：`AVFoundation 没有列出任何屏幕（ffmpeg 输出：Input/output error | [0] MacBook Pro麦克风 | AVFoundation audio devices:）`。
原因：`ffmpeg -f avfoundation -list_devices` 先调 `AVCaptureDevice devicesWithMediaType:` 枚举视频设备；App（ad-hoc 签名、无摄像头 TCC）里被拒绝，导致整个列表失败、视频段缺失。而 ffmpeg 源码确认：屏幕设备来自 `CGGetActiveDisplayList`，`Capture screen N` 的 N 就是该表下标，字符串输入 `Capture screen N:none` 不依赖摄像头枚举。

改动：
- `capture/monitors_mac.rs` 重写：显示器/分辨率/原点全部用 CoreGraphics（`CGGetActiveDisplayList`/`CGDisplayPixelsWide/High`/`CGDisplayBounds`/`CGMainDisplayID`），不再为枚举启动 ffmpeg；`screen:{index}` 与 ffmpeg `Capture screen N` 同源。
- `capture/screen_mac.rs`：采集输入改为 `-i "Capture screen N:none"`；采集进程退出错误附「屏幕录制/相机」授权提示。
- `virtual_display_mac.rs`：虚拟屏按 `CGDirectDisplayID` 在活动列表中的位置直接映射为 `Capture screen N`，不再 diff ffmpeg 列表；等待/清理都查 CG 活动列表。
- `Info.plist`：新增 `NSCameraUsageDescription`（ffmpeg 内部仍会触达 `AVCaptureDevice` 枚举；缺 key 会被 TCC 终止/拦截）。

CI（run `51551058714`，`macos-26` arm64，commit `3c00d21`）：
- ✅ 编译 / 打包 / 校验 / 上传成功；DMG `AirCast.Studio_1.1.1_aarch64.dmg` 30,364,972 B SHA-256 `3de424305fc80a67dca9341f9099b550b47e4b5d7e5adf21bd03f55c2604ce6a`；zip `AirCast-Studio-1.1.1-macos-arm64.zip` 30,250,216 B SHA-256 `ff38ffc4c277ef30bcd5f814fc33d3d142318955bcab6fd6569fd1a32694edbd`（已更新 release `1.1.1`）。
- ✅ 冒烟：虚拟屏创建成功（displayID=2，1920×1080）；新 CG 枚举可用（`ffmpeg screens: [(0, "Capture screen 0")]`）。
- ⚠️ runner 非 GUI 会话仍未把虚拟屏挂入 `CGGetActiveDisplayList`（`cg_active=[1] cg_online=[1]`），因此「虚拟屏进入活动列表 → 投屏页可选 → ffmpeg 采集首帧」仍为真机 NOT-RUN。
- 另：`macos-15-intel` x64 构建（run `51548600551`）也成功，产物 `AirCast-Studio-macos-x64` 留在该 run 的 artifact，不上 release。

真机待确认：① 显示器/采集源列表正常显示、无 AVFoundation 报错；② 投屏能出画面（首次会要求屏幕录制与摄像头权限）；③ 设置 → 扩展屏启用后，屏幕出现在系统显示器列表与「投屏」页，选它可投、可切分辨率、停用/退出消失。

## 第四轮（2026-12-24 深夜）：虚拟屏真正挂载成功

真机反馈：创建成功但未进入活动显示器列表（`displayID=6 pixels=1920x1080 cg_active=[1] cg_online=[1]`）。
对照 open-source 可用实现（trycua `DisplayHelper.swift`、opendisplay、DeskPad）找到三处缺失，全部补齐：
1. **描述符 `sizeInMillimeters` 与 sRGB 色域**：零物理尺寸会让 WindowServer 拒绝挂载；按 110 dpi 计算毫米尺寸并设 whitePoint / RGB primaries。
2. **applySettings 后等待 ~1.5s** 让 WindowServer 发布显示器。
3. **一次成功的显示配置事务**：`CGBeginDisplayConfiguration` → `CGConfigureDisplayMirrorOfDisplay(id, 0)` + `CGConfigureDisplayOrigin(id, 主屏宽, 0)` → `CGCompleteDisplayConfiguration(.forSession)` → 等 1s。之前把事务失败当“已非镜像”容错吞掉了，实际必须成功配置才会进活动列表；现在回读 CGError 码并在失败信息里输出。

CI（run `51553434397`，`macos-26` arm64，commit `641ecb7`）——**冒烟通过**：

```
vd_smoke: enabled display=Some((1920, 1080)) source=Some("screen:1")
vd_smoke: cg_active=[1, 2] cg_online=[1, 2]
vd_smoke: source id=screen:0 label=主屏幕 1920x1080 virtual=false
vd_smoke: source id=screen:1 label=AirCast Studio 扩展屏 1920x1080 virtual=true
vd_smoke: disabled enabled=false after
VD_SMOKE_OK
```

即：虚拟屏创建 → 挂入 `CGGetActiveDisplayList`（`[1, 2]`）→ 被枚举为 `screen:1 / AirCast Studio 扩展屏 / 1920×1080 / virtual=true` → 释放后移除（`enabled=false`）。产物：DMG `AirCast.Studio_1.1.1_aarch64.dmg` 30,361,925 B SHA-256 `0b4275366e2bc2ef08db0ab0e2742ce6d3b75fdeb481749e362871bf5c0a166a`；zip `AirCast-Studio-1.1.1-macos-arm64.zip` 30,246,422 B SHA-256 `349d4a13c7ebd1b25982905fdc341de5ad3edc8bf43d4d0e7f764bd592000ebf`（已更新 release `1.1.1`）。

仍未在真机验证（NOT-RUN）：扩展屏上投屏画面采集（ffmpeg `Capture screen 1:none` 首帧）、切换分辨率重建、圆角外观、AirPlay 接收 `SO_REUSEPORT` 修复——待用户真机确认。

## 第五轮（2026-12-24 深夜）：真机事务全 0 成功但仍不挂载 → 显式选中显示模式

真机反馈（build `641ecb7`）：`displayID=8 pixels=1920x1080 cg_active=[1] cg_online=[1] cfg[begin=0 mirror=0 origin=0 complete=0 mirrors=0 main=1 main_width=1728]`。事务全部成功，但显示器仍未加入在线列表。
对照 opendisplay：虚拟屏 `applySettings` 后还要在配置事务里**显式选中它的 CGDisplayMode**（`CGConfigureDisplayWithDisplayMode`），否则新屏可能停在未选模式状态、WindowServer 不把它挂进桌面（CI runner 上只设 origin 恰好能挂，真机 Retina MacBook 不行）。

改动（commit `8bc48f8`）：
- `configure_extended`：从 `CGDisplayCopyAllDisplayModes` 里挑选逻辑尺寸与像素尺寸都匹配的分辨率模式（精确匹配 → 按像素匹配 → 按逻辑匹配回退），在同一事务里执行 `CGConfigureDisplayMirrorOfDisplay(id, 0)` + `CGConfigureDisplayWithDisplayMode(id, mode)` + `CGConfigureDisplayOrigin(id, 主屏宽, 0)` + `CGCompleteDisplayConfiguration(.forSession)`；失败信息附各 CGError 与模式列表。
- 描述符 `name` 改为 ASCII `AirCast Studio Display`（UI 标签仍是「AirCast Studio 扩展屏」）。

CI（run `51557284735`，`macos-26` arm64）冒烟仍通过：`enabled display=Some((1920,1080)) source=Some("screen:1")`、`cg_active=[1,2] cg_online=[1,2]`、`screen:1 AirCast Studio 扩展屏 virtual=true`、`disabled enabled=false after`、`VD_SMOKE_OK`。
产物已更新 release `1.1.1`：DMG 30,365,576 B SHA-256 `3e1966a1753eddcf3a53f6ee36706cffa19b751cc35c2b068faba5c10d6004a5`；zip 30,249,965 B SHA-256 `3c848c85ff29ac052700c307bb3b893e7878714dd20c4a0291055d40c8f9c03d`。

真机待确认：启用扩展屏是否挂载成功、选它投屏出画面、切换分辨率、停用消失。

## 第六轮（2026-12-24 晚）：真机（Apple Silicon / macOS 27.3）验证与修复

把构建交给一台真实 Apple Silicon Mac（M1 Max，主屏 Retina 3456×2234，逻辑 1728×1117）后，本地复现并修复了以下问题。

### 1. 虚拟扩展屏创建成功但不进入活动显示器列表

真机复现（`8bc48f8`）：`displayID=16 pixels=1920x1080 cg_active=[1] cg_online=[1] cfg[begin=0 mirror=0 mode=0 origin=0 complete=0 mirrors=0 modes=[...1920x1080/1920x1080...]]`，事务全 0 且模式已选中，新屏始终不在在线列表。
对照 OpenDisplay 的实现与探针验证，根因是 **macOS 按 vendor/product/serial 记住显示器身份及其保存的显示配置**：旧版本使用的身份 `vendor=0x0A1C product=0x0001 serial=0x0001` 在本机被保存为敌意状态（`/Library/Preferences/com.apple.windowserver.displays.plist` 中留有对应虚拟屏的离线/失败记录），之后用同一身份创建虽然返回 displayID、分辨率模式也正确，但 WindowServer 永不把它挂进在线/活动列表；换新身份后创建后 0.05s 即 active=1/online=1。

改动（`virtual_display_mac.rs`）：
- 起始身份改为 `vendor=0x4143 product=0x5354 serial=0x0001`，避开旧版本可能已污染的身份。
- 失败时自动回退：每次尝试 product+1、serial+1（同时变化，覆盖按 product 或 serial 记忆的版本），最多 4 个身份；失败身份释放后重试，最终错误里保留各身份的诊断。
- 兼容旧逻辑：仍做 1.5s 等待 + 显示配置事务（解除镜像 / 选模式 / 摆到主屏右侧）、1× 模式；等待活动列表改为 3s。

### 2. ffmpeg 屏幕采集缺少输入像素格式（真机必现）

`screen_mac.rs` 原来只传 `-f avfoundation -i "Capture screen N:none"`，AVFoundation 默认选 `yuv420p`，真机报
`Selected pixel format (yuv420p) is not supported by the input device. Supported pixel formats: uyvy422 yuyv422 nv12 0rgb bgr0`。
补 `-pixel_format bgr0` 后采集正常；实测虚拟屏 1920×1080 与主屏 3456×2234 均可输出完整帧。

### 3. Retina 主屏采集尺寸错位

`monitors_mac.rs` 的 `pixels()` 之前用 `CGDisplayPixelsWide/High`，在 Retina 上返回逻辑点 1728×1117，而 ffmpeg 实际送出物理像素 3456×2234（2 帧 = 61,765,632 B），读取线程按错误帧长切分会直接花屏/卡死。
改为读当前 `CGDisplayMode` 的 `CGDisplayModeGetPixelWidth/Height`（失败再回退 `CGDisplayPixelsWide/High`）；`CGDisplayBounds` 仍用逻辑坐标做摆位。修复后 `list_capture_sources` 主屏返回 3456×2234，与采集帧一致。

### 4. 编码能力 UI 补上 VideoToolbox

macOS 上「自动」实际使用 `h264_videotoolbox`，但 `EncoderStatus` 没有暴露该字段，状态栏错误显示「x264 软件编码」。`get_encoder_status` 新增 `videotoolbox`，状态栏与设置页（编码器下拉、编码能力列表）相应展示；真机状态栏显示「VideoToolbox 可用」。

### 真机验证结果（本机 Apple Silicon，macOS 27.3）

- `vd_smoke`：`enabled display=Some((1920,1080)) source=Some("screen:1")`、`cg_active=[1, virtual]`、`主屏幕 3456x2234`、`AirCast Studio 扩展屏 1920x1080 virtual=true`、`disabled enabled=false after`、`VD_SMOKE_OK`。
- 端到端（Rust `ScreenCapture`）：主屏采集 3456×2234 帧非全黑；虚拟屏 1920×1080 采集成功；切到 1280×720 后重建并采集成功；停用后活动列表恢复为主屏。
- 编码：ffmpeg 采集主屏 → `h264_videotoolbox` 编码 30 帧成功（3456×2234 yuv420p H.264）。
- 完整 `npm run build` + `tauri build --target aarch64-apple-darwin` 成功生成 `.app` 与 DMG，ad-hoc 签名通过；SDK 自身启动、圆角窗口、状态栏「VideoToolbox 可用」、投屏页显示「AirCast Studio 扩展屏」正常。
- 仍未真机验证（NOT-RUN）：真实 AirPlay 接收端投屏全链路（握手/首帧）、AirPlay 接收端启动与画面预览、DLNA/文件传送、外部显示器的采集权限弹窗。

### 5. 投屏到 macOS 接收端（iMacX）0 fps / 无画面：VideoToolbox 起播延迟撞上 6 帧积压上限

真机反馈「正在投屏到 imax，但没有画面」：界面显示正在镜像 `iMacX 192.168.0.103:7000`，但帧率 0.0 fps、已发送 0.0 MB、已采集帧停在 6、丢帧持续增长。
现场与调试探针确认：
- 握手成功、`iMacX` 正常进入镜像会话；采集 ffmpeg 正常输出 3456×2234 帧；编码器命令为 `h264_videotoolbox`。
- `h264_videotoolbox` 硬件编码器在启动时会先缓冲约 7 帧才输出第一个 access unit；而 `pipeline::run_capture_loop` 的 `MAX_BACKLOG_FRAMES = 6` 在已喂 6 帧、尚未收到任何输出时就把后续帧全部丢弃，导致编码器永远等不到第 7 帧、不输出任何数据，形成死锁（`frames_captured=6, frames_dropped` 持续增长, `access_units_sent=0`）。

改动：
- `capture/encoder.rs` 增加 `VideoEncoder::backlog_limit()`：`h264_videotoolbox` 返回 30 帧，其余编码器保持 6 帧（`MAX_BACKLOG_FRAMES`）。
- `stream/pipeline.rs` 的积压门限改用 `encoder.backlog_limit()`。

真机端到端验证（debug 探针，真实屏幕 3456×2234 → iMacX）：
- 修复前：6 帧后停摆，`sent=0`，丢帧持续增长。
- 修复后：30fps 稳定输出，约 8 秒会话 `captured=212, sent=205, dropped=0, stalled=0`，码率约 4.1 Mbps，TEARDOWN 被接收端 200 确认。

注意：macOS 会按代码签名/应用哈希归属「屏幕录制」授权；每次重新 ad-hoc 签名构建后的 `.app` 首次投屏会再次弹出系统授权提示，需在「系统设置 → 隐私与安全性 → 屏幕录制」允许 AirCast Studio（并重启应用）后，采集才能出帧。

### 6. iMacX 黑屏 → 有画面但画面冻结：接收端显示器能力未解析 + ffmpeg 重复第一帧

真机反馈「投屏到 iMacX 没画面」/「有画面但不动」，按变量对照定位出两处：

**黑屏：没有按接收端声明的显示器能力裁剪分辨率。**
Windows 验证机屏幕为 1920×1080，macOS 主屏为 Retina 3456×2234。iMacX 的显示器能力不在未认证 `/info` 里，而在 control SETUP 回复的 `info.displays`（以及会话内加密 `/info`）中，实测返回 `3840×2160 @ 60fps`。原代码只读了 mDNS `/info`（iMacX 没有 `displays`），因此按本机原生 3456×2234 推流，iMacX 黑屏；把输出等比限制在声明范围内（3340×2160）后 iMacX 出现画面。

改动：
- `handshake.rs`：`read_display` 改为 `pub(crate)`，宽度/高度兼容 `widthPixelsMax` / `widthPixels` / `width`（高度同理）；AP2 分支把 session 解析到的 display 传给 `MirrorSession`。
- `ap2.rs`：从 control SETUP 回复的 `info`（失败时回退到会话内 `GET /info`）解析 `displays`，日志输出 `receiver display: WxH at up to Nfps (from the session)`。
- `stream/mirror.rs`：收到接收端能力后按源宽高比等比缩小（不再单轴裁剪），并限制 fps 不超过声明值，再按偶数对齐。

**冻结：ffmpeg AVFoundation 屏幕采集的 rawvideo 输出默认 vsync 重复第一帧。**
输入帧实际在变化（同一命令加 `-vf showinfo`，10 帧 checksum 各不相同），但默认输出到 rawvideo/PNG 时 5 帧哈希完全相同——同一进程内只有第一帧被反复送出。本机验证：
- `-f ps_mode`/`-vsync` 未禁用的旧命令：5 帧 SHA-256 全相同（唯一帧数 1）。
- 加 `-fps_mode passthrough`（输出侧）后：5 帧 SHA-256 全部不同（唯一帧数 5）。
- 对 iMacX 实投置顶动画测试窗口（变色背景 + 移动方块 + 时钟数字）：修正前只有首帧不动；修正后用户确认画面在动。

改动：
- `capture/screen_mac.rs`：`-i "Capture screen N:none"` 后增加 `-fps_mode passthrough`。

另做了 A/B，确认与音频协商、编码器（VideoToolbox/x264 都复现冻结）、帧时间戳时钟域均无关（关闭音频/全帧关键帧/改 NTP 世界时钟/NTP 时钟锚点、加 100ms 提前量都不改变“只有第一帧”现象）。

### 7. 文件传送保存目录回退到 Windows 路径、接收文件失败

真机反馈：文件传送页保存目录显示 `C:\Users\Public\Downloads\AirCast Studio`；即使选择 macOS 目录，开启传送后又回到 Windows 路径，接收文件报错。

根因（三处）：
1. `transfer/server.rs` 的 `default_storage()` 只读 `USERPROFILE`，macOS 上未设置就回退到写死的 `C:\Users\Public\Downloads\AirCast Studio`；在 Unix 上这是包含反斜杠/冒号的相对路径，`create_dir_all`/写入失败导致接收报错。
2. 非运行状态下 UI 的 `transfer_status`/`transfer_set_config` 走 `server::load_config()`，而 `CONFIG_PATH` 只在 `start_snapdrop_server` 里初始化，读取的是相对 `transfer.json` → 永远落回默认 Windows 路径；因此保存后的 macOS 目录在快照里立即被默认值覆盖。
3. `Files.tsx` 的「开启传送」只传端口，不保存当前编辑的保存目录；`transfer_open_dir` 也写死了 `explorer`。

修复：
- `default_storage()` 按平台：macOS/Linux 使用 `$HOME/Downloads/AirCast Studio`；`load_config_from(path)` 从指定路径读取，非 Windows 上检测到旧配置里的 Windows 盘符路径时自动迁移到平台默认目录。
- `commands/transfer.rs` 的 snapshot/status/stop/set_config/start 统一使用 app config 目录下的 `transfer.json` 路径；`open_dir` 按平台使用 `open`/`explorer`/`xdg-open`。
- `Files.tsx` 点击「开启传送」前先保存当前 draft 配置（目录、设备名、端口），保证选中的目录立即生效。
- 新增单测：`transfer::server::tests::load_config_from_reads_the_given_file_and_migrates_windows_storage`、`upload_writes_into_the_configured_storage_dir`（真实 multipart POST `/upload` 落盘到指定目录），`cargo test --release --lib transfer::server` 2/2 通过。


### 8. macOS DLNA 接收播放（AVPlayer）补齐与真机验证

原先 `receiver/player_mac.rs` 只是占位：`Dmr::start` 在非 Windows 被 `#[cfg]` 掉，`start_dlna` 直接返回「暂不支持 macOS」。本次补齐 macOS 播放实现：

- `receiver/player_mac.rs`：用 `AVPlayer` + `AVPlayerView` 替换占位实现；主窗口在 main queue 创建（`dispatch_sync_f` 到 `_dispatch_main_q`），播放线程 40 ms 轮询并发布 `PlaybackState`；按 Tauri 显示器物理像素矩形匹配 `NSScreen.frame` 放置无边框置顶窗口（level 25，可跨 Space），`AVPlayerView` 保持 `AVLayerVideoGravityResizeAspect` 黑边等比显示；暂停状态 seek 使用 `seekToTime:toleranceBefore:toleranceAfter:` 零容差（实测 macOS 27 上带视频层时默认容差会把 seek 解析回 0）。
- `receiver/dlna.rs`：Windows/macOS 都使用平台播放器；macOS 的 `Sink` 协议信息去掉 AVPlayer 不支持的 Matroska/AVI/WMA，加入 QuickTime/M4V/HLS/AAC 等。
- `receiver/runtime.rs`：删除非 Windows 的拒绝分支，`dlna_start` 在 macOS 正常广播与启动。
- `Cargo.toml`（macOS）：新增 `objc2-core-media`（`CMTime` 布局与 Encode）及 `objc2-av-foundation`（`AVPlayer` 类型化 `seekToTime` 调用）。

真机验证（Apple Silicon M1 Max，macOS 27.3，本地生成的 6 s 640×360 H.264 + AAC MP4）：
- 临时探测程序（已删除）通过真实 SOAP 驱动渲染器：`GetProtocolInfo` 返回 macOS 能力列表；`SetAVTransportURI → Play` 后 `phase=playing`，`duration=6.00`，1.2 s 内 `position 0.00 → 1.17`；`GetPositionInfo` 返回 `RelTime=0:00:01 / TrackDuration=0:00:06`。
- `Pause → Seek 3s → Play`：暂停时位置保持 1.25 不动；seek 后位置精确到 3.00；恢复播放 0.8 s 后到 3.79–3.80；`SetVolume 30 → GetVolume 30`；`Stop` 后 `phase=stopped`。
- 窗口与画面证据：`CGWindowListCopyWindowInfo` 显示播放窗口 `layer=25`、`onscreen=1`、bounds `1728×1117` 点（即主屏 `3456×2234` 物理像素）；播出中 `screencapture -l` 截取窗口为 testsrc2 彩条与移动方块，时码 `00:00:01.600 / 48`，16:9 画面带上下黑边，确认 AVPlayer 真实解码渲染而非仅状态推进。
- 单测：`cargo test --release --lib receiver::player` 2/2 通过（启动空闲、非法 seek 拒绝）。
- 注意：`cargo test` 下 `show_video=false` 走无窗口路径（不依赖 main run loop）；带窗口路径只在有 NSApplication run loop 的应用/真机环境启用。


### 9. DLNA 投送卡在缓冲（媒体服务器非阻塞套接字截断）+ 错误显示 `[object Object]`

真机反馈：macOS 上从「媒体投送」把本地 MP4 投给另一台 AirCast DLNA 接收端，接收端一直 `TRANSITIONING (Loading)`，发送端只送出约 586 B，界面报 `播放: [object Object]`。

根因：
1. `src-tauri/src/upnp/media_server.rs` 为了让接受循环可轮询，对 `TcpListener` 调用了 `set_nonblocking(true)`。在 macOS/BSD 上 `accept()` 得到的连接会**继承** `O_NONBLOCK`；`stream_file()` 的 `write_all()` 在发送缓冲区填满后返回 `EAGAIN (os error 35)`，线程提前结束并关闭连接，响应被截断（本地 curl 复现：200 / 声明 `Content-Length: 23225593`，实际只收到 327212 B；AVPlayer 约在 2.4 s 处停住并报 `-1005 The network connection was lost`）。
2. 前端 `Media.tsx` 的 `run()` 用模板字符串插值 Tauri 的结构化错误对象 `{ message }`，显示成 `[object Object]`。

修复：
- `media_server.rs`：`accept()` 后显式 `sock.set_nonblocking(false)`，并在 `stream_file()` 响应中补 `Connection: close`；新增回归测试 `a_nonblocking_accept_loop_serves_a_large_file_completely`（4 MB 文件必须完整读完）。
- `receiver/dlna.rs`：DMR 接受连接后同样切回阻塞模式，避免分片到达的请求被当成 `WouldBlock`。
- `Media.tsx`：新增 `errorText()` 解包 `{ message }` 并用于所有媒体/投送/播放按钮错误提示。

验证（本机 lib 单测 + 真机探针）：
- `cargo test --release --lib upnp::media_server`：17/17 通过（含新增大文件回归）。
- 用真实用户文件 `/Users/mylink/Movies/智能剪辑端到端验证 2.mp4`（22 MB、15 s、1080×1920 H.264 + AAC）通过修复后的 `MediaServer` 提供 HTTP：`curl` 完整下载 23,225,593 B 与源文件逐字节一致；Swift `AVPlayer` 连续播放到 13.8 s（`timeControlStatus=Playing`，无错误），不再卡在 2.4 s。


### 10. DLNA 播放结束后无边框窗口停留在屏幕上且无法关闭

真机反馈：DLNA 视频播放结束后，接收端画面窗口一直存在且没有关闭入口。

原因：macOS 播放器的 `AVPlayerView` 窗口是无边框全屏窗口（无标题栏关闭按钮），原实现到达 `Ended`/`Stop`/`Error` 后只更新状态，从不隐藏窗口；Windows 版本的双击收起手势也没有在 macOS 实现。

修复：
- `player_mac.rs`：到达 `Ended`、`Stop`、`Error` 时自动隐藏播放窗口；再次 `Load`/`Play`/`Seek` 或切换显示器时按条件重新显示；新增 `Command::Hide`/`Transport::hide_video()`。
- `dlna.rs` / `runtime.rs` / `commands/receiver.rs` / `lib.rs`：新增 `Dmr::hide_video` 与 Tauri 命令 `dlna_hide`；Windows 播放器同步支持 `hide_video()`（隐藏独立窗口）。
- `Receiver.tsx`：DLNA 卡片新增「收起画面」按钮，可在播放中随时隐藏播放窗口而保持渲染器在线；再次投送或「放到扩展屏」会重新显示。

真机验证（临时探测程序，已删除；macOS 27.3）：
- 播放 6 s 测试 MP4：`PLAYING` 时 `CGWindowListCopyWindowInfo` 看到 1 个播放窗口；进入 `ENDED` 后窗口数为 0；重新 `Load+Play` 后恢复为 1；调用 `hide_video()` 后为 0；再次播放后 `Stop` 再次变为 0。全部阶段均通过。
