# 乐播投屏 8.4.32：发送端自报身份差分格 验证报告

- 日期：2026-11-06
- 需求原文：「乐播已经重启，他的版本号是 8.4.32. 关于各种接收端一直卡住的问题，我有一个思路给你参考下。（仅作兼容，不要影响现有的东西）」，附 `aircast.md`：AirPlay 没有发送端身份证明，接收端只能看到自报字段，最快的定位办法是把 iPhone 的真实会话抓下来做差分重放
- 后续授权：「iPhone 已经投给 AirCast Studio，乐播的投屏页已经开到前台。其他交给你打透。」
- 被测构建：`D:\codeX\AeroSend\target-lebo\release\examples\mirror_e2e.exe`（同一次 `cargo build --release` 产物，A/B 两跑只用同一 exe + 不同环境变量）
- 机器：i9-14900KF / RTX 5080 / 96 GB / Win11 26200，局域网本机 192.168.0.27
- 对端：乐播投屏 X50，`192.168.0.37:52244`（`_airplay._tcp` TXT `model=AppleTV3,1 srcvers=220.68 features=0x5A7FFFF7,0x1E vv=2 pw=0 rhd=2.1.0.0 devicemac=36:ad:e4:e8:5b:c5`），投屏页在前台

## 1. 结论

分层给结论，每一层的证据强度不一样。

**开关本身（已证明）**：`AEROSEND_AP1_IDENTITY=1` 在网络上只改三样东西——`User-Agent` 由 `AirPlay/320.20` 换成 iPhone 的 `AirPlay/620.8.2`，每条请求多出 `DACP-ID`（8 字节大写十六进制）和 `Active-Remote`（十进制）。控制腿 7 条请求逐条比对，body 除了每次都不同的会话随机数（pair-verify 密钥材料、fp-setup 挑战、`streamConnectionID`）没有任何变化。详见 §6。

**测量本身（已证明，并且推翻了我先前一次判读）**：换档重开撞上了接收端"刚结束一场、还不接新控制连接"的窗口。并发 OPTIONS 探针实测：乐播在 RST 之后约 2 秒内拒绝我们自己的新连接，而同一时刻另一条独立连接却能正常问答——所以那不是"接收端不收这一档媒体"，是我们问错了时机。修掉这个窗口（[`stream/mirror.rs` 的 `reopen`](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs#L208)，只对"被拒的 connect"重试，最多 4 次、间隔 700 ms）之后，两档媒体第一次都被真正问到过。详见 §7。

**身份对乐播的效果（已判定：没有）**。下面这张表是先前那对"换档跑"的格子，它看着像证据，其实两个臂差的不是变量：

| 时刻（UTC） | 变量 | 裸记录档 | 带长度前缀档 |
| --- | --- | --- | --- |
| 09:05:45–09:05:50 | 关 | 10 张图 / 0.9 s 后被 RST | 16 张图 / 2.4 s 后被 RST，报「每一种媒体格式都失败」 |
| 09:07:24–09:07:36 | 关（复测） | 50 张图 / 7.4 s 后被 RST | 1 张图 / 1.6 s 后被 RST，报「每一种媒体格式都失败」 |
| 09:06:47–09:07:07 | **开** | 29 张图 / 1.5 s 后被 RST | 191 张图 / 13.2 s，会话一直活着；最后是发送端自己的 20 秒探测时限结束它，`TEARDOWN / answered 200 OK` |

"开"的那一格撑得久，是因为它的带长度前缀档前面已经跑过一场裸记录；"关"的两格断得快，是同一位置的第二次。把这条混淆拿掉的做法是只跑一档、不换档：`AEROSEND_MIRROR_FRAMING=prefixed`，背靠背两跑，同一台乐播、同一个 20 秒、只差那一个环境变量。

| 时刻（UTC） | 变量 | 首图 → 被打断 | 图数 |
| --- | --- | --- | --- |
| 09:15:55–09:16:12 | 关 | 09:15:59.074 → 09:16:12.399（10053） | 222 张 / **13.33 s** |
| 09:16:49–09:17:04 | **开** | 09:16:51.143 → 09:17:04.783（10054） | 128 张 / **13.64 s** |

两跑落在同一个位置，相差 0.3 秒。日志：`.verify/lebo-clean-off.log`、`.verify/lebo-clean-on.log`。所以对这个接收端，"把自报身份换成 iPhone 的形状"没有换来任何东西——上一版报告把一次好格子归给了身份，是错的，这里更正。

两臂的会话形状要写清楚，否则下一格会跑错：日志里是 `the receiver's pair-verify reply does not verify against the key it advertised … 走 AirPlay 1` 加 `AirPlay 1 mirror cipher: cleartext: the receiver's answer to the FairPlay select is not the factory certificate`。也就是这一对格子本来就是**明文 + 带长度前缀 + 不发 ANNOUNCE**的裸绑定；`AEROSEND_MIRROR_SEAL=clear` 再钉一次是空转，我差点把它当成一个新变量。

开关本身保留（默认关闭、报文只动 §6 那几行），因为对别的接收端它还是一个可开的兼容位；乐播这一格不再需要它。

**这一轮真正拿到的**：干净的单档设计（每次只跑一档、从不换档，见 §7.4）第一次把这台设备的行为量成了一条能读的带子。

| 档 / 形状 | 封法 | 撑了多久 | 送出的图 |
| --- | --- | --- | --- |
| 裸记录（`FRAMING=bare`） | 明文 | **1.5 s** 后 10053 | 1 张（首图 119 050 B 单条） |
| 带长度前缀，裸绑 | 明文 | 13.33 s / 13.64 s | 222 / 128 张 |
| 带长度前缀，`ANNOUNCE` + 603 + 裸绑 | 明文 | 16.36 s | 250 张 |
| 带长度前缀，`ANNOUNCE` + 603 + 裸绑 | 按公告密钥 AES-CTR | 15.95 s | 353 张 |

读法：**乐播读得懂带长度前缀的记录，读不懂裸记录**（1.5 秒 vs 13 秒以上，同一台、同一状态、不经换档）；而只要分帧对了，它给多久就跟我们发什么无关——身份头、封法、绑定形状全都试过，四个格子都落在 13–16 秒这一条带里，其间字节一直在被吃（`0 stalled at the socket`，最多一场 4.3 MB）。这是"收下"与"解出画面"被分开的意思：传输这一层已经没有可怪的了，剩下的那 13–16 秒更像是它等自己的解码器等不到东西就收摊。唯一的反例是 2026-11-05 那一格：`ANNOUNCE` + 公告密钥封 + 前缀记录跑了 92 秒才被切断（而且那次音频 SETUP 协商成功了，今天同一形状回的是 `604`）。可它跑在**升级前的版本**上（`model` 也从 `AppleTV3,2` 变成 `AppleTV3,1`），所以"新版把耐心调短了"与"这一版不再解这条流"两种解释还没被分开——要分它得把旧版本装回去，这不在发送端手里。

**还剩两件只能由眼睛判定的事**：一是这些窗口里墙上到底有没有画面——本地（UTC+8）17:15:59–17:16:12、17:16:51–17:17:04、17:22:35–17:22:51、17:23:35–17:23:51；二是音频在这一版上仍然只回 `604 Internal Audio Server Error`，所以"有没有声音"这个免眼判据在这台设备上拿不到，不能靠它区分"密钥不对"与"画面载荷不对"。



## 2. 方法：把「差分重放」变成不需要抓包器的一步

用户的思路要求拿到一份真实 iPhone 会话。本机没有网络Tap，也不需要：AirCast Studio 自己的接收端就是那台"抓包器"。加了一个默认关闭的原始报文转储开关 `AEROSEND_RECEIVER_DUMP=<path>`，落在唯一入口 [`Request::read`](file:///D:/codeX/AeroSend/src-tauri/src/receiver/airplay/rtsp.rs#L113) 上，把每一条进来的 RTSP/HTTP 请求（起始行 + 全部头 + 原样 body，非 UTF-8 走 base64）追加到文件；写失败只 `warn!`，不影响会话。

证据链（先证探针本身有效，再用它抓别人）：

| 步骤 | 实测 |
| --- | --- |
| 开关确实生效 | 应用日志 `2026-11-06T08:09:43.936795Z WARN aerosend::receiver::airplay::rtsp: the receiver transcript is writing every incoming request to D:/codeX/AeroSend/.verify/lebo-receiver-dump.txt`（`.verify/app-dump.log:160`，UTC） |
| 转储形状正确 | 自带 3 条锚点请求（OPTIONS / ANNOUNCE / TEARDOWN）在文件头 1-29 行逐条出现，头与 body 都在 |
| 抓到真 iPhone 会话 | 同一文件里 42 个请求块，两条完整 AirPlay 2 镜像会话（`GET /info` → `pair-setup` → `pair-verify`×2 → `fp-setup`×2 → 控制 `SETUP` → `GET /info` → `RECORD` → `SET_PARAMETER volume` → 流 `SETUP` → `POST /feedback` 心跳 → `TEARDOWN`） |

两份 SETUP 的 binary plist 用 `.verify/bplist-dump.cjs` 解成字段表，解析器本身用对象表校验（`.verify/bplist-objects.cjs` 打印 trailer 的 `nObj/offSize/refSize` 和每个对象的 token），避免把解析错误当成 Apple 的行为。

## 3. iPhone 在一个 AirPlay 2 镜像会话里自报了什么

控制通道每一条请求都带这四个头（CSeq 递增，其余一字不变）：

```text
DACP-ID: E84F695E1D2E858C          # 8 字节大写十六进制
Active-Remote: 362498436            # 十进制
User-Agent: AirPlay/620.8.2         # 与 sourceVersion 同一个版本号
X-Apple-ProtocolVersion: 1          # 只在 GET /info 上
```

`POST /pair-verify` 另有 `X-Apple-PD: 1` 与 `X-Apple-AbsoluteTime: 815645520`；两条 `POST /fp-setup` 另有 `X-Apple-ET: 32`。

控制 `SETUP` 的 571 字节 plist（本机解析结果，两条会话字段一致，只换 sessionUUID/timingPort/ekey/eiv）：

| 字段 | iPhone 的值 | 我们当前发的 |
| --- | --- | --- |
| `model` | `iPhone9,2` | `Windows` |
| `name` | `iPhone` | `AeroSend` |
| `sourceVersion` | `620.8.2` | `980.71.1` |
| `osName` | `iPhone OS` | 不发 |
| `osVersion` | `15.8.8` | 不发 |
| `osBuildVersion` | `19H422` | `13F69` |
| `deviceID` | `84:41:67:2C:33:ED` | 随机本机形状 |
| `macAddress` | `92:D2:4B:5B:24:C3` | 同上 |
| `internalBuild` | `false` | 不发 |
| `diagnosticsAndUsage` | `true` | 不发 |
| `timingProtocol` | `NTP` + `timingPort` | 见 §6，与 PTP 规则一起保持不变 |
| `isScreenMirroringSession` | `true` | `true` |
| `ekey` / `eiv` | 72 B FPLY 包 + 16 B | 由密钥腿决定，未改动 |
| `sessionUUID` | 36 字符大写 UUID | 同形状 |

第二条流 `SETUP`（204 B）只有 `streams`：一个 `type=110` 的流、`streamConnectionID`、`latencyMs=100`，和 `timestampInfo` 里五个 5 字符名字（`SubSu` / `BePxT` / `AfPxT` / `BefEn` / `EmEnc`）。

**这次会话没有 `ANNOUNCE`**：iPhone 选中了我们广播的 AirPlay 2 腿。所以对乐播这条 AirPlay 1/ANNOUNCE 世代的腿，SDP 里的自报身份（`o=`/`s=`/`i=`/`a=Tool:`）没有 Apple 的抓包可抄，只能给同形状、可逐字段替换的默认值——这一点在实现里写进了文档注释，不当作已验证事实。

## 4. 开关：默认关闭，只改"接收端被告知是谁"

新增 [`airplay/identity.rs`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/identity.rs)：一个进程级、读一次、带 `warn!` 自证的身份证。

```text
AEROSEND_AP1_IDENTITY=1          # 总开关，不设 = 现有行为逐字节不变
AEROSEND_IDENTITY_UA=AirPlay/620.8.2
AEROSEND_IDENTITY_TOOL=AirPlayX6.2
AEROSEND_IDENTITY_ORIGIN=iPhone
AEROSEND_IDENTITY_SESSION=Public
AEROSEND_IDENTITY_DACP=…         # 不设 = 随机 8 字节大写十六进制
AEROSEND_IDENTITY_ACTIVE_REMOTE=…# 不设 = 随机十进制
```

改动面只有三处，且都过同一个 `OnceLock`：

- [`Control::request`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/control.rs#L347)：开关在时丢掉调用方自己的 `User-Agent`（一条连接只报一个身份），补上 `DACP-ID`/`Active-Remote`；开关不在时头列表原样透传。
- [`Pacer::beat`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/control.rs#L216)：控制心跳用同一个身份，否则会话中途心跳会换一个人说话。
- [`mirror_sdp`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/announce.rs#L70)：只换 `o=`/`s=`/`i=`/`a=Tool:` 四行。

plist 里的 `model`/`name`/`sourceVersion` 本轮**没有**跟着改：乐播的会话腿不走 AP2 控制 SETUP，而这三行是 iMac 已验证路径上的字节，动它们不属于"仅作兼容"。

## 5. 单元测试与"不影响现有"的机器证据

| 检查 | 结果 |
| --- | --- |
| `cargo test --lib`（本轮实测） | 409 passed, 0 failed, 6 ignored，11.57 s |
| `cargo test --tests`（本轮实测） | 5 个集成套件全绿：10 passed, 0 failed, 2 ignored |
| 开关默认关闭 | `identity::current()` 在 `no_identity_is_asked_for_by_default` 下返回 `None`，此时 `Control::request` 的头列表原样透传 |
| ANNOUNCE 只动自报身份四行 | `an_identity_replaces_only_the_lines_that_name_the_sender`：`o=`/`s=`/`i=`/`a=Tool:` 四行不同，`a=rsaaeskey:`/`a=aesiv:`/`m=video`/`m=audio`/`a=framesize` 计数不变 |
| 控制器 id 形状 | `the_generated_controller_ids_keep_the_captured_shape`：`DACP-ID` 16 个大写十六进制字符，`Active-Remote` 为十进制 |
| 换档重开只重试"被拒" | `only_a_refused_connection_is_retried`：裸 `ConnectionRefused` 与被 `handshake` 包过 context 的拒接都算；`ConnectionReset` / `TimedOut` / `BrokenPipe` 都不算，仍按原逻辑交给下一档 |

"不改现有路径"的静态证据：`grep -rn "identity::" src/` 只有三个落点——`airplay/control.rs`（请求头 + 心跳）、`airplay/announce.rs`（SDP 四行）、`airplay/identity.rs` 自身。镜像 plist、编码器、分帧、PTP/NTP、音频腿都没有被这个开关引用，所以 iMac / AirReceiver / hub / 当贝在不设变量时走的仍是原字节。

## 6. 报文级证据：中继转储

`.verify/relay-dump.cjs` 把控制腿原样转发给乐播，同时把发送端→接收端的字节另存一份不加解释的 `.bin`（第一版按空行切块，二进制 body 里也可能出现空行，所以补了按 `Content-Length` 切的原始流）。`.verify/split-requests.cjs` 用 `Content-Length` 复原每条请求，`.verify/bplist-file.cjs` 把 body 解成字段表。

同一 exe、只换环境变量的两跑：

| 项 | 关（1323 B） | 开（1707 B） |
| --- | --- | --- |
| 请求条数 | 7 | 7 |
| `User-Agent` | `AirPlay/320.20` | `AirPlay/620.8.2` |
| `DACP-ID` | 无 | 每条都有，16 位大写十六进制 |
| `Active-Remote` | 无 | 每条都有，十进制 |
| `GET /info` / `RECORD` body | 空 | 空 |
| `pair-verify` ×2 body | 68 B | 68 B，仅密钥材料随机数不同 |
| `fp-setup` M1 body | 16 B | 16 B **完全相同** |
| `fp-setup` M3 body | 164 B | 164 B，仅挑战/响应随机数不同 |
| `SETUP` plist | 149 B，7 个字段 | 149 B，同 7 个字段，仅 `streamConnectionID` 不同 |

字节数差 384 = 7 条请求 ×（`DACP-ID: `+16+CRLF 与 `Active-Remote: `+10+CRLF 共 54，外加 UA 长 1）− 1，那 1 字节是会话号本身随机短了一位。这条算式对上了，说明差异没有溢出到别处。

`SETUP` 的 plist 两跑解析结果逐字段一致（`isScreenMirroringSession` / `statusFlags` / `streams[type=110, streamConnectionID]`），新解析器与已经校验过的 `bplist-dump.cjs` 在同一份字节上输出相同，解析器本身不是变量。

## 7. 一次被测量自身污染的 A/B，以及修好之后重跑的格子

日志都在 `.verify/`，时间戳是 UTC。

### 7.1 先前那一对（A / B）不能算数，原因在发送端

| 格 | 变量 | 当时的记录 |
| --- | --- | --- |
| A `lebo-identity-A.log` 08:42:24 | 开关不设 | 裸记录发出后约 2.3 s 媒体口 10054；换档重连时 `52244` 积极拒绝（10061），第二档根本没被问过 |
| B `lebo-identity-B.log` 08:42:28 | 只有开关设为 1 | 裸记录同样约 2 s 断；换档重连**成功**，带长度前缀的记录发了 8 张图约 4.4 s 后 10053 |
| A2/B2 `lebo-identity-{A2,B2}.log` | 经中继，只为抓字节 | 控制腿正常，媒体腿直连 `SETUP` 里的端口、不经中继，两格都在 `mirror connect 127.0.0.1:xxxxx 积极拒绝`处结束——只用于报文差分，不参与画面判定 |
| A4 08:52:28 | 开关不设（中继之后） | 握手都没开始，OPTIONS 也是 ECONNREFUSED，mDNS 不再播报 X50 |

两条线索把这件事查清了：

1. 关掉我自己那 5 个中继进程（它们各持有一条已建立的控制连接）之后，`52244` 立刻恢复应答。也就是说 A4 那种"整个服务没了"的状态里，有一部分是**我占了它的连接**。
2. `.verify/probe-window.cjs` 与一次投屏并发跑（`lebo-window-off.log` 对 `lebo-pair-A5.log`）：接收端在 08:58:22.173 用 RST 结束媒体，发送端 08:58:24.295 重连被拒（+2.12 s），而同一时刻探针正连着同一个端口正常问答（+9.9 s 起连续应答，与 08:58:22.6 之后重合）。

结论：所谓"第二档被拒"里，至少一部分是我们把重开打在了接收端自己的收尾窗口上，与媒体格式无关。A/B 的差别因此不能归因给身份。

### 7.2 修法与它的边界

[`MirrorStream::reopen`](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs#L208) 只包在"换档后的重开"上：第一次投屏仍走原来的 `run_once`，一个字节的时序都没变。判定条件是错误链里有 `ErrorKind::ConnectionRefused`（[`refused_connection`](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs#L885) 走 `error.chain()`，因为 handshake 已经给它包了 context），别的都原样交回：

- `ConnectionReset` / `BrokenPipe` 是接收端在说话（它已经对这一档表过态），交给原来的 `gone_after_one_miss` 换下一档；
- `TimedOut` 是接收端在慢想（macOS 实测会 15 s 再画），不能烧掉一档。

重试上限 4 次 × 700 ms，每次都在日志里说明"还不接新控制连接"，用尽后额外记一行"这一档根本没被问到"——省得下一次再把时机问题读成协议问题。单元测试 `only_a_refused_connection_is_retried` 同时钉住了"包了 context 的拒接仍算拒接"和"RST/超时不算"。

对已经正常的接收端，这个改动走不到：`reopen` 只包在梯子的第二档以后（[`start`](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs#L152) 的第一档仍直接调 `run_once`，一个时序字节都没变），而换档这件事只发生在"接收端主动结束了上一场会话"之后——一条本来第一档就出画面的路径（iMac、AirReceiver、hub、当贝都是这样验过的）根本不会走到被改的那一行。即使走到了，`reopen` 在"连上了"或"答案是别的错误"时立即原样返回，唯一的新行为是拒接之后多等 700 ms。`cargo test --tests` 里那条端到端会话套件（`test_session_e2e.rs`，1 passed / 4.67 s）在本轮构建上仍然是绿的。

### 7.3 修好之后重跑

| 时刻（UTC） | 变量 | 裸记录 | 带长度前缀 |
| --- | --- | --- | --- |
| `lebo-retry-A.log` 09:05:45 | 关 | 10 张图 / RST | 16 张图 / 2.4 s RST →「每一种媒体格式都失败」 |
| `lebo-retry-B2.log` 09:06:47 | **开** | 29 张图 / RST | **191 张图 / 13.2 s，无中断，`TEARDOWN / answered 200 OK`，由 20 s 探测时限结束** |
| `lebo-retry-A3.log` 09:07:24 | 关（复测） | 50 张图 / RST | 1 张图 / 1.6 s RST →「每一种媒体格式都失败」 |
| `lebo-retry-B3.log` 09:07:45 | 开（复测） | 73 张图 / RST | 换档时 4 次重试共 12.6 s 仍被拒，之后 `52244` 连 OPTIONS 都不应答，mDNS 也不再播报 X50 |

"开"成的那一格里，接收端是第一次没有对带长度前缀的记录动手；失败的那一次复测卡在接收端状态，不是卡在变量本身。要把这一格钉死，需要乐播重新接客后，用 `AEROSEND_MIRROR_FRAMING=prefixed` 单独跑这一档、开关各一次——跳开裸记录档的中断，也就不再依赖换档时机。

### 7.4 单档设计跑完了：那格不是身份的功劳

乐播在 09:15 前后重新可用（`.verify/probe-window.cjs` 连测 4 秒全应答、`no refusal seen`），于是把上面那句话兑现成格子。每次只跑一档、从不换档，因此没有 `reopen`、没有前一场的收尾窗口：前两格之间唯一的不同就是那一个环境变量，后三格是同一套单档设计换别的变量（分帧、绑定形状、封法）。

| 时刻（UTC） | 日志 | 变量 | 首图 → 被打断 | 图数 |
| --- | --- | --- | --- | --- |
| 09:15:55 | `lebo-clean-off.log` | 关 | 09:15:59.074 → 09:16:12.399（10053） | 222 张 / 13.33 s |
| 09:16:49 | `lebo-clean-on.log` | 开 | 09:16:51.143 → 09:17:04.783（10054） | 128 张 / 13.64 s |
| 09:17:40 | `lebo-clean-off-bare.log` | 关，`FRAMING=bare` | 09:17:43.057 → 09:17:44.581（10053） | 1 张 / 1.52 s |
| 09:22:31 | `lebo-clean-bind-clear.log` | 关，补 `ANNOUNCE` + 603 + 裸绑，明文封 | 09:22:35.372 → 09:22:51.735（10054） | 250 张 / 16.36 s |
| 09:23:31 | `lebo-clean-bind-announced.log` | 关，同上但按 ANNOUNCE 交出的密钥封 | 09:23:35.559 → 09:23:51.513（10054） | 353 张 / 15.95 s |

五格连起来读：

1. **身份变量归零**。开关两臂在同一秒位被打断（13.33 s / 13.64 s），图数差是因为发送端自己的抓帧速率不同（末帧率 22.0 vs 10.9 fps），不是接收端多收了一会儿。§1 里那次"191 张 / 13.2 s"的 `TEARDOWN / answered 200 OK` 之所以看起来活着到结束，是它前面压了 6.8 秒握手，让我们自己的 20 秒时限先替它结束了——按 13.3 秒这个基线推，那一格再跑半秒也会断。
2. **媒体分帧的差别是真的**，而且是第一次在无污染的设计下量到：裸记录 1.5 秒、带长度前缀 13.4 秒，同一台乐播、同一个状态。前面那些"接收端不接受这一档"的判定，混了换档时机，都不作数；这一条能作数，因为它不经过换档。
3. **封法与绑定形状都不是这个收尾时限的主人**。两臂的明文格差 0.3 秒；把 2026-11-05 那套跑得最久的形状（`ANNOUNCE` 200 → 带密钥的 `SETUP` 吃 `603 Handshake Auth Error` → 裸 `SETUP` 200 + dataPort）补回来，明文封是 16.36 秒、按公告密钥封是 15.95 秒。四个形状不同的格子落在 13.3–16.4 秒这一条带里，而字节一直在被接收（0 stalled，最多一场 4.3 MB）。音频在这一版上仍然只回 `604 Internal Audio Server Error`，所以"有没有声音"这个免眼判据拿不到。
4. **于是剩下一个很具体的读法**：这是一个与载荷内容无关、与传输无关的**收尾时限**，而裸记录那一格 1.5 秒就死，说明它同时会立刻否掉读不懂的分帧。换句话说这台设备在当前版本上把"收下前缀记录"与"解出画面"两件事分开了，前一件事我们做到了，后一件事它只给了 13–16 秒的耐心。唯一的反例是 2026-11-05 那一格——同一绑定形状、且那次音频 SETUP 也协商上了——跑到 92 秒才被切断，但它跑在**升级前的版本**上，所以"新版把耐心调短了"与"这一版不再解这条流"两种解释还没被分离（要分它得装回旧版本）。
5. **测量过程的两个坎**：`AEROSEND_MIRROR_SEAL=clear` 那一跑（09:17:52，`lebo-clean-off-clear.log`）在 `POST /pair-setup` 上直接 10060，会话没开始；之后 `52244` 只完成 TCP 握手不再作答（`probe-window` 连测 10 秒全 `connected, no answer`，`GET /info` 收 0 字节），约 3 分钟后自己回来了，后面三格都在恢复之后跑的。另外差点把明文封当成新变量——日志里那行 `AirPlay 1 mirror cipher: cleartext` 先回答了它，见上第 3 条。

## 8. 复现步骤

```bash
# 私有 target，避免撞上同一棵树上另一个会话的构建
cd /d/codeX/AeroSend/src-tauri
CARGO_TARGET_DIR=D:/codeX/AeroSend/target-lebo cargo build --release --example mirror_e2e

# 先探针，再跑格子：这台设备每 2–4 场会有一段时间只接 TCP 不作答
node /d/codeX/AeroSend/.verify/probe-window.cjs 192.168.0.37 52244 6

# 单档、明文、身份关 / 开（唯一变量就是最后那个环境变量）
RUST_LOG=info AEROSEND_MIRROR_FRAMING=prefixed \
  ../target-lebo/release/examples/mirror_e2e.exe 192.168.0.37:52244 20 30
RUST_LOG=info AEROSEND_MIRROR_FRAMING=prefixed AEROSEND_AP1_IDENTITY=1 \
  ../target-lebo/release/examples/mirror_e2e.exe 192.168.0.37:52244 20 30

# 报文差分（只为证明开关动了哪几行，不参与画面判定）
# 中继只转控制腿，媒体腿仍直连 SETUP 里的端口，所以这两格不看时长
node .verify/relay-dump.cjs 15023 192.168.0.37 52244 .verify/lebo-wire-off.txt &
# ……然后把发送端指向 127.0.0.1:15023 各跑一次（关/开），换掉输出文件名
RUST_LOG=info ../target-lebo/release/examples/mirror_e2e.exe 127.0.0.1:15023 20 30
node .verify/split-requests.cjs .verify/lebo-wire-off.txt.bin .verify/lebo-wire-on.txt.bin
node .verify/bplist-file.cjs .verify/body-off-5.bin
```

时间戳一律 UTC；`.verify/` 下文件的 mtime 是本地（UTC+8），相差 8 小时。

## 9. 证据文件与本轮改动

- 日志：`.verify/lebo-clean-{off,on,off-bare,bind-clear,bind-announced}.log`（§7.4 五格）、`.verify/lebo-retry-{A,B2,A3,B3}.log`（§7.3，已被 §7.4 取代）、`.verify/lebo-window-off.log`（并发探针，证明那个 2 秒拒接窗口）、`.verify/lebo-wire-{off,on}.txt(+.bin)`（报文差分）、`.verify/lebo-receiver-dump.txt`（23 817 B 的 iPhone 真机会话，§2/§3 的来源）。
- 工具：`.verify/{relay-dump,split-requests,bplist-file,probe-window}.cjs`。
- 代码：新增 [`airplay/identity.rs`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/identity.rs)（默认关闭的身份兼容开关）＋ [`control.rs`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/control.rs) 的两处头列表 ＋ [`announce.rs`](file:///D:/codeX/AeroSend/src-tauri/src/airplay/announce.rs) 的 SDP 四行；[`stream/mirror.rs`](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs) 的 `reopen` / `refused_connection`（本轮唯一进入产品路径的修复）；[`receiver/airplay/rtsp.rs`](file:///D:/codeX/AeroSend/src-tauri/src/receiver/airplay/rtsp.rs) 的 `AEROSEND_RECEIVER_DUMP`。
- 对现有接收端的影响：开关不设 = 报文逐字节同旧；`reopen` 只在第二档以后且只在"connect 被拒"时多等 700 ms；转储开关不设 = 不写文件。测试：`cargo test --lib` 409 passed / 0 failed / 6 ignored，`cargo test --tests` 10 passed / 0 failed / 2 ignored。
- 乐播这一格的下一步（都不在发送端手里）：① 眼睛确认 §1 列出的四个窗口有没有画面；② 要不要装回旧版本，用来分离"新版没耐心"与"新版不解这条流"；③ 若还要在这版上试，剩下唯一的非协议变量是它自己的 FairPlay 设备密钥（授权边界，不是报文边界）。


