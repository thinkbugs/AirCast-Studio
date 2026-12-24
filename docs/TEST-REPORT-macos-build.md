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
