Windows 版：`AirCast.Studio_1.1.1_x64-setup.exe`（NSIS 安装包）。

macOS 版（Apple Silicon / arm64，macOS 13.3 及以上）：
- `AirCast.Studio_1.1.1_aarch64.dmg`（挂载后把 AirCast Studio 拖进「应用程序」），或 `AirCast-Studio-1.1.1-macos-arm64.zip`（解压即用，保留权限与符号链接）。
- 未公证（ad-hoc 签名）。首次打开请右键 → 打开，或在终端执行：`xattr -dr com.apple.quarantine "/Applications/AirCast Studio.app"`。
- 首次投屏会请求「屏幕录制」权限（系统设置 → 隐私与安全性 → 屏幕录制，授权后重启 App）；首次使用会请求「本地网络」权限。
- 本次 macOS 修复：虚拟扩展屏（CoreGraphics `CGVirtualDisplay`）挂载与分辨率切换、屏幕采集（ffmpeg AVFoundation `bgr0` + `-fps_mode passthrough`，修复画面冻结）、Retina 主屏物理像素尺寸、VideoToolbox 起播积压与编码能力展示、按接收端声明的 `displays` 能力等比缩放分辨率（修复投屏到 macOS 接收端黑屏）；文件传送默认目录改为 macOS 的 `~/Downloads/AirCast Studio`，保存目录不再回退到 Windows 路径，修复接收文件失败及「打开目录」按钮；补齐 DLNA 接收播放（系统 AVPlayer + AVPlayerView 窗口，支持播放/暂停/拖动/音量/静音，窗口按所选显示器全屏，播放结束/停止自动收起，接收页可手动「收起画面」）；修复 macOS 作为 DLNA 发送端时内置媒体服务器在传输约 256 KB 后因非阻塞套接字继承而中断、接收端一直缓冲的问题，并修复媒体页把结构化错误显示成 `[object Object]`。
- macOS 已知缺口：系统音频回环不可用（AirPlay 镜像只投画面）；AirPlay/浏览器接收端本地音频输出暂未接通（DLNA 接收播放已有声音）；更新检查可用，但安装需从发布页手动下载 DMG。详见 README 的「macOS 版」一节。
