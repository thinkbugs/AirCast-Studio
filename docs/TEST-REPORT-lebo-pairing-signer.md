# 乐播 8.4.32：pair-verify 的签名者是谁，以及 13–16 s 收尾时限归到哪一层

日期：2026-11-06。接收端：乐播投屏 X50（192.168.0.37，控制口 52244）。发送端：AeroSend
`target-lebo/release`（私有 `CARGO_TARGET_DIR`，与并行会话的构建隔离）。
本轮新增仪器：`src-tauri/examples/pairing_probe.rs`（一条控制连接、一次交换、多把候选密钥）与用户
授权后的接收端无线 adb（`192.168.0.37:42487`）。

## 1. 结论摘要

1. **乐播确实对 pair-verify 回包做了真签名**——签名密钥不是 `GET /info` 里那把 `pk`，而是
   `POST /pair-setup` 在**请求带 TLV 状态字节**时给出的那 32 字节。空 body 的 `/pair-setup` 被
   `600 Request Body Size Error` 拒掉，这正是此前「它签名的不是它公布的密钥」这一判断只能走到
   「无法验签」的原因：候选密钥只有一把，而那把问错了地方。
2. 验签成功后**镜像仍在前缀分帧下于 ~15 s 结束**：签名/配对不是收尾时限的 owning layer。
3. 收尾时限锚在**会话开始**，不锚在**画面开始**（两组数据里画面分别在 0.5 s 与 12 s 起跑，会话仍
   都在 15–16 s 结束）。
4. 接收端侧的两条取证路线本轮都被否证：HONOR Android 15 不让 shell 读 app 日志（`logcat` 可读字节
   恒为 0），而每 2 s 一次的 `screencap` 会在 6 次内把无线 adb 链路打到 `offline`。墙上画面的判定
   本轮仍未拿到。

## 2. 签名者是哪个端点给的（pairing_probe）

`pairing_probe <host:port>` 走发送端自己的顺序（`/info` 两种帧法 → 一次 pair-verify）；
`pairing_probe <host:port> wide` 在中间插入 `/pair-setup` 的三种问法。同一连接、同一交换、全部候选
逐一试验，并把解出来的签名字节打出来。

默认序列（`.verify/lebo-pairing-probe-default.log`）：

```text
GET /info HTTP: 200 OK (833 B) | model=AppleTV3,2 srcvers=220.68 pk: 32 bytes 264e3912…e5423f8e
GET /info RTSP: 200 OK (833 B) | pk 同上（两种帧法同源）
POST /pair-verify (M1): 200 OK (96 B)
  GET /info HTTP 264e3912…: does not verify
  GET /info RTSP 264e3912…: does not verify
```

wide 序列（`.verify/lebo-pairing-probe-wide.log`）：

```text
POST /pair-setup empty:        600 Request Body Size Error (0 B)
POST /pair-setup state-only:   200 OK (32 B) | 9b791966…c8970dccd
POST /pair-setup method 6:     200 OK (32 B) | 9b791966…（与上一种同值）
  GET /info HTTP 264e3912…: does not verify
  POST /pair-setup state-only 9b791966…: VERIFIES the signature
  POST /pair-setup method 6   9b791966…: VERIFIES the signature
```

两条结论都带正锚：`/info` 的 `pk` 与 `/pair-setup` 的密钥在同一次交换里被同一份回包判过，一黑一白；
`01 00` 与 `06 01 01 00` 两种 body 拿到同一个值，说明这不是「随机给一把」而是固定端点应答。

**密钥轮换**：跨会话时两把都会变。上面 wide 探测读到的 `/info` pk 是 `264e3912…`；随后一场会话里产品
路径读到的 `/info` pk 是 `232a1476…`、`/pair-setup` 密钥是 `941ae680…`。因此不能缓存，只能每会话现问——
代码里正是这样做的（同一连接、紧挨 pair-verify 之前）。

## 3. 落到产品路径的改动

`read_pairing_identity`（[handshake.rs:1062](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L1062)）
先按原样发空 body（对已应答的接收端一个字节都没变），只有当答案里不含 32 字节密钥时才追问一次
`01 00`。追问命中时打日志，格子自证：

```text
the receiver gave no identity to a bodyless POST /pair-setup; the same question with a state TLV
answered with the key it signs pair-verify with
```

该分支只在兼容开关 `AEROSEND_AP1_PAIRING_KEY=1` 下参与验签决策，默认关闭；`read_identity` 的
`/info`-优先次序不变，因此 iMac / AirReceiver / hub / 当贝 的线上字节不受影响。

带开关的一格（`.verify/lebo-pairing-via-setup.log`，`AEROSEND_MIRROR_FRAMING=prefixed`，25 s）：

```text
10:24:04.030 INFO … does not verify against the only key it offered, the one it handed over on /info
                  candidate_key=232a1476…
10:24:04.572 INFO the receiver gave no identity to a bodyless POST /pair-setup; …
10:24:04.573 INFO asked POST /pair-setup for the pairing identity pairing_key=941ae680…
10:24:04.578 INFO the receiver signs its pair-verify reply with the identity from POST /pair-setup,
                  not the one it advertised in /info: this receiver does run a verifiable pairing stack
10:24:04.712 INFO pair-verify verified against the key the receiver advertised: …
10:24:21.682 WARN mirror video write failed: … (os error 10053)
         Mirroring session ended: 126 frames captured, 123 pictures sent, 0 stalled at the socket
```

会话从 pair-verify 完成（04.58 s）到被切断（21.68 s）共 17.1 s，媒体从 06.2 s 起连续 123 帧无丢帧。
**验签改变结局了吗：没有。** 时限照旧。

## 4. 13–16 s 时限归层

| 证据 | 画面起跑 | 会话结束 | 结束−画面 | 结束−会话 |
| --- | --- | --- | --- | --- |
| `.verify/lebo-ap2-smallidr.log`（852x480@15，首图 14895 B） | ~0.5 s | 16.0 s | 15.5 s | ~15.6 s |
| `.verify/lebo-pairing-via-setup.log`（1920x1080@15，验签通过） | 6.2 s | 21.7 s | 15.5 s | 17.1 s |
| 静态桌面的对照场（`.verify/lebo-wall/sender.log`） | 12 s | 15 s | 3 s | 15 s |

前两行的「结束−画面」差到 12 倍而「结束−会话」差到 1.5 s 内；第三行画面只有 3 s 也照样在 15 s 收——
时限跟着**会话时钟**走，不跟着媒体走。加上验签后结局不变，可以排除：配对认证、首图尺寸、丢帧、
分帧被拒（前缀分帧已能连发上百帧）。剩下没测过的、且真机 Apple 发送端一定发的东西是**镜像音频**
（本轮日志里 `0 audio frames, 0.00 MB audio`）。音频那一格已经排好但没跑成——见 §6。

## 5. 接收端 adb 通道：能做什么、不能做什么

可用（本轮实测）：`adb pair 192.168.0.37:42669` + 从 `adb mdns services` 取 `_adb-tls-connect._tcp`
端口（`42487`）连上；`screencap -p` 出 1.9 MB 正常 PNG；`dumpsys window` 能读出前台是
`com.hpplay.happyplay.aw/.app.MainActivity`；进程 13884 与 `:remote` 14002。

不可用：
- **app 日志**：`logcat -g` 报 `254 KiB consumed, 0 B readable`，`-b main`/`-b system` 输出恒空，
  `dumpsys media.codec` 返回 `Can't find service`（`events` 缓冲可读但只有开机噪声）。
  接收端解码器自己的判词这条路在 HONOR Android 15 上不通。
- **连拍画面**：每 2 s 一次 `exec-out screencap` 跑约 6 次后 `adb devices` 变 `offline`，
  端口随后拒绝连接（`.verify/lebo-wall/` 里 `size=0` 的那几张即此）。判定画面必须**低频取样**
  或改用 `screenrecord` 一次录完再拉。

## 6. 未完成

- **带镜像音频的一格**（`AEROSEND_E2E_AUDIO=1` + 前缀分帧 + `AEROSEND_AP1_PAIRING_KEY=1`）：
  跑到握手时 `52244` 变成 `connected, no answer`（乐播 AirPlay 服务在几场会话后进入静默），未出结果。
  ——本条已在 §8 补跑完毕（含 60 s 上限的两臂对照），假设证伪，留此仅作时间线。
- **墙上画面判定**：需要 乐播 投屏页在前台 + 低频 `screencap`（或 `screenrecord`）。
- **无线 adb 需要用户重新给端口**：`42487` 已不再监听，`adb mdns services` 也列不出服务。

## 7. 回归与自测

`cargo test --lib`（`CARGO_TARGET_DIR=target-lebo`）：**410 passed / 0 failed / 6 ignored**（改签名前后各一次）。
中途一次 `commands::stream::tests::a_port_with_nothing_behind_it_is_reported_as_refused` 失败，单测复跑
通过、整套复跑 410 全绿——该用例依赖本机回口立即回 RST，属既有真实 socket 竞态（同日
`upnp::media_server::tests::serves_a_ranged_read_over_the_real_socket_and_counts_bytes` 出现过同类一次
性抖动），与本轮改动无关。

构建产物核对：`mirror_e2e.exe` 3,244,032 B（17:54）→ 3,250,176 B（18:23，验签回退）→ 3,254,272 B
（18:35，音频问句开关）；`pairing_probe.exe` 873,984 B。日志引用的都是当时构建的新 exe。

## 8. 追加假设与其被证伪：会话存活时长与「问过 stream 96」无关

先记录错误结论怎么来的，因为它是这轮唯一的方法学教训。

第一轮对照（下表左四行）里，三格问过 stream 96 的都活到了运行上限，四格没问的都在 15–16 s 被切断，
看起来是干净的单变量结果。**但三格问过的运行上限是 25 s，四格没问的上限是 16–25 s**——被 25 s 截断的
观测只能区分「<25 s 死」与「≥25 s 死」，而会话时长的真实分布正好横跨这条线。也就是说那张表比的是
**截断点**，不是**结局**；同一天上午的 `lebo-ap2-prefixed.log`（25 s 上限、没问过 stream 96）本来就
活到了 `TEARDOWN 200`，是这条反例我当时没算进来。

于是把两臂都放到 60 s 上限重跑（下表右两行，同一构建、同一端口、间隔 78 s）：

| arm | 运行上限 | pair-verify → 媒体被切断 | 结束方式 | 日志 |
| --- | --- | --- | --- | --- |
| 问过（`AEROSEND_E2E_AUDIO=1`） | 25 s | 未切断（24.6 s 时我方 TEARDOWN → `200 OK`） | 我方到点 | `lebo-prefixed-audio.log` |
| 问过（同上复测） | 25 s | 未切断（23.7 s → `200 OK`） | 我方到点 | `lebo-ab-audio-rep2.log` |
| 只问不宣称（`AEROSEND_AP1_ASK_AUDIO=1`） | 25 s | 未切断（22.8 s 我方到点，对端先关控制口） | 我方到点 | `lebo-ab-askaudio.log` |
| **只问不宣称** | **60 s** | **31.6 s** | 对端切断 `10054` | `lebo-ab-askaudio-60s.log` |
| **不问** | **60 s** | **15.7 s** | 对端切断 `10054` | `lebo-ab-noaudio-60s.log` |
| 不问 | 60 s | 20.0 s | 对端切断 `10054` | `lebo-clear-prefixed-60s.log` |
| 不问 | 60 s | 33.0 s | 对端切断 `10054` | `lebo-ap2-prefixed-60s.log` |
| 不问 | 25 s | 16.4 s | 对端切断 `10053` | `lebo-ab-noaudio-newbin.log` |
| 不问 | 25 s | 未切断（我方 25 s 到点 `TEARDOWN 200`） | 我方到点 | `lebo-ap2-prefixed.log` |
| 不问 | 20 s | 15.5 s | 对端切断 `10053` | `lebo-pairing-via-setup.log` |

60 s 上限的两格是最接近的一对：问过 31.6 s、不问 15.7 s——两臂都死了，且「不问」臂已有的三格是
15.7 / 20.0 / 33.0 s，跨度与问过臂重叠。**假设证伪。**正确的表述是：**乐播的前缀分帧会话存活时长是
一个 15–35 s 的宽带（中位数约 20 s），不是 15 s 的定值，也不由「是否问过音频流」决定**；此前报告里
「卡在 13–16 s」是若干次 16–25 s 短上限运行落在同一段尾巴上的取样效果。

代码侧保留的分离是有用的仪器（不是修复）：`MirrorSession::open_with` 新增 `audio_carried: bool`，
把「问 stream 96」和「在 AirPlay 2 的 SETUP 里宣称本会话带音频」拆成两个独立问题（此前一处
`audio_control_port.is_some()` 同时决定两者）。`AEROSEND_AP1_ASK_AUDIO=1` 只把问句放上线路、不宣称
带音频，日志自证：

```text
asking for the mirrored audio stream although this session carries none: the question is on the wire,
its answer is not expected (AEROSEND_AP1_ASK_AUDIO)
```

默认关闭：`settings.audio=false` 且不开关时线上字节与改前一致；`settings.audio=true` 时 AP2 的
`audio:` 仍为 `true`，iMac / hub 的既有会话不受影响。410 单测全绿。

## 9. 结论：时限不是画面的根因，#64 的表述需要改

两件事合起来看：

1. 上面已证——会话时长是宽带，与音频问句无关，把它当作「最后一个障碍」是错的。
2. 2026-11-05 的眼睛已经判过更长的会话：那几格**音频端口都协商上了**（38247/48735、44873/43533），
   跑到 130 s 与 25–99 s、`0 stalled`、`TEARDOWN 200`，屏幕上仍是「正在投屏、无画面」。

所以「活得更久」在这台接收端上已经被观测过并且是黑屏。#64 的正解不是「修好 15 s 时限」，
而是：**前缀分帧 + 已验签配对 + 长会话都到手了，画面这一层仍未破**，剩下两条都不是协议变量——
低频取样的墙上画面复核（#94）与它自己的 **FairPlay 设备密钥**边界（需要授权材料）。

## 10. 下一步（按优先级）

1. #94：接收端 adb 重新给端口后，用**低频**取样（`screenrecord --time-limit 60` 单次 pull，或 ≥4 s
   间隔）判画面，别把链路打回 offline；同一格把 `AEROSEND_MIRROR_FRAMING=prefixed` + 60 s 上限固定。
2. 若仍黑：协议侧格子视为跑完，转 FairPlay 设备密钥授权边界；在此之前不要再往时限/分帧/密钥推导上
   加变量。
3. #92 的 >65391 B 整帧丢弃仍是独立缺陷（本轮首图 147,996 / 165,902 / 150,299 / 148,327 B 都记
   `1 left as several records`，即走了拆包路径，与时限无关）。→ 已在 §12 落定：范围比原先记的窄，
   且不是乐播的根因。

## 11. 本机接收端抓到了一场真 iPhone 会话：Apple 自报字段的权威清单

`.verify/lebo-receiver-dump.txt` 是自家接收端（`192.168.0.27:5000`，即 AirCast Studio）的原始转储，
里面除了早上 `127.0.0.1` 上我们自己探测的 `ANNOUNCE`，还有一段**远端 Apple 发送端**的完整会话：
`User-Agent: AirPlay/620.8.2`、`model=iPhone9,2`、`osVersion=15.8.8`、`osBuildVersion=19H422`、
`sourceVersion=620.8.2`。这是逐字节的线上报文，不是任何博客的字段表——#89/#90 的兼容取值应当以它为准。
解码用 `.verify/bplist-dump.cjs <transcript> '^SETUP'`。

**请求顺序**（同一连接）：`OPTIONS *`（带 `Client:` 头）→ `GET /info`（`X-Apple-ProtocolVersion: 1` +
70 字节 plist）→ `POST /pair-setup`（32 字节）→ `POST /pair-verify`（**`X-Apple-PD: 1` +
`X-Apple-AbsoluteTime`**）→ `POST /fp-setup`（**`X-Apple-ET: 32`**，16→164 字节两步）→
`SETUP`（密钥+身份）→ `SETUP`（视频流）→ `SETUP`（音频流）→ `RECORD` → `SET_PARAMETER` →
`TEARDOWN`，其间夹 `POST /feedback` 221 次（空 body，周期上报）。

**第一条 SETUP（571 B，密钥与身份）字段**：`et=32`、`ekey`（**72 字节，本身是 `FPLY` 信封：
`46504c59 01020100 0000003c 00000000` + 48 字节 + 16 字节**）、`eiv`（16 B）、`timingProtocol="NTP"`、
`timingPort`（53103 / 51781，随会话变的临时口）、`sessionUUID`（每场一个 UUID）、
`isScreenMirroringSession=true`、`diagnosticsAndUsage=true`、`osName="iPhone OS"`、`osVersion`、
`osBuildVersion`、`sourceVersion`、`internalBuild=false`、`deviceID="84:41:67:2C:33:ED"`、
`model`、`name="iPhone"`、`macAddress="92:D2:4B:5B:24:C3"`。
两条值得单独记下：**没有 `statusFlags`**（我们的密钥 SETUP 会带 `statusFlags=0`）；
`deviceID` 是 Wi‑Fi MAC（大写十六进制），`macAddress` 是另一串本地管理口地址，**两者不是一把**。

**第二条 SETUP（204 B，视频流）字段**：`streams:[{ type=110, streamConnectionID=<u64>, latencyMs=100,
timestampInfo:[{name="SubSu"},{name="BePxT"},{name="AfPxT"},{name="BefEn"},{name="EmEnc"}] }]`——
不带密钥、不带镜像标志，且**声明了五个时间线取样点**（submit / before-pixel / after-pixel /
before-encode / encode-ms）。我们这一格从来不发 `timestampInfo` 与 `latencyMs`。

**第三条 SETUP（278 B，镜像音频流）字段**：`streams:[{ type=96, controlPort=49591, sr=44100,
spf=480, ct=8, audioFormat=16777216, audioMode="default", latencyMin=0, latencyMax=7497,
redundantAudio=2, supportsDynamicStreamID=true, usingScreen=true, isMedia=true }]`。
这条对 #71/#74 有用：Apple 的镜像音频 SETUP 里 `type` 就是 **96**，和我们问 stream 96 的编号同源，
而它同时声明了 `controlPort`（时钟口）、`spf`、`latencyMin/Max` 与 `redundantAudio`。

**这份转储不能证明的事**：它只记控制面，媒体口的字节不在其中，所以「iPhone 在我们接收端上出过画面」
不由本文件担保；上面所有结论只到**请求形状与字段**这一层。

## 12. #92 落定：64 KB 天花板是我们自己那一档的产物，且不是乐播的根因

**② Apple 超过 64 KB 的关键帧怎么送**：不用「怎么送」——它没有这个上限。记录自己的 128 字节头用
`u32` 声明载荷（本仓库接收端 [receiver/airplay/mirror.rs:613](file:///D:/codeX/AeroSend/src-tauri/src/receiver/airplay/mirror.rs#L613)
按 `header.size: u32`、`MAX_PAYLOAD = 32 MiB` 读取，且**全仓库接收端没有任何一处读 2 字节长度前缀**）。
需要拆包的只有我们自造的 `StreamFraming::Prefixed` 那一档（`u16` 前缀），而密封（ChaCha）+ 前缀的**组合**
才是唯一会撞天花板的路径：一个 sealed frame 是一个原子认证单元，拆不得。所以这条缺陷的可达范围是
「AP2 密封 + 前缀分帧」，产品默认路径不落进去——早上的产品日志自证：

```text
the first picture is 86087 bytes; 1 left as several records, 0 could not fit
the first picture is 82750 bytes; 0 left as several records, 0 could not fit
```

即：**明文/可拆包档的首图 82–86 KB 整帧照样上线、`0 could not fit`、`0 stalled`，乐播仍然收尾**。
所以 #92 不是乐播画面的根因，只是一条测量污染 + 窄范围缺陷。

**③ 污染修掉了**：`write_video` 的 `Ok(false)` 同时表示「接收端不读」和「这一帧塞不进一个密封记录」，
[stream/mirror.rs:791](file:///D:/codeX/AeroSend/src-tauri/src/stream/mirror.rs#L791) 把两者一律记成
`frames_stalled` 并打「The receiver is not taking data」——于一场**从没发出过一个 IDR** 的会话被读成
「接收端把我们饿死了」。现在丢弃单独计数、单独一句 `warn!`（点名该图字节数与 65391 上限），不再动
`frames_stalled`。新增单测
[airplay/mirror.rs:2082](file:///D:/codeX/AeroSend/src-tauri/src/airplay/mirror.rs#L2082)
`a_sealed_picture_too_large_for_a_prefix_is_counted_and_not_queued` 钉住三件事：超上限的密封帧返回
`false` 且计入 `unsplittable`、一个字节都不入队（不 seal-然后-丢，密钥流不前进）、紧随其后的小帧仍以
第一个 nonce 完整上线。`cargo test --lib`：**411 passed / 0 failed**。

**① 还没跑的一格**（小关键帧 + 乐播）：本轮日志已给出更强事实——乐播在**首图整帧上线**的形态下（82 KB、
`0 could not fit`）同样收尾，所以「把关键帧做小」这一格的信息量已经不如 §11 里那几条我们从未发过的字段
（`timestampInfo` / `latencyMs` / `sessionUUID` / `diagnosticsAndUsage`）；但按 §9 的结论，在墙上画面判定
（#94）之前仍然不该再加协议变量。




## 13. 乐播的同意门：历史上所有「字节到了、画面没有」的判定一律作废

本轮用无线 adb（`192.168.0.37:39773`，`ALI-AN00` / Android 15）第一次拿到了接收端墙上的画面。
结论比预想的更靠前：**乐播对镜像请求会弹一个同意框，历史上每一格都是在没人按「允许」的会话上测的。**

### 13.1 门的形状（截图 + 坐标实测）

会话开始约 4–6 s，屏上出现「有一台新设备请求连接您的设备（9S）」，带「允许 / 不允许」两颗按钮，
括号里的秒数每秒减一。蓝色按钮用 `.verify/find-allow.cjs` 从 rgb24 里定位（品牌蓝 rgb(47,132,252)
加形状门限 count≥2000 / solid>0.6 / 100≤w≤400 / 30≤h≤140），横屏坐标实测稳定：

```text
bbox=[1620,930,1771,989]  size=[152,60]  tap=[1696,960]
```

`input tap 1696 960` 之后 2 s 内对话框消失、进入播放器页，所以横屏坐标系的点击是直接可用的
（此前担心的 `user_rotation=1` 换算是多余的）。整帧 YAVG 的锚点也一并量清：
主页面 ≈ 87–95、带同意遮罩 ≈ 52–76、播放器页（视频区全黑）≈ 18–21、桌面启动器 ≈ 157.9。

**这条门把 §9–§12 里所有依赖「画面是黑的」的判定全部作废**：那些会话从没被批准，接收端在倒计
时走完时就关掉了 socket——这正是此前量到的「15–35 s 宽带」。仍然有效的只有控制面状态码
（`603` / `604` / `200 + dataPort`），它们在弹框之前就答完了。

### 13.2 同意之后的三格（每格只动一个变量）

日志时间是 UTC，本地 +8。三格都用 `FRAMING=prefixed`、30 fps、1920x1080，`允许` 在会话 t=5 s 按下。

| 格 | 密钥档 | 日志自证的 cipher | 结局 |
| --- | --- | --- | --- |
| dense 19:32 | 明文 | `cleartext: … not the factory certificate` | 进播放器，视频区 18.29，首图后 **13.0 s** 10054 |
| forcekey 19:36 | `AEROSEND_AP1_FORCE_KEY=1` | `cleartext: the receiver refused the key material…` | **作废**：开关没走到加密 |
| announce 19:38 | `AEROSEND_AP1_ANNOUNCE=1` | `announced: the AES key wrapped under the AirPlay public key…` | 同样进播放器、同样 13 s 收尾 |

第二格的作废要写清楚，因为它是一次「先证明被测代码路径真的跑了」的教训：`FORCE_KEY` 只把
`unencrypted` 置为 false（[handshake.rs:513](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L513)），
而带 `ekey` 的 stream SETUP 被拒后 [handshake.rs:646](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L646)
又把 `encrypted` 置回 false——乐播在这条路上先拒密钥（`603`）再收流，所以「FairPlay 派生密钥」
这一格用这个开关**打不出来**；能打出加密会话的是 ANNOUNCE 那一格，它跑了，结局不变。

第三格在 t=5 s 没有弹框（`VOID: no consent dialog`），但 SurfaceFlinger 显示会话已经落在
`com.hpplay.sdk.sink.business.BusinessActivity` 的播放器里，所以批准状态沿用了上一场，判定成立。

### 13.3 黑屏不是截屏看不见：合成器与解码器两侧的证据

播放器页的黑有两种可能：接收端解不出画面，或者 `screencap` 拍不到那块视频表面。用两条 adb 取证分开：

```text
Layer [13030] SurfaceView[com.hpplay.happyplay.aw/…]#13030            ← 在层树里
Layer [13031] SurfaceView[…BusinessActivity](BLAST)#13031             ← 在层树里
- Output Layer …(Background for SurfaceView[…BusinessActivity]#13032)  ← 参与合成的只有它
      hwc: layer=0x08b49 composition=SOLID_COLOR (3)                   ← 而且是一色填充
- Output Layer …(com.hpplay.happyplay.aw/…BusinessActivity#13025)      ← 应用自己的 UI
```

两块视频层出现在层树中，却**不在 Output Layer 列表里**——它们从来没有可提交的 buffer；参与合成的
只有那块 `SOLID_COLOR` 的背景（就是屏幕上的黑）。缓冲列表里属于这个 Activity 的只有
`VRI[BusinessActivity]#4 … w/h:1200x2522 … RGBA_8888_UBWC`，没有任何 YUV/视频格式缓冲。

解码器侧同样干净：`dumpsys media.metrics` 里 uid 10263（`pm list packages -U` 确认为
`com.hpplay.happyplay.aw`）今天一共只有三个 AVC 解码器实例，**没有一个是这三格批准的会话创建的**：

```text
11-06 16:56:44.692 c2.qti.avc.decoder 1920x1080 life=6ms inmax=0 surf=1
11-06 19:21:17.423 c2.qti.avc.decoder 123x118   life=3ms inmax=0 surf=1
11-06 19:28:31.558 c2.qti.avc.decoder 1920x1080 life=3ms inmax=0 surf=1
```

那三个也是「建了就丢、一个输入字节都没喂进去」（`used-max-input-size=0`、存活 3–6 ms），
更像一次能力探测而不是解码。

**所以本轮的判定是：乐播在批准之后仍然从未把这条流交给解码器。** 黑屏是真的没有一帧被渲染，
不是采集盲区；而失败点在我们的记录进入它的解包/解析层之前——密钥（明文 / ANNOUNCE 密钥）与
分帧（前缀）都不是根因。

一处如实记下、没有解释的观测：播放器页自己的速率计数是 50.5 KB/S → 28.2 KB/S，而我们当时按
1.5–4.0 Mbps（约 190–500 KB/s）在发。这个计数到底统计的是收到的字节、解析出的字节还是平滑后的
均值，本轮没有证据，不做结论。

### 13.4 这一轮之后剩下的发送端变量

§11 那张 iPhone 逐字节清单里的字段，我们一个都没发过：视频流 SETUP 的 `latencyMs=100` 与
`timestampInfo` 五段取样点、密钥 SETUP 的 `sessionUUID` / `diagnosticsAndUsage` / 身份字段
（`osName`/`osVersion`/`osBuildVersion`/`sourceVersion`/`internalBuild`/`deviceID`/`model`/`name`/
`macAddress`）以及**不带** `statusFlags`。既然接收端连解码器都没起，下一步就只剩「它读的那份流
描述里有没有它流水线必需的字段」这一格，即 #95：默认关闭的兼容档 + 一格实测。

### 13.5 本轮新增的工具

- [`.verify/find-allow.cjs`](file:///D:/codeX/AeroSend/.verify/find-allow.cjs)：从 rgb24 帧里定位「允许」按钮并给出点击坐标。
- [`.verify/consent-cell-dense.sh`](file:///D:/codeX/AeroSend/.verify/consent-cell-dense.sh)：t=5 s 批准，之后每 4 s 采样，视频区与整帧分开量 YAVG。
- [`.verify/consent-cell-env.sh`](file:///D:/codeX/AeroSend/.verify/consent-cell-env.sh)：一格一个变量的通用同意门执行器（`FRAMING` / `EXTRA_ENV` / `TAG`），
  并在 t=12、t=20 附带 `dumpsys SurfaceFlinger` 取证；没走到弹框会打印 `VOID:`。
- 解码器探针：`pm list packages -U` 取 uid，`dumpsys media.metrics` 过滤 `{codec, …(uid, 0, uid)}`，
  看 `lifetimeMs` / `used-max-input-size` / `set-surface-count`。

## 14. iPhone 字段格实测：流描述照 Apple 发出去，乐播仍然不起解码器；`603` 与字段无关

§13 之后只剩一个发送端变量：§11 那张逐字节清单里的字段。本轮把它做成一个默认关闭的开关
`AEROSEND_AP1_APPLE_FIELDS=1`（[identity.rs::AppleFields](file:///D:/codeX/AeroSend/src-tauri/src/airplay/identity.rs#L152)），
并把三个 SETUP 体的构造抽成纯函数——
`key_setup_body` / `video_stream_entry` / `audio_stream_entry`
（[handshake.rs:1814](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L1814)）——
因为会话日志只能证明「开关在 force」，证明不了「哪些字段上了网」。两条新单测分别钉住
**关 = 与开关存在之前逐字相同**（`statusFlags=0`、无 `sessionUUID`、视频流无 `latencyMs`/`timestampInfo`、
音频流无 `sr`/`audioFormat`）与 **开 = 捕获到的那一份**（无 `statusFlags`、`osName="iPhone OS"`、
`latencyMs=100`、五段 `["SubSu","BePxT","AfPxT","BefEn","EmEnc"]`、`redundantAudio=2`）。
`cargo test --lib`：**414 passed / 0 failed**（411 → 414）。

**格 1（只开字段，明文 + 前缀，19:47，允许 t=5 s）**：开关的 warn 自证在场，视频流 SETUP 带着
`latencyMs=100` 与五段 `timestampInfo` 上线（这条请求必然上了网：`dataPort` 回来了、画面开始发）。
结局与 §13 完全一致——进播放器、视频区 YAVG 18.1、`sf-12`/`sf-20` 里 `SurfaceView` 仍不进 Output Layer、
首图后 **17.5 s** 收到 10054。

**这一格有一个必须写出来的空转**：明文会话根本不发密钥 SETUP
（[handshake.rs:549](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L549) 在 `unencrypted` 时把 `keys`
置为 `None`，`setup_keys` 不被调用），所以 §11 里那批**身份字段（`sessionUUID` / `osName` / `deviceID` /
`macAddress` / `diagnosticsAndUsage`）当时一个都没发出去**。「开关在 force」不等于「代码路径跑了」，
这是本轮第二次撞上它，也是把构造函数抽出来的直接理由。

**格 2（`AEROSEND_AP1_FORCE_KEY=1` + 字段，19:54，允许 t=5 s）**：让会话带上密钥 SETUP，把 Apple 形态的
身份字段真正推上线，同时**不发** `statusFlags`。接收端的答复仍然是

```text
WARN aerosend::airplay::handshake: the key SETUP was refused (SETUP (keys) was refused:
603 Handshake Auth Error); naming the key material in the stream SETUP instead
INFO aerosend::airplay::handshake: AirPlay 1 mirror cipher: cleartext: the receiver refused
the key material in a SETUP of its own and in the stream SETUP
```

折叠进 stream SETUP 的同一份材料同样被拒，会话回到明文，首图后 **10.8 s** 收到 10054。
**所以 `603` 不是「请求少了 Apple 的字段」——它是给一场未认证会话的答复**，与 §11 的读法一致；
把 iPhone 的自报字段补齐并不能打开密钥通路。

**发送端变量清单到此打完**：分帧（裸 / 前缀）、密钥（明文 / ANNOUNCE 包装的 AES 密钥）、
NAL 拼写（AVCC / Annex-B）、超大 IDR 的拆包、流描述字段（`latencyMs` + `timestampInfo`）、
以及 Apple 形态的密钥 SETUP——六种各自一格，全部落在同一个终点：**接收端不创建解码器、
视频层永远没有 buffer**。剩下的不是我们能发什么字节，而是它自己的认证与 FairPlay 设备密钥边界
（#64 的原表述到此可以定稿）。

**工具更新**：`.verify/consent-cell-env.sh` 现在在每格结束时自带解码器取证
（`dumpsys media.metrics` 里 uid 10263 的 AVC 实例、`lifetimeMs`、`used-max-input-size`），
「画面没出」与「解码器没起」从此在同一份输出里分开。

**本轮没有做的**：默认路径的活体回归（#66）。这条兼容腿只由「默认分支逐字未变」与 414 条单测担保，
hub / iMac / AirReceiver / 当贝 的实际会话没有重跑。

## 15. 默认路径活体回归（#66 的一部分）：两格都只走一档、不重开；顺手抓到数据报会话自报 0 字节的假证据

§14 末尾欠的那条兼容腿，本轮在有设备的范围内补了一部分。先问「现在网络上到底有谁的接收端在」：
`cargo run --release --example advert_dump -- --seconds 28` 只播报三台——

```text
AirCast Studio._airplay._tcp   192.168.0.27:5000   （pid 33620，D:\codeX\AeroSend\target-lebo\release\aerosend.exe）
PigeonCast_X-Books[AirPlay]    192.168.0.27:7000
X50._airplay._tcp              192.168.0.37:52244  （乐播，本轮不再动）
```

iMac、当贝、hub 这三个已知正常的接收端此刻不在线上，所以 #66 剩下那几格**本轮没有跑**，
不是跑过并且通过。

### 15.1 两格默认路径（不带任何 `AEROSEND_*` 兼容开关）

| 接收端 | 会话 | 换档 | 结果 |
|---|---|---|---|
| AirCast Studio `:5000` | 12:02:56→12:03:15Z | **0 次**：全程没有任何拒答 | 245 帧全部发出、`0 stalled`、`TEARDOWN / answered 200 OK` |
| PigeonCast `:7000` | 12:03:17→12:03:37Z | **1 次，且是已定层的方言步骤** | `SETUP (stream 110)` 回 400 →「asking for the video the legacy way」，媒体转成数据报打到 `:55845`，300 帧发出；收尾 `TEARDOWN` 撞上 10054（接收端先走了） |

判定：放宽到字节流的换档没有让这两台多开一次会话——studio 全程一次请求都没被拒，pigeon 的那一步
是 #59/#60 早就定下来的方言（它不读 stream 110 的描述），而且**只发生一次、在同一条连接上**，
没有出现「换档重开」。

### 15.2 抓到的真问题：数据报会话的自证据是假的

pigeon 那格打印了

```text
the first picture is 0 bytes; 0 left as several records, 0 could not fit one sealed record at all
```

按 §13/§14 的规矩，这一行正是「IDR 到底有没有上网络」的证据，而它说 0 字节。读码确认：
`largest_picture` 只在 `queue_bytes` 的 TCP 分支里累加
（[mirror.rs:985](file:///D:/codeX/AeroSend/src-tauri/src/airplay/mirror.rs#L985)），数据报分支直接
`udp.send` 就返回，所以**每一场数据报会话都自报 0 字节**。这不是乐播的根因，但它是一条会把人
引向「我们的关键帧没上网」这种误判的假证据——正是本轮要避免的那类。

两处改动：计数器提到分支之前，两条方言都累加；日志文案改成「the largest picture **so far**」，
因为它读的是最大值而不是首图大小（原文案本身也是个谎）。给已有的
`a_udp_frame_leaves_as_rtp_with_the_record_inside` 加了一条断言
（`writer.largest_picture == 4`，[mirror.rs:1309](file:///D:/codeX/AeroSend/src-tauri/src/airplay/mirror.rs#L1309)），
这样数据报这一支的累加由单测钉住。`cargo test --lib`：**414 passed / 0 failed**。

改完重跑 studio 那格确认新文案与数字都上了线：

```text
the largest picture so far is 95307 bytes; 0 left as several records, 0 could not fit one sealed record at all
Mirroring session ended: 363 frames captured, 362 pictures sent, 0 stalled at the socket
```

**如实记下这一格的空转**：pigeon 改完没能重跑——第二次连它时 `:7000` 已经 `10061` 拒绝、随后
`TIMEOUT`，接收端撤了服务。所以数据报那支的 0 字节修法目前由单测担保，还没有第二场活体数据报
会话作证。

### 15.3 #66 还欠的

1. iMac / 当贝 / hub / AirReceiver 各投一场，确认日志里只出现一个 rung、无 reopening——需要设备上线。
2. 一场活体数据报会话，确认新的字节数不是 0。

## 16. 认证 × 同意门交叉格：验签通过并且按下允许，仍然不起解码器；顺带查出一件此前没人看过的接收端状态

重查 §3 那格（`.verify/lebo-pairing-via-setup.log`，10:24）发现它跑在同意门被发现**之前**，按 §13 的规矩作废；
而 §13/§14 所有「按下允许」的格子都用默认环境，默认分支不会向 `POST /pair-setup` 取身份，
于是对乐播的 pair-verify **验不过**（[handshake.rs:1251](file:///D:/codeX/AeroSend/src-tauri/src/airplay/handshake.rs#L1251) 那句措辞就是这条），
落成的全是未认证会话。**认证与批准各测了一半，交叉点空着**——本轮补上。

### 16.1 格子与结局

`FRAMING=prefixed EXTRA_ENV='AEROSEND_AP1_PAIRING_KEY=1' bash .verify/consent-cell-env.sh pairverify`
（`mirror_e2e.exe` 20:23 重编译并 stat 过，新文案「largest picture so far」在场即证明跑的是新二进制）

```text
12:24:11.990 INFO the receiver signs its pair-verify reply with the identity from POST /pair-setup,
                   not the one it advertised in /info: this receiver does run a verifiable pairing stack
12:24:12.000 INFO pair-verify verified against the key the receiver advertised: this receiver runs a real pairing stack
12:24:12.208 INFO AirPlay 1 mirror cipher: cleartext: the receiver's answer to the FairPlay select is not
                   the factory certificate, so it holds no shared key
tap 允许 at 1696 960 (t=5s)
live-8:  video-area YAVG=18.09   ← 进播放器，黑
live-12: video-area YAVG=86.74   ← 已退回主页，toast「镜像失败」
live-16: video-area YAVG=111.60  ← 主页
end: hpplay(10263) AVC instances = 2   （19:21:17 / 19:28:31，都是本轮之前的旧实例）
Mirroring session ended: 437 frames captured, 432 pictures sent, 0 stalled at the socket
```

两条锚点都在场（`pair-verify verified` + `tap 允许`），所以这一格是有效的：**认证通过之后，接收端
依旧没有为这场会话创建解码器**，视频层依旧没有 buffer，结局与 §13/§14 的六格同终点——只是这次它
退回主页更快（t≈10 s 已经「镜像失败」），而 socket 到 t=23 s 才断。
（本场首图 84106 B 被拆成两包一次：`1 left as several records`。§12/§13 已经用「整帧未拆包」的格子
证伪过拆包假设，此处如实记下，不另作结论。）

### 16.2 一件此前没查过的接收端状态：乐播自己一直在报「网络错误」

批准页与主页左上角一直是「乐播投屏 ⚠ 网络错误」——翻回 §13 的存档截图（`.verify/consent-fields/ask-5.png`）
同样如此，也就是说**每一格批准态实测都发生在这个状态下**。而手机本身是通的：

```text
ping 8.8.8.8        2 packets, 0% loss, rtt avg 210 ms
ping www.baidu.com  → www.a.shifen.com, 2 packets, 0% loss
dumpsys connectivity WIFI CONNECTED … Capabilities: …INTERNET…&VALIDATED, 0.0.0.0/0 -> 192.168.0.1
                      SSID="河南军地中心", RSSI -65
```

所以「网络错误」不是操作系统没网，而是**乐播 App 自己的云端/账号检查失败**。这恰好落在我们剩下的
唯一一类无法从发送端触及的边界上：它自己的服务状态。同一时刻在 LAN 上发 `M-SEARCH upnp:rootdevice`
只回本机 Windows 的 `UPnP-Device-Host`，**乐播没有播报 DLNA 渲染器**，所以这条腿此刻也走不通。

必须说清楚的界限：这一节是**观测**，不是根因判定。「网络错误」也可能只是乐播远程投屏/账号功能的
装饰性提示，与局域网镜像无关；本轮没有证据把它和「解码器不起」连起来。

### 16.3 于是「乐播是不是打不通」现在有三个可执行的判决，按成本排

1. **iPhone 对照格（成本最低、最决定性）**：同一台手机、同一个状态下让真 iPhone 投一次。
   iPhone 有画面 = 差异仍在发送端（且只剩 FairPlay 设备密钥一类我们拿不到的材料）；
   iPhone 也「镜像失败」= 此刻这台接收端自己坏了/被服务状态挡住，与我们无关，历史判定全部按此归档。
2. **消掉「网络错误」再重跑 §16 那一格**：登录乐播或换一台网络正常的乐播（电视端乐播亦可）。
3. 若 1 显示 iPhone 能投、而 2 之后我们仍不能投，才把结论定成「不兼容乐播 AirPlay 镜像」，
   产品侧写明改用系统镜像 / 自家接收端 / DLNA，而不是继续调发送端字节。
