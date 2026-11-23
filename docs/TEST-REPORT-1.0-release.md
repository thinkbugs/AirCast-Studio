# AirCast Studio 1.0 正式版测试报告

- 日期：2026-11-04
- 被测版本：1.0.0（`AirCast Studio_1.0.0_x64-setup.exe` / `.msi`）
- 对照版本：0.1.0（当天 13:57 构建，早于本轮修复）
- 测试机：i9-14900KF / RTX 5080 / 96 GB / Windows 11 26200，双屏
  - DISPLAY1 主屏 1920×1080 @ (0,0)
  - DISPLAY13 副屏 1920×1080 @ (1920,0)

本轮覆盖用户提出的 5 项。每项都写清楚「怎么测的」和「测到了什么」，
没有测到的部分单列在「未验证」里，不写成通过。

## 测试环境怎么搭的

安装版才暴露这类问题，所以全部测量都跑在**打包产物**上，不跑 `tauri dev`：

1. 用 `msiexec /a` 把两个 MSI 分别解包到 `C:\Users\Public\aerosend-verify\old` 和
   `...\new10`（只解包，不安装，不碰用户已经装好的那一份）。
2. 每个实例用各自的 `WEBVIEW2_USER_DATA_FOLDER` 隔离网页数据，用
   `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=…` 打开 CDP，
   由 `drive.mjs` 直接调用应用自己的 Tauri 命令来点界面、起接收、开镜像。
3. 窗口观测用 `winprobe.ps1`（`EnumWindows` 枚举可见顶层窗口）与
   `watch-windows.ps1`（每 60 ms 采样一次，专门抓一闪而过的终端窗口，
   记录 class / pid / 时刻）。检测器本身先做了正锚点：
   `Start-Process cmd.exe` 起一个控制台窗口，采样器确实抓到
   `CASCADIA_HOSTING_WINDOW_CLASS`。

用户自己那份实例（PID 44728）全程没有被停止、没有被投屏，测试结束后它的
`pairings.json` / `settings.json` 与测试前的备份逐字节相同，mtime 仍是 10:49 / 14:19。

## 1 投屏时不断弹终端窗口 —— 已修复，并按失败点做了 A/B

**根因**：FairPlay SAP 辅助程序 `fairplay-helper.exe` 是控制台子系统（PE subsystem=3），
主程序是 GUI 子系统（subsystem=2）。GUI 父进程不带 `CREATE_NO_WINDOW` 生控制台子进程，
Windows 就会给它新开一个终端窗口——这个现象只在安装版里看得见，`cargo test` 的二进制
本身就是控制台程序，继承父控制台，永远复现不出来。

代码上整条投屏链路只有这一处漏了这个 flag：ffmpeg 由
`ffmpeg_sidecar::FfmpegCommand` 自己带 flag（`capture/encoder.rs` 里也已补上），
只有 `airplay/fpsap.rs` 是手写的 `std::process::Command`。

弹得频繁是有原因的：一次 AirPlay 2 会话要跑 `fp-setup` 一遍（m1、m3 = 2 次 spawn），
接收端设了密码时还要再跑一遍探测 Digest 挑战（`handshake.rs:435`），也就是
**每次尝试 4 个窗口**；iMac 配了投屏密码，所以是反复弹出。

**A/B 测量**（`src-tauri/examples/fpsap-window.rs`，GUI 子系统的真实调用壳，
调的就是线上的 `airplay::fpsap::m1()`，跑两轮）：

| 被测代码 | helper 实际执行 | 采样到的终端窗口 |
| --- | --- | --- |
| 临时去掉 `CREATE_NO_WINDOW`（反向对照） | 两轮各 16 字节应答 | **2 个**，15:42:33.826 与 15:42:36.726，`CASCADIA_HOSTING_WINDOW_CLASS` |
| 1.0 正式版（带 flag） | 两轮各 16 字节应答 | **0 个**（采样窗口 15:45:07–15:45:32，`distinct=0`） |

最终 1.0.0 的 MSI 解包后再读一遍两个 PE 头，确认「GUI 父 + 控制台子」这个组合
确实存在于交付包里（也正是必须带 flag 的情形）：

```
aerosend.exe            20,802,048 B  15:47:30  subsystem=2 (GUI)
fpsap\fairplay-helper.exe 1,949,696 B  15:59:50  subsystem=3 (CUI)
```

另外用 0.1.0 的安装版做了一次完整镜像（发送端 0.1.0 → 接收端 1.0.0，本机回环）：
40 秒、731 帧、19 fps、1920×1080、H.264 (AirPlay 2)，可见窗口差值只有一个
`EdgeUiInputTopWndClass`（输入法相关，非终端）。这证明**投屏主链路本身没有别的
未加 flag 的子进程**；用户看到的弹窗只可能来自 FairPlay 那一步。

**限制**：本机两个实例之间走的是传统 pair-verify 方言（`fairplay_sap=false`），
不会调用 helper；只有苹果的接收端才会走 FairPlay SAP。所以「对着 iMac 投屏不再弹窗」
这条还需要用户在 iMac 上确认一次（代码路径与窗口行为已经用上面的 A/B 测到）。

## 2 接收时窗口默认落在主屏 —— 已修复，实测

两处默认值原来都是「放到另一块屏」：Rust 侧 `receiver/stage.rs` 的
`default_monitor`，前端 `pages/Receiver.tsx` 的下拉默认项。现在都改成主屏。

同一个动作（不带 monitor 参数调用 `receiver_stage_open`）在两个版本上的实测结果：

| 版本 | 投屏窗口位置 | 落在哪块屏 |
| --- | --- | --- |
| 0.1.0 | `1920,0 – 3840,1080` | 副屏（错误） |
| 1.0.0 | `0,0 – 1920,1080` | 主屏（正确） |

手动选屏仍然生效：`receiver_stage_open` 传了 index 时按用户选的走。

## 3 媒体页文案改为产品表达 —— 已改，实测渲染

在 1.0.0 安装版里点开「媒体」页，实际读到的文字（无 SSDP / mDNS / UDP 端口 /
组播 / 拉流 / 转码 / 渲染器这类开发词）：

- 标题区：「可投屏设备」＋「正在搜索局域网里的电视、盒子、音响」
- 空列表：「暂时没有搜到设备」／「确认设备和本机在同一个网络，或按下面的地址直接添加。」
- 帮助卡标题：「没有找到可投屏的设备」
- 帮助卡说明：「电视、盒子或音响要和本机连在同一个网络里，并在自己的设置中打开投屏接收。
  第一次使用时，Windows 防火墙会拦住设备的应答，放行一次就好。」
- 四步：确认同一个 Wi-Fi 或同一路由器（访客网络通常不让设备互相访问）→ 在设备上打开
  「投屏 / DLNA / 多屏互动」→ 点「以管理员身份添加放行规则」后「重新扫描」→
  还不行就用「按地址添加」填 IP 和端口。
- 「按地址添加」的提示：「设备的 IP 和端口，例如 192.168.1.9:8290」

同样口径也过了一遍「设备」页和首页。全项目扫描确认用户可见字符串里已经没有
半角冒号/逗号紧跟中文的情况。

## 4 设置页「关于」里的检查更新 —— 已实现，真实联网验证

发布地址按用户给的 `https://github.com/thinkbugs/AirCast-Studio/releases`，
检查走 `api.github.com/repos/thinkbugs/AirCast-Studio/releases/latest`。
没有新增依赖：`ureq` 已经在依赖图里（Tauri 自带），这次只是打开 `json` 特性。

在 1.0.0 安装版里点开「设置 → 关于」，实测：

- 关于表格：`版本 v1.0.0`、`内核 Tauri 2 · React · Rust`、
  `协议 AirPlay 2（镜像 / 音频）· DLNA / UPnP`、`本地文件投屏 电视直接从这台电脑播放，不需要先上传`
- 更新卡初始：「更新 / 检查 AirCast Studio 的发布页，有新版本时在这里下载安装。」＋
  按钮「检查更新」「重新检查」「查看发布页」
- 点「检查更新」→ 真实联网返回 → 角标变成「已是最新版本」（发布 tag 是 `1.0`，
  本机 1.0.0，判定不是更新，符合预期），无报错文案

版本比较的单测都在跑：`a_newer_tag_is_an_update_and_an_equal_one_is_not`、
`a_tag_we_cannot_read_is_never_an_update`、`the_setup_exe_wins_over_the_msi`、
`an_asset_without_a_download_url_is_not_offered`、`a_download_name_cannot_escape_the_temp_folder`
（`../../evil.exe` → `.._.._evil.exe`）。

下载安装这一步做了防护：只允许落到 `%TEMP%\AirCast Studio`，安装命令用
`ping -n 3` 延迟三秒再启动安装程序，随后本程序退出；启动安装程序前不写任何
系统位置。**这两个联网写操作没有执行**，见「未验证」。

## 5 版本升到 1.0 正式版 —— 已完成

`Cargo.toml` / `tauri.conf.json` / `package.json` / `package-lock.json` 四处版本号
统一为 `1.0.0`，产品名与描述里的 AeroSend 也换成了 AirCast Studio。

最终一次构建（含左栏版本号修复）的产物，按文件名与大小核对过（不是只看构建退出码）：

| 产物 | 0.1.0 | 1.0.0 最终 |
| --- | --- | --- |
| MSI | 46,264,320 B（13:57） | 47,017,984 B（15:47） |
| NSIS 安装包 | 33,966,980 B（13:59） | 34,534,690 B（15:49） |

构建日志末尾的 `Finished 2 bundles at:` 与上面两个大小一致
（44.84 MiB / 32.93 MiB），确认交付的就是这一份。
两份包已复制到不随构建清理的位置：`D:\codeX\AeroSend-releases\1.0.0\`
（大小与原文件逐项核对一致：34,534,690 B / 47,017,984 B）。

顺带查出一个 1.0 里不该有的残留：左侧状态栏写死了 `v0.1.0`
（`components/Sidebar.tsx:138`）。已改成从 `app_version` 命令读，重新打包后
在**最终产物**里量过（隔离实例 + CDP 读渲染后的左栏）：

```
railVersion   = "v1.0.0"
invoked       = "1.0.0"          // app_version 命令的实际返回
rail          = "AirCast Studio 投屏 接收 媒体 文件 设备 4 设置 本机状态 可以开始投屏 4 台接收端 mDNS 监听中 v1.0.0 AirPlay 2"
bodyHasOldVersion = false        // 整页文本里已没有 0.1.0
```

## 未验证 / 待办

1. **对着 iMac 投屏是否还弹窗**：FairPlay SAP 分支需要苹果的接收端才会走到，
   本机回环触发不了。请在 iMac 上投一次确认；若仍弹窗，我按弹窗时刻去抓子进程。
2. **更新流程的下载与安装演练**：`update.rs` 里两个联网测试
   （`the_installer_downloads_whole`、`the_install_command_reaches_its_target`）
   会真下载 34 MB 安装包并触发一次延迟启动，属于对外部有副作用的操作，没有跑。
3. **发布仓库仍是 0.1.0 资源名**：`thinkbugs/AirCast-Studio` 上 release `1.0`
   目前挂的是 0.1.0 的安装包；要让「检查更新」真的能提示升级，需要上传 1.0.0 的包，
   这一步要用户点头才做。
4. 镜像音频是否在 iMac 出声（任务 #45）仍待用户确认。
5. 一个新观察：接收端实例在一次镜像会话结束后，`receiver_status` 变回 `null`
   （接收自己停了），本轮不是被测项，未追根因，先记下来。

## 复现这些测量的命令

```bash
# 解包安装版（不安装）
powershell -File C:\Users\Public\aerosend-verify\extract.ps1 \
  -MsiName "AirCast Studio_1.0.0_x64_en-US.msi" -OutDir C:\Users\Public\aerosend-verify\new10

# 起一个隔离实例并开 CDP
powershell -File C:\Users\Public\aerosend-verify\launch.ps1 \
  -Exe "C:\Users\Public\aerosend-verify\new10\PFiles\AirCast Studio\aerosend.exe" \
  -CdpPort 9402 -UData C:\Users\Public\aerosend-verify\udata-r2

# 调应用自己的命令（接收、加设备、开镜像）
node C:/Users/Public/aerosend-verify/drive.mjs 9402 C:/Users/Public/aerosend-verify/step-r2.mjs

# 终端窗口 A/B
cd /d/codeX/AeroSend/src-tauri && cargo run --release --example fpsap-window

# 最终产物左栏版本号（读渲染后的 DOM + app_version 命令）
powershell -File C:\Users\Public\aerosend-verify\launch-final.ps1 \
  -Exe "C:\Users\戎耀会\AppData\Local\Temp\aerosend-release\release\aerosend.exe" \
  -CdpPort 9355 -UData C:\Users\Public\aerosend-verify\udata-final
node C:/Users/Public/aerosend-verify/drive.mjs 9355 C:/Users/Public/aerosend-verify/ui-railver.mjs 60

# 用户配置目录前后对照（sha 前 12 位）
powershell -File C:\Users\Public\aerosend-verify\cfgsnap.ps1 -Label BEFORE
powershell -File C:\Users\Public\aerosend-verify\cfgsnap.ps1 -Label AFTER
```
