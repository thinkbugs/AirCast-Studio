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
| DLNA 接收播放 `receiver/player_mac.rs` | 保留 `Transport`/`PlaybackState`；`Dmr::start` 在非 Windows 明确拒绝，`runtime::start_dlna` 返回中文说明 | ✅ 编译；能力缺口 |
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
- DLNA 接收播放依赖 Windows Media Foundation，macOS 暂不支持；DLNA 投送不受影响。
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
