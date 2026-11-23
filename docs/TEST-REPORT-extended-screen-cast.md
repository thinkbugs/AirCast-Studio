# 测试报告：扩展屏投屏（按显示器采集、DDA 黑帧回退、端到端到 hub、批注移屏）

- 日期：2026-11-03
- 对象：AeroSend（Windows 发送端）扩展屏投屏链路
- 发送端构建：仓库源码 dev 运行（`D:\codeX\AeroSend`，WebView2 CDP 9333）；P5/P7 两轮另起隔离实例（独立 `WEBVIEW2_USER_DATA_FOLDER`，CDP 9335，产物在 `src-tauri/target-probe`），不动正在使用的开发实例
- 接收端构建：`D:\codeX\meeting\target\release\horizon-launcher.exe`（PID 48684，RTSP `192.168.0.27:5000`，WebView2 CDP 9334）
- 机器：i9-14900KF / RTX 5080 / 96 GB / Win11 26200；本机实际接在 `AMD Radeon R5 220` 上的 `\\.\DISPLAY1`（1920×1080）
- 相关设计：[DESIGN-extended-screen-cast.md](file:///D:/codeX/AeroSend/docs/DESIGN-extended-screen-cast.md)

## 一、结论速览

| 验证项 | 结果 | 关键证据 |
|---|---|---|
| 显示器枚举 | 通过 | `list_capture_sources` 返回 `\\.\DISPLAY1 / DISPLAY1 / AMD Radeon R5 220 / 1920×1080 / primary=true` |
| 按屏寻址 + 设置持久化 | 通过 | 设置 `source="\\.\DISPLAY1"` 后读回一致；投屏结束后恢复 `primary` |
| DDA 全黑识别 | 通过 | 同一输出 1.2 s 内 117 帧、非黑 0.0%、`accumulated=0` |
| GDI 回退采集 | 通过 | 同屏 `2352/2352` 采样点亮，峰值 255，BMP 为真实桌面 |
| 生产路径自动回退 | 通过 | 日志 `duplicated frames are all black ... trying a GDI copy` → `GDI BitBlt sees a picture; capturing with it` |
| 静止画面保活 | 通过 | 桌面无变化时会话仍 `72 frames captured, 71 pictures sent` |
| hub `/info` 真实几何 | 通过 | 发送端日志 `Receiver advertises 1920x1080 at up to 60fps`；hub 单测 14 passed |
| 端到端画面 | 通过 | hub `mirrorFrames=100`、`drops=0`、`1920×1080`；接收端 canvas 采样 792 点亮 / 峰值 255；全屏舞台截图可见发送端桌面 |
| 默认主屏回归 | 通过 | `source=primary` 下 6 s 收到 98 帧，预览 14–18 fps，`captureBlank=false` |
| 客户自装虚拟扩展屏（P5） | 通过 | 一次 UAC 后 `Root\MttVDD` = `OK`，`\\.\DISPLAY13` 挂上桌面，`driver="Virtual Display Driver"`、`virtualDisplay=true` |
| 扩展屏分辨率可设 | 通过 | 驱动列 5 档尺寸（800×600…3840×2160）；实测 1920×1080 ↔ 1366×768 生效且重启后保持 |
| 投的确实是那块扩展屏 | 通过 | 把扩展屏改成 1366×768（主屏仍 1920×1080）→ 会话 `res=1366x768`、`blank=false` |
| 扩展屏画面是活的 | 通过 | 静止时 4 帧/4 s；指针在 x≥1920 扫 6 s → 130 帧、16.4 fps、2.19 MB 发出 |
| 会话内锁定分辨率 | 通过 | 投屏中改分辨率被拒：`投屏进行中，先停止再改扩展屏分辨率。` |
| 批注层跟随投屏屏（P7） | 通过 | 日志 `Annotation overlay opened on \\.\DISPLAY13`；`GetWindowRect` 实测 `1920,0 1366×768`，与扩展屏桌面矩形一致 |
| 扩展屏上的批注观众可见 | 通过 | 在扩展屏画红笔 → hub 解码画布同坐标采到 `255,73,39`，非笔画处仍是壁纸色；截图见 `docs/shots/annotation-on-extended-screen.jpg` |
| 卸载驱动 → 桌面恢复 | 未实测 | 卸载/停用都要用户点 UAC，本轮没有点 |

## 二、测试矩阵

| # | 用例 | 操作 | 期望 | 实测 |
|---|---|---|---|---|
| 1 | 枚举全部采集源 | 调 `list_capture_sources` | 列出已连接输出，主屏标记唯一，尺寸/适配器正确 | 1 个源，字段全部正确 |
| 2 | 显式选源并持久化 | `set_stream_settings{source:"\\.\DISPLAY1"}` → `get_stream_settings` | 读回所选源 | 读回 `\\.\DISPLAY1` |
| 3 | 断连源占位 | 把 `source` 设为不存在的显示器，打开设置页 | 下拉出现“已保存的显示器（当前未连接）”且不丢配置 | 占位项出现（前一轮 CDP 验证） |
| 4 | DDA 黑帧判定 | `monitor_probe` 对 DISPLAY1 连续抽帧 | 无画面时必须判为 blank，而不是“有帧即成功” | `117 frames / 1.2s`，非黑 0.0%，判为 blank |
| 5 | GDI 回退正样本 | 对同一 `HMONITOR` 做 BitBlt | 能读到真实画面 | 2352/2352 点亮，峰值 255 |
| 6 | 生产链路自动回退 | 设置 `source="\\.\DISPLAY1"` 后投屏 | 首帧抽检全黑 → 原地切 GDI → 二次抽检通过 | 日志确认切换，随后正常出帧 |
| 7 | 静止画面保活 | 保持桌面不动投屏 10 s+ | 去重不能把接收端“饿死”，至少 1 帧/秒 | 72 捕获 / 71 发送 |
| 8 | 接收端几何通告 | 发送端读取 `/info` | hub 通告真实 1920×1080@60，发送端据此钳制 | 日志 `advertises 1920x1080 at up to 60fps` |
| 9 | 端到端画面 | 显式选 DISPLAY1 → hub 打开投屏面板 → 开始投屏 | hub 显示“正在接收”且画面为发送端桌面 | `mirroring=true`、canvas 792 点亮、全屏舞台打开 |
| 10 | 默认主屏回归 | `source=primary` 直接投屏 6 s | 与改造前一致：有帧、有画面、无黑帧告警 | `+98` 帧，预览 14–18 fps，`blank=false` |
| 11 | 驱动安装门 | 设置页点「安装扩展屏驱动…」并确认 | 下载固定版本 → SHA-256 校验 → 目录签名必须是 SignPath Foundation → 一次 UAC；未确认时后端不装任何东西 | 用户点击后装成 25.7.23，`C:\VirtualDisplayDriver` + `VDDPATH` 就位 |
| 12 | 识别软件适配器输出 | 建屏后调 `list_capture_sources` | `\\.\DISPLAY13` 的 `driver` 是适配器名而非监视器名，`virtualDisplay=true` | 修复后字段正确（曾误报 `Generic PnP Monitor`） |
| 13 | 扩展屏分辨率 | 用设置页选择器改 1366×768，再改回 1920×1080 | 只允许驱动自己列出的模式；改完 `status.display` 跟随 | 两档都即时生效，位置仍 x=1920 |
| 14 | 采集源判别 | 扩展屏 1366×768 + 来源选 `\\.\DISPLAY13` → 投 hub | 会话编码分辨率 = 1366×768（不是主屏的 1920×1080） | `res=1366x768`，`blank=false` |
| 15 | 源屏活性 | 投屏中把鼠标指针扫过扩展屏 | 帧数必须随该屏上的变化上升 | 4 帧 → 130 帧（16.4 fps） |
| 16 | 会话内锁定 | 投屏中调 `virtual_display_set_resolution` | 明确拒绝并指向动作，不能改到一半花屏 | 返回「投屏进行中，先停止再改扩展屏分辨率。」 |
| 17 | 选源跨重启 | 存 `\\.\DISPLAY13` → 关闭并重开发送端 | 两处选择器仍选中它，详情显示实际驱动与尺寸 | 首页/设置页均选中，详情 `Virtual Display Driver · 1920×1080` |
| 18 | 失效源不静默 | 把来源写成不存在的 `\.DISPLAY13`（少一个反斜杠）后投屏 | 回退主屏但必须留下可读告警与可用列表 | 日志 WARN 列出 `available: DISPLAY1, DISPLAY13` |
| 19 | 批注落对被投的屏（P7） | 投 `\\.\DISPLAY13`（1366×768）时点「批注」 | 批注窗口矩形 = 扩展屏桌面矩形，而不是主屏 | `GetWindowRect` = `1920,0 1366×768`；日志 `opened on \\.\DISPLAY13` |
| 20 | 扩展屏上的墨迹到接收端 | 在批注窗口画 L 形红笔折线 | hub 解码画布在**同一归一化坐标**出现红色，且帧计数上升 | 笔画处 `255,73,39`，空白处壁纸色；`mirrorFrames` 840→861 |
| 21 | 换屏时批注跟随（复用窗口） | 停止会话 → 改投主屏 → 再点「批注」 | 已存在的批注窗口被搬到新目标屏 | 矩形回到 `0,0 1920×1080` |
| 22 | 无会话时的批注 | 关闭批注窗口后在没有投屏时再打开 | 不猜屏，落主屏全屏 | 日志 `opened on the primary display`，矩形 `0,0 1920×1080` |

## 三、关键证据

### 3.1 枚举与设置

```
sources: [{"id":"\\\\.\\DISPLAY1","label":"DISPLAY1","adapter":"AMD Radeon R5 220",
           "width":1920,"height":1080,"x":0,"y":0,"primary":true,"rotation":1}]
source set to: \\.\DISPLAY1
```

### 3.2 同一块屏：DDA 全黑、GDI 有画面

```
DDA: 1920x1080 -> 117 frames/1.2s; non-black 0.0%; accumulated=0 present=0
GDI: 240x135 -> non-black 2352/2352 samples, max channel 255
```

GDI 导出的帧图（`240×135` 缩略）保存为 `C:\Users\戎耀会\AppData\Local\Temp\aerosend_frame_DISPLAY1.png`，画面为真实桌面。

### 3.3 生产路径回退日志

```
WARN aerosend::stream::mirror: DISPLAY1 duplicated frames are all black
     (Liveness { samples: 2352, lit: 0, max_channel: 0 }); trying a GDI copy of the same monitor
INFO aerosend::stream::mirror: DISPLAY1: GDI BitBlt sees a picture; capturing with it
INFO aerosend::stream::mirror: Receiver advertises 1920x1080 at up to 60fps
INFO aerosend::stream::mirror: Mirroring session ended: 72 frames captured, 71 pictures sent,
     0 stalled at the socket, 0 audio frames, 0.00 MB audio
```

### 3.4 端到端（显式 DISPLAY1）

发送端：

```
stream_start: ok
t=1s fps=0.0  captured=11 blank=false
t=2s fps=17.1 captured=30 blank=false
```

接收端（`receiver_status`）：

```
mirroring=true, mirrorFrames=100, mirrorKeyframes=..., 1920x1080, drops=0
preview={painted:16, skipped:1, queueMax:0, inFlightAvgMs:8.99, fps:14}
```

接收端 canvas 像素采样（在 hub 的 WebView2 里直接读 `getImageData`）：

```
canvas 1835x1032, connected=true, lit=792, max=255, hash=3512552007,
badge="H.264 · 1920×1080", bodyStreaming=true, castStage=true
```

hub 自动进入全屏接收舞台，顶部为 `● 正在接收  AirPlay 镜像  1920 × 1080 · 已配对`，画面内容即发送端桌面。截图：
`C:\Users\戎耀会\AppData\Local\Temp\hub-mirror-live.png`（1920×1032）。

面板打开时的截图（保留了上一次会话的最后一帧，用于确认 AirPlay 卡片与预览位）：
`C:\Users\戎耀会\AppData\Local\Temp\hub-panel-before.png`。

### 3.5 默认主屏回归

```
source setting: primary
t=1s running=true fps=0.0  captured=9   blank=false | hub mirroring=true frames=116 (+8)  previewFps=4
t=2s running=true fps=15.6 captured=27  blank=false | hub frames=133 (+25) previewFps=16
t=3s running=true fps=18.4 captured=45  blank=false | hub frames=152 (+44) previewFps=18
t=4s running=true fps=18.2 captured=64  blank=false | hub frames=168 (+60) previewFps=18
t=5s running=true fps=17.0 captured=82  blank=false | hub frames=189 (+81) previewFps=14
t=6s running=true fps=16.5 captured=100 blank=false | hub frames=206 (+98) previewFps=17
```

### 3.6 P5：客户自装的虚拟扩展屏（2026-11-03 实测）

安装由用户在「设置 → 扩展屏 → 安装扩展屏驱动…」确认后触发，一次 UAC；驱动包 25.7.23 先按 SHA-256 校验、再按目录签名（SignPath Foundation）把关，落盘到 `C:\VirtualDisplayDriver` 并写入 `VDDPATH`，设备节点 `Root\MttVDD` 状态 `OK`。

安装后 `virtual_display_status`（经 CDP 9335 从真实窗口调用）：

```
{"installed":true,"enabled":true,"attached":true,"deviceStatus":"OK","problemCode":null,
 "display":{"id":"\\\\.\\DISPLAY13","width":1920,"height":1080,"x":1920,"y":0,
            "driver":"Virtual Display Driver","virtualDisplay":true},
 "installDir":"C:\\VirtualDisplayDriver","driverVersion":"25.7.23","busy":false}
```

**修掉的分类缺陷**：`EnumDisplayDevicesW("\\.\DISPLAY13", 0)` 返回的是*监视器*（`Generic PnP Monitor`），不是适配器，于是 `driver` 被写成监视器名、`attached` 恒为 false。改为用空设备名枚举适配器本身、按 `\\.\DISPLAYn` 建映射（`adapter_identities()`）后，上表的 `driver/virtualDisplay` 才是对的。

**分辨率链路**（`EnumDisplaySettingsW` + `ChangeDisplaySettingsExW(CDS_UPDATEREGISTRY)`）：VDD 只列出自己配置里的模式，实测 800×600…3840×2160 共 5 档尺寸、每档 30–244 Hz；选择器按尺寸收敛到最接近 60 Hz 的那一档。驱动刚建屏时落在 800×600，因此这条链路是必需的，不是锦上添花。

**投出去（判别性证据）**：先把扩展屏改成 1366×768（主屏是 1920×1080，两者可区分），再把投屏来源设为 `\\.\DISPLAY13` 投到 hub（192.168.0.27:5000，`horizon-launcher`）：

```
t=8s  running=true res=1366x768 fps=1.0  captured=8   sent=233460B  blank=false
t=12s running=true res=1366x768 fps=1.6  captured=14  dropped=0 stalled=0 blank=false
```

`res` 跟随的是扩展屏而不是主屏，说明采集面选对了。静止的虚拟屏几乎不出帧（DDA 只给脏帧），于是再制造真实变化——用 `SetCursorPos` 在 x≥1920 区域来回扫 6 秒后把指针放回原位：

```
扫动前（屏幕静止）：captured=4   fps=1.0   res=1366x768
扫动后（同一会话）：captured=130 fps=16.4  bytesSent=2188290  blank=false
```

**会话内锁定**：投屏进行中调用 `virtual_display_set_resolution(1920,1080)` 被拒：

```
lock = "投屏进行中，先停止再改扩展屏分辨率。"
```

**持久化与回归默认**：把来源存为 `\\.\DISPLAY13` 后重启应用，首页选择器与设置页选择器都仍选中它，详情行显示 `Virtual Display Driver · 1920×1080`，扩展屏分辨率也保持 1920×1080；再把来源改回 `primary` 并刷新页面，详情回到「跟随 Windows 主显示器」，「去设置安装…」引导链接按预期隐藏（已 attached 时不该再催安装）。

**一次真实的错误路径**：探针把设备名写成 `\.DISPLAY13`（少一个反斜杠），后端没有静默投错屏，而是拒绝并回退主屏，日志留下可用列表：

```
WARN aerosend::stream::mirror: Capture source "\.DISPLAY13" is unavailable
  (display \.DISPLAY13 has no attached output (available: DISPLAY1, DISPLAY13)); using the primary display
```

### 3.7 P7：批注层落到被投的那块屏（2026-11-03 13:00 实测）

实现方式：采集线程在活性自检通过后把目标显示器发布成 `MirrorStream::target()`（`CaptureTarget{monitor,x,y,width,height}`，物理像素），`annotation::open(app, target)` 用 `set_fullscreen_on_monitor(该屏中心点)` 把批注窗口贴到那块屏上（wry 侧就是 `Fullscreen::Borderless(Some(monitor))`）；没有会话时退回 `set_fullscreen(true)`。

投屏来源仍是 `\\.\DISPLAY13`，先把它改成 1366×768（主屏 1920×1080，两者可区分），hub 侧「无线投屏 → 接收」画布已挂载（backing 1366×768）。

1. **落屏位置**：`start_annotation` → 日志 `Annotation overlay opened on \\.\DISPLAY13`；用 Win32 `EnumWindows + GetWindowRect` 实测批注窗口 `left=1920 top=0 1366×768`，与扩展屏的桌面矩形逐像素吻合（既不是主屏，也不是跨屏合并）。
2. **墨迹确实进了这条流**：在批注窗口里画一条 L 形折线（窗口 CSS 坐标 `(120,140)→(700,140)→(700,520)`）。批注自己的画布采样：笔画处 `[255,59,48,255]`（红）、非笔画处 `null`；hub 解码画布在**同一归一化坐标**采样 `255,73,39 / 255,72,38 / 255,77,46`（同一支红笔过 H.264 后的样子），空白处是壁纸色 `46,76,46 / 78,83,78`；期间 hub `mirrorFrames` 840 → 861。坐标一致，说明不是"碰巧投到了扩展屏"，而是批注窗口与采集矩形重合。
3. **换屏后批注跟着换**：停止会话 → 来源改回 `primary` → 重新投屏 → 再次 `start_annotation`（这次是**复用**已存在的窗口，走 `cover()` 分支），窗口矩形变回 `0,0 1920×1080`。
4. **没有会话时不猜屏**：关闭并重建批注窗口（`target=None`）→ 日志 `Annotation overlay opened on the primary display`，矩形 `0,0 1920×1080`。
5. **画面证据**：[docs/shots/annotation-on-extended-screen.jpg](file:///D:/codeX/AeroSend/docs/shots/annotation-on-extended-screen.jpg) —— hub 的接收舞台里就是那块 1366×768 虚拟屏（顶部徽标 `AirPlay 镜像 1366 × 768 · 已配对`），红色折线与批注工具条都在画面内。

本轮限制：批注工具条本身也是屏幕内容，因此观众会看到它——这是既有行为，不属于 P7 改动；坐标一致性只在 100% 缩放下验证（扩展屏无法给出别的缩放档）。

## 四、自动化测试
| 套件 | 命令 | 结果 |
|---|---|---|
| AeroSend lib | `cargo test --lib`（`src-tauri`） | 213 passed / 1 failed；两个真机用例（`screen.rs`）在零 attached 输出时显式 skip |
| 采集与按屏寻址 | `cargo test --lib capture::` | 18 passed |
| 扩展屏驱动模块 | `cargo test --lib virtual_display` | 4 passed：路径引号、结果文件 BOM 容错、只认 VDD 适配器的输出、生成的 5 段 PowerShell 全部能被 `Parser::ParseFile` 解析 |
| 显示器枚举 | `cargo test --lib capture::monitors` | 2 passed：软件显示适配器识别、attached 输出必含当前模式 |
| 镜像会话 | `cargo test --lib stream::mirror` | 4 passed |
| hub AirPlay 会话 | `cargo test -p horizon-cast --lib airplay::session` | 14 passed |
| 前端类型 | `npx tsc --noEmit`（P7 一轮再跑） | 通过 |

说明：`screen.rs` 的两个真机用例在“没有任何 attached 输出”的会话里会打印 `skipped` 后返回，避免在 CI/虚拟机里假绿；枚举本身出错仍会让测试失败。

批注移屏（P7）没有单测：`set_fullscreen_on_monitor` 只有真实窗口管理器能回答，所以走 3.7 的实测（`GetWindowRect` + 接收端像素采样）。

那 1 个失败与扩展屏无关：`airplay::srp::tests::the_group_is_the_3072_bit_prime`。`src/airplay/` 下 `srp.rs`(12:13)、`tlv.rs`(12:52)、`pair_setup.rs`(13:06) 在本轮期间被另一个会话连续编辑，13:07 那次 `cargo test` 甚至因为 `pair_setup.rs` 改到一半（`cannot find function at`）编不过；等它落定后重跑才是上表的数字。这些文件都不在扩展屏改动路径上。同一时刻设置里出现的“已有投屏会话在运行”也来自那个会话（它把来源设成 `\\.\DISPLAY13` 投到了 `192.168.0.67`），不是本模块的状态泄漏。

## 五、未覆盖与限制

1. **“卸载驱动 → 桌面恢复”未实测**：卸载/停用都要弹 UAC，只有用户本人能点；本轮只做到“安装 → 建屏 → 投出去 → 改分辨率 → 会话内锁定 → 重启仍生效”，卸载路径的代码与 PowerShell 脚本已解析校验，但缺一次真实点击。
2. **副屏 DPI / 旋转 / HDR** 未验证：扩展屏始终以 100% 缩放、横向（`rotation=1`）出现，也没有 HDR 输出可测。
3. **批注移屏（P7）只在 100% 缩放、横向输出上验证过**：窗口用 `set_fullscreen_on_monitor` 贴到采集屏，逻辑像素与物理像素在这台机器上相等；副屏开 DPI 缩放或旋转时"墨迹坐标 = 画面坐标"仍需真机补测。另外批注工具条本身也是屏幕内容，观众会看到它——这是既有行为，本轮没改。
4. 本次“画面正确”的判据是：接收端 canvas 像素采样（非黑且峰值 255）+ 全屏舞台截图，而不仅是帧计数；但未做逐帧源图对照（需要稳定的测试图样）。
5. GameViewer 虚拟屏由第三方应用控制启停，不在本项目的管理范围内（`virtualDisplay=true` 会把它认成软件适配器并列出，但「扩展屏」卡片只认 `Root\MttVDD` 的输出）。
6. **扩展屏的模式清单由驱动配置决定**：`vdd_settings.xml` 里没有的分辨率，选择器就不会出现——这是刻意的（不承诺驱动没给的模式），但意味着想加 2K/4K 之外的尺寸需要改那份 XML。

## 六、后续动作

1. 由用户在「设置 → 扩展屏」点一次「卸载驱动…」，补齐“卸载 → 桌面恢复”的实测记录（含 `pnputil /remove-device` 与驱动库清理）。
2. ~~实现 P7：把批注窗口移动到当前投屏目标屏。~~ 已完成并实测（见 3.7）。剩下的同类问题是批注工具条会入画，需要一次产品决定（收进侧栏 / 只在主屏显示工具条）。
3. 在扩展屏上补测：DPI 100% 以外的缩放、竖屏旋转、HDR 关闭、会话中断线重连。
4. 如遇老驱动或虚拟屏 DDA 与 GDI 都不可用，再引入 WGC（`CreateForMonitor`）作为第三后端。
5. 分辨率跟随：会话中若源屏改了分辨率，走编码器重建而不是拒绝（当前策略是会话内锁定）。
