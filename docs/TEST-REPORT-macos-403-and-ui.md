# 测试报告：macOS 接收端 403、跨机发现、媒体投屏与设置页改版

> **勘误（2026-11-03 晚）**：第二节「macOS 403：证据与判定」的结论不成立。后续真机对照表明
> 403 有两个真实原因：① macOS 按 `User-Agent` 放行 `/info`（`AeroSend/1.0` → 403，
> `AirPlay/320.20` → 200）；② 设了密码的接收端只接受 HAP 配对。已实现配对流程，详见
> `TEST-REPORT-airplay-pairing.md`。本文件其余章节（跨机发现、媒体投屏、设置页）仍然有效。

日期：2026-11-03　对象：AeroSend（Windows 发送端）
现象来源（用户）：投到 macOS 接收端时镜像与音频都报错；装到局域网另一台电脑后 DLNA 搜不到接收端（本机正常）；媒体投屏界面太丑；设置页右侧空出一块。

## 一、结论速览

| 问题 | 根因 | 本次改动 | 还需要的动作 |
|---|---|---|---|
| macOS 镜像/音频 403 | Mac 侧 AirPlay 接收器尚未允许这台设备：它对**每一个**请求都回 403，包括 `OPTIONS` 和 `GET /` | 403 现在带可执行的中文提示；身份改从 mDNS 通告的 `pk` 取，不再依赖被 403 的 `/pair-setup` | 在 Mac 上放开「允许访问」并点「允许」 |
| 选到某台设备报「不知道这样的主机」 | mDNS 通告的**链路本地 IPv6**（`fe80::…`）被当成首选地址，而设备 ID 用 `:` 拼接，`split(':')` 把 `fe80::7268:…:7000` 截成 `fe80` | 发现阶段优先 IPv4；`stream_start` 不再解析 ID，直接取记录里的 host/port | 无 |
| 另一台电脑搜不到接收端 | 两个独立原因叠加：① Windows 不把组播回包算作出站查询的回复，入站默认丢弃（mDNS 5353 / SSDP 1900 同理）；② 搜索套接字绑 `0.0.0.0`，出口网卡交给路由表决定，多网卡机器上探针从虚拟网卡发出、到不了局域网 | ① 按程序放行的入站规则 + 「搜不到接收端？」面板；② SSDP 改为**逐网卡**发搜索并加入组播组，①②两条面板同时覆盖 AirPlay 与 DLNA | 在第二台电脑上点「以管理员身份添加放行规则」 |
| 界面 | 媒体投屏页无内边距、三块密集堆叠；设置页 `max-width: 640px` 造成右侧空白 | 两页改版并实测 | 无 |

## 二、macOS 403：证据与判定

本机（192.168.0.101）对 Mac（192.168.0.109）的直接探测，`receiver_probe` 走的是 AeroSend 自己的协议代码：

```
GET /info                      403 Forbidden  len=0
POST /pair-setup (empty)       403 Forbidden  len=0
POST /pair-verify (M1)         403 Forbidden  len=0
OPTIONS * RTSP                 403 Forbidden  len=0
OPTIONS / RTSP                 403 Forbidden  len=0
POST /info (plist, Apple UA)   403 Forbidden  len=0
GET /info (Apple UA)           403 Forbidden  len=0
POST /pair-verify (Apple UA)   403 Forbidden  len=0
OPTIONS * (Apple UA)           403 Forbidden  len=0
```

mDNS 通告正常（`advert_dump`）：

```
iMacX._airplay._tcp.local. host=iMacX.local. port=7000
  pk=1c3b6ec2…6bca   pi=c6330430-…   features=0x4A7FCFD5,0x38174FDE
  flags=0x284        model=MacBookAir10,1   srcvers=980.77.5   protovers=1.1
  （通告里没有 pw 字段——见二之二第 3 条，不能据此推断密码状态）
46A1ECA53641@iMacX._raop._tcp.local.  et=0,3,5  cn=0,1,2,3  md=0,1,2  tp=UDP
```

判定依据：请求**形状无关**——我们自己的帧、Apple 的 UA、`AirPlay/460.1`、`AppleTV6,2/11.1` 全部同样 403；连只读的 `GET /` 也被拒。这不是协商失败（协商失败只拒某一步），而是接收端在授权之前拒绝一切。设备可达、服务在广播、身份在通告里，缺的是 Mac 侧的许可。

### 二之二：补做的一组对照实验（用户反馈「Mac 一直允许投屏，只是设了密码」之后）

原先那条 `POST /pair-setup (empty)` 不能作为证据：空 body 本来就不合法，接收端有权直接拒。补发一帧符合规范的 pair-setup M1（`Method=0x00, Sequence=0x01` 的 TLV8），并做了正对照与原始报文检查：

```
POST /pair-setup (M1 TLV)      403 Forbidden  len=0 [不是 TLV8]     ← 规范帧同样被拒，连配对都不开始
GET /                          403  Server: AirTunes/980.77.5  X-Apple-ProcessingTime: 0
OPTIONS * RTSP/1.0             403  Content-Length: 0（无 WWW-Authenticate）
ANNOUNCE rtsp://…/             无响应（连接不再回话）
192.168.0.109:5000             与 :7000 完全一致，十个请求全 403 len=0
正对照 192.168.0.27:5000（中枢自己）  同一工具同一批请求：GET /info 200 plist、pair-setup 200 32B pk、
                              pair-verify 200 96B、OPTIONS 200 —— 十项全 200
```

三条结论：

1. **不是我们的报文格式问题**。`X-Apple-ProcessingTime` / `X-Apple-RequestReceivedTimestamp` 说明 Apple 自己的 `AirTunes/980.77.5` 已经把请求解析完并作出了应用层决定；403 是策略判定，不是协议拒绝。
2. **接收端连配对入口都没开**。配对被拒时正常应当回 `WWW-Authenticate: HAP=…` 或 `FairPlay …` 之类的质询，这里 `Content-Length: 0` 什么也不给，`ANNOUNCE` 干脆不回。也就是说它不是「要密码」，而是「不理这个客户端」。
3. **正对照的边界要说清**：中枢是我们自己写的接收端，宽松是设计使然，所以它只能证明工具与请求形状没有低级错误，不能证明 Apple 的解析器也接受。真正排除格式嫌疑的是第 1 条（Apple 自己解析后判定）。

另外更正一处早先的推断：通告里**没有 `pw` 字段**曾被解读成「不设密码」。用户实际设置了密码，说明 macOS 在这个字段上不写 `pw=false`（对照：中枢明确广播 `pw=false`），缺席既可能是「不要求」也可能是「走另一套准入」。以字段推断密码状态不成立，已作废。

用户侧动作（按可能性排序，都需要在 Mac 上看一眼）：
- 「允许访问」若为**仅当前用户**，非本机 Apple 生态的设备不会拿到配对入口——这与「十项全 403 且无质询」完全吻合；改成**同一网络上的所有人**再试。
- Mac **锁屏或用户会话不活跃**时，接收器会拒绝一切传入请求；解锁并留在前台再试。
- 发起投屏时留意 Mac 屏幕上的允许弹窗 / 四位配对码；若出现配对码，说明准入已放开，剩下的是我们还没实现输入配对码（HAP/SRP 配对），那是另一轮工作。

确认信号：`receiver_probe` 里 `GET /info` 从 403 变 200，且 `POST /pair-setup (M1 TLV)` 开始回 TLV（盐 + SRP 公钥）。

代码侧改动（即便授权后也更有利）：
- `airplay/handshake.rs::read_identity`：先用通告里的 `pk`，只在通告没给身份时才回落到 `POST /pair-setup`。`/pair-setup` 是配对端点，Apple 的接收端把它留给已配对的发送端，把它当唯一来源会丢掉 `/info` 本已允许会话的情况。
- `airplay/control.rs::refusal_hint`：403 附带中文说明与具体设置路径；RAOP 只在**开场 OPTIONS** 上附加提示（`stream/session.rs`），因为后续步骤的 403 是协商问题，不是准入问题——中枢自己的历史（AAC 通告导致全程 403）就是这条边界的证据。

## 三、IPv6 设备无法连接（由产品自己的日志发现）

设备页日志：`AirPlay 2 handshake with fe80:7000: connect to fe80:7000: 不知道这样的主机。(os error 11001)`。

两处叠加：
1. `airplay/discovery.rs` 取 `get_addresses()` 的第一个地址，Mac 同时通告 IPv4 与 `fe80::…`，IPv6 排在前；链路本地地址没有 zone id 就无法连接，而 `mdns_sd` 不带 zone id。
2. `commands/stream.rs::stream_start` 用 `device_id.split(':')` 还原 host/port，IPv6 主机名让第一段变成 `fe80`。

修复：新增 `preferred_address()`（有 IPv4 用 IPv4，否则保留 IPv6）；`stream_start` 改为按 ID 在发现记录里取 `host`/`port`/`mirrors_screen()`，不再解析字符串。

实测（重启发现后 `get_devices`）：两台设备都落到 `192.168.0.109:7000`，不再有 `fe80::` 条目。

## 四、跨机发现（Windows 防火墙）

`firewall.rs` 用 `netsh advfirewall firewall add rule … dir=in action=allow program=<本 exe> profile=any` 添加**按程序**的入站放行，`ShellExecuteW("runas")` 走 UAC，随后轮询规则库确认真的写进去了。同一条规则同时覆盖 mDNS（5353）与 SSDP（1900），所以 DLNA 与 AirPlay 的发现一起恢复。

设备页与媒体投屏页共用同一个 `components/FirewallHelp.tsx`（原来内联在 Dashboard 里的一段 JSX 抽成组件，两处只有文案不同）：AirPlay 空列表时显示「搜不到接收端？」，DLNA 空列表时右侧面板显示「搜不到渲染器？」——放在宽面板而不是 300px 左栏，避免步骤文字被挤成一列窄条。

设备页在 `devices.length === 0` 时显示「搜不到接收端？」面板。实测（清空设备列表后）：

```
badge: 防火墙未放行
buttons: [以管理员身份添加放行规则, 重新扫描]
steps: 4
```

本机显示「未放行」是准确结果：`netsh` 里没有 `target\debug\aerosend.exe` 这条规则（规则是按 exe 路径匹配的），不是误报。UAC 授权流程未点（会在桌面弹权限窗），留给第二台电脑实测。

### 四之二：SSDP 搜索发错了网卡（DLNA 独有的第二个原因）

先排除一半可能：mDNS 侧不需要改。`mdns-sd` 自己就枚举网卡并在每个接口上 `join_multicast_v4`（`service_daemon.rs:690`、`:2532`），所以 AirPlay 的「别的电脑搜不到」只有防火墙与网络隔离这一个原因；DLNA 却有两个。

原来的 `ssdp::search()` 把套接字绑在 `0.0.0.0`，组播的出口交给路由表决定。本机实测就是反例：

```
INTERFACES probed from: [172.19.224.1, 192.168.0.27, 192.168.137.1]
listener saw a 94-byte search arrive from 192.168.137.1:52937   ← 绑 0.0.0.0 时的实际出口
```

`192.168.137.1` 是 Windows 移动热点 / Hyper-V 虚拟交换机地址，`172.19.224.1` 是 WSL/容器网桥，真正连着局域网的是 `192.168.0.27`。也就是说：一台多网卡的电脑上，搜索报文发到了一条没有渲染器的链路上，界面只能显示「没有收到 SSDP 应答」——正好对上「本机能发现、其他电脑发现不了」。

改法：枚举本机 IPv4 网卡（排除环回），**每个地址各绑一个套接字**各发一次 M-SEARCH，同时 `join_multicast_v4` 以便顺带收到设备周期性的 `NOTIFY`；各网卡的收包窗口用线程并行跑（否则 N 张网卡要等 N 个窗口），最后按 USN 合并去重。虚拟网卡不剔除：无法区分「只是存在的 VPN」和「真正挂着桥的 vEthernet」，而多探一张不答应的网卡只损失一个数据报。

实测（`cargo run --release --example ssdp_probe`，同机起一个按真实局域网地址应答的假渲染器）：

```
RESPONDER joined 239.255.255.250 on 172.19.224.1 / 192.168.0.27 / 192.168.137.1
RESPONDER answered a search from 172.19.224.1:55764
RESPONDER answered a search from 192.168.0.27:55765      ← 真实局域网地址确实发出去了
RESPONDER answered a search from 192.168.137.1:55766
SEARCH returned 1 advertisement(s)
  uuid:probe-box::urn:schemas-upnp-org:device:MediaRenderer:1
```

三个出口各自命中（源端口 55764/55765/55766 互不相同，证明不是一张网卡发了三遍），三次应答合并成一台设备——去重也同时得到验证。

同一次运行里还顺带录到本机另一个进程发出的 175 字节搜索，它的源地址同样是 `192.168.137.1`：走错网卡是 Windows 路由表的系统行为，不是这一版代码独有的毛病。

## 五、界面改版实测

验证方式：CDP（WebView2 `--remote-debugging-port=9333`）驱动产品自己的界面，读 DOM 与计算样式，不用源码 grep。

媒体投屏（真实窗口 1013×692）：

```
page padding 32px，layout 300px + 434px
渲染器计数 1，行含图标/名称/地址/播放中徽标/移除
投屏后：slider max=600 disabled=false，位置 0:02 → 暂停 0:03 → 继续 0:05
状态标签 播放中 → 已暂停（class cast-state → cast-state playing）
音量 42%（读自设备 GetVolume，桩返回 42）
标题「测试片段」· 类型徽标「视频」· URI 原样展示
```

进度与状态全部来自设备的 `GetPositionInfo`/`GetTransportInfo`（1 Hz 轮询），不是本机时钟——桩渲染器的时钟被如实显示即为证据。

宽屏（CDP 视口覆写 1600×900）：

```
cast-layout 300px + 940px；cast-sources 447px + 447px（两张来源卡同行）
settings-layout 736px + 320px；aside 单列；无元素溢出
```

设置页：右侧不再是空白，改为「本机编码能力」+「关于」两张卡，数据来自 `get_encoder_status` 的真实探测：

```
ffmpeg …/debug/ffmpeg.exe
x264 可用 · NVIDIA NVENC 缺失 · Intel Quick Sync 缺失
```

NVENC 的「缺失」经复核为真：`ffmpeg -encoders` 列出了 `h264_nvenc`，但按帧实际打开时 `Cannot load nvcuda.dll`（本机手工复现同样报错）。这正是探测坚持「能不能打开」而不是「有没有列出」的原因，也是 `encoder.rs` 里注释记录的老问题。

新安装包的真实窗口（1100×720，`docs/shots/cast-discovery-help.png`）：

```
cast-layout 300px + 440px；左栏仍是「渲染器 0 / 没有收到 SSDP 应答 / 按地址添加」
右侧面板：搜不到渲染器？ + 徽标「防火墙未放行」 + [以管理员身份添加放行规则, 重新扫描] + 4 条步骤
面板框 406×390，溢出元素 0 个，原本的「还没有选择渲染器」空状态被替换
设备页此刻有 3 台 mDNS 设备（MacBookAir10,1、iMacX、AppleTV3,2），因此不显示该面板——只在空列表时出现，符合设计
```

## 六、回归

- `cargo test --release --lib`：本轮 **180 passed / 3 failed**。新增 6 条用例全部通过（`upnp::net` 3 条：网卡筛选、去重、本机枚举；`upnp::ssdp` 3 条：多网卡合并、M-SEARCH 报文、无网卡时的回退）。
- 3 条失败与本轮改动无关，且是环境问题而非回归：`capture::screen` 两条报 `no attached display output`，`capture::liveness` 一条报 `lit: 0`——此刻 DXGI 在这台机器上报不出任何显示器（显卡输出进入省电状态）。改动仅涉及 `upnp/net.rs`、`upnp/ssdp.rs`、`Cargo.toml`，未触碰采集代码。显示器唤醒后需复跑确认。
- `npx tsc --noEmit`：通过。
- `cargo check --release --lib`：通过（含另一会话正在并行编写的 `capture/gdi.rs`）。
- 桩渲染器：`.probe/stub-renderer.mjs`（UPnP 描述 + AVT/RC SOAP），驱动脚本 `.probe/cast-ui.mjs`、`.probe/cast-wide.mjs`；SSDP 逐网卡实测脚本 `.probe/nic-pick.cjs`、`src-tauri/examples/ssdp_probe.rs`。
- 构建限制（如实记录）：本轮安装包改用独立 `CARGO_TARGET_DIR` 产出。原因是另一会话正在同一仓库上运行 `tauri dev` 与 release 实例，`target\release\aerosend.exe` 被进程占用（`failed to remove file … 拒绝访问 (os error 5)`）、1420 端口也被占用；两次构建因此失败，不是代码问题。该安装包里同时包含那一版尚未完成的扩展屏采集改动。

## 七、仍未解决

1. Mac 放开访问前，镜像与音频都进不去；这是接收端的准入，不是协议缺陷。本轮结束前再次探测（`receiver_probe 192.168.0.109:7000`）九种请求**仍然全部 403**，`8053` 端口连 TCP 都握不上——说明 Mac 侧的「允许访问」到现在还没改，或接收器已被关掉。改好后信号是 `GET /info` 从 403 变 200。
2. 即便放开，Apple 硬件的 RAOP 音频仍可能失败：`et=0,3,5` 指向 FairPlay/校验类加密，我们目前发明文 L16；这是结构性缺口，需要单独一轮。
3. 第二台电脑的防火墙规则需要用户点一次「以管理员身份添加放行规则」，UAC 流程未在本机实点。
4. `docs/AirPlay_的接收端.md`（18.7 万行导出的会话记录）在仓库里未跟踪，体积异常，建议移出仓库；本次未改动它。
5. ~~媒体投屏页新增的「搜不到渲染器？」面板~~ 已改为实测通过，见第五节末。
6. `firewall_status` 在纯浏览器里读不到（没有 Tauri IPC），所以面板此时只显示标题而不显示徽标——这是预期的降级，不是缺陷；真机窗口里徽标正常显示「防火墙未放行」。
