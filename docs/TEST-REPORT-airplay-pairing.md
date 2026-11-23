# 测试报告：AirPlay 2 配对（pair-setup / pair-verify）与 macOS 403 的真正原因

日期：2026-11-03　对象：AeroSend（Windows 发送端）→ macOS（192.168.0.109:7000，iMacX）

## 一、结论

| 现象 | 根因 | 本次改动 |
|---|---|---|
| 镜像投屏到 Mac 一律 403 | ① macOS 的接收端对 `GET /info` 按 **User-Agent** 放行：`AeroSend/1.0` → 403（0 字节），`AirPlay/320.20` → 200（1637 字节 plist）。② 过了这一关之后，设了密码的接收端只接受 **HAP 配对**，旧的 pair-verify（68/96/68 字节、临时身份）被拒。 | 控制口统一使用 `AirPlay/320.20`；实现 HAP pair-setup + pair-verify + 控制通道加密；设备页给出配对码输入对话框 |
| 音频投屏到 Mac 403 | 同一台 Mac 的 RAOP（`:5000`）对未配对客户端一律 403，且**不带任何质询头**（`WWW-Authenticate` 等都没有），RAOP 协议本身没有配对这一步 | 不在本轮：设了密码的 Mac 请用「AirPlay 镜」条目投屏并在设置里开启系统声音，音频随镜像会话（stream 96）发送 |
| 旧报告的结论「Mac 没允许这台设备」 | 错误。用户反馈 Mac 一直允许投屏、只是有密码；补做的对照实验也说明 403 是策略判定，不是报文格式问题 | 旧报告已加勘误指向本文件 |

## 二、真机证据（全部来自 192.168.0.109:7000）

### 2.1 User-Agent 是 403 的开关

同一台 Mac、同一个 `GET /info`，只改 User-Agent，交替四次的原始结果：

```
AeroSend/1.0       -> 403 len=0
AirPlay/320.20     -> 200 len=1637
AeroSend/1.0       -> 403 len=0
AirPlay/320.20     -> 200 len=1637
```

改动前 AeroSend 的控制口处处发 `AeroSend/1.0`，所以 `GET /info`、`/pair-verify` 全被拒；改动后 `GET /info` 进入 200，失败点后移到配对（见下），这是修复生效的直接证据。

### 2.2 设了密码的 Mac 必须走 HAP 配对

- 同一连接上先 `POST /pair-pin-start`（200，空 body），再发规范 M1（`Method=0, Seq=1`, `X-Apple-HKP: 3`）：
  **200，409 字节**，TLV 为 `t06序列=1B t02盐=16B t03公钥=255B t03公钥=129B`。
  （384 字节 SRP 公钥按 255+129 分两段，正是 HAP 的续接规则。）
- 另起一条连接直接发 M1：200，9 字节 `Error + BackOff + Sequence`，即「先请求配对码」的拒绝。
- 旧的 pair-verify（无身份、临时 ed25519）在放开 UA 之后仍被拒 → 返回 `NEEDS_PAIRING`，这正是 UI 弹配对框的触发条件。

### 2.3 产品自己的链路（CDP 驱动真实 UI，不是源码推断）

1. 点设备卡片「iMacX._airplay._tcp.local.」→ `stream_start` 返回成功、进入 streaming；
2. 1 秒后 `get_stream_stats` 读到：
   `error = "AirPlay 2 handshake with 192.168.0.109:7000: NEEDS_PAIRING 接收端要求配对后才会接受投屏。…"`
3. 页面出现错误条与配对对话框（标题「与 iMacX 配对」、提示「接收端屏幕上现在显示一个四位配对码…」、输入框可用）；
4. 对话框自动调用 `pair_begin` **成功**——即 Mac 真的开始配对并显示了配对码（真机正向锚点）；
5. `pair_submit` 传两位数字 → 返回「配对码是接收端屏幕上的四位数字」，会话保留，可重输；
6. 点「取消」→ 对话框关闭，`pair_cancel` 释放会话。

截图：`docs/shots/pairing-code.png`。

未做：提交真实四位码（码只显示在 Mac 屏幕上，需要用户输入）。因此「配对成功 → pair-verify → 加密控制通道 → FairPlay → SETUP → 推流」这一段在真机上尚未走通；其报文正确性由第三节的参考实现向量保证。

## 三、协议正确性：与独立实现的逐字节对照

Python 侧（`D:\codeX\meeting\.probe\hap_vectors.py`，pyatv 0.18 的约定 + srptools + cryptography + chacha20poly1305_reuseable）生成固定种子的完整报文，Rust 侧逐字节复现：

| 测试 | 断言 |
|---|---|
| `pair_setup::a_pairing_replays_the_recorded_handshake` | M1/M3/M5 与参考实现逐字节相同；M6 打开后签名校验通过；凭据（ltsk/ltpk/atv_id/client_id）与参考一致 |
| `pair_setup::a_wrong_code_is_refused_at_the_proofs` | 错误配对码在 M4 的接收端证明处被拒（不会「看起来成功」） |
| `hap_verify::an_exchange_replays_the_recorded_verify` | M1、M3 逐字节相同；共享密钥、`Control-Write/Read-Encryption-Key` 与参考一致 |
| `hap_verify::a_reply_from_a_different_identity_is_refused` | 换一个 ltpk 后签名校验失败 |
| `hap_verify::a_reply_for_another_receiver_is_refused` | 标识不符即拒（即使信封能打开） |
| `hap_session::frames_reproduce_the_recorded_channel` | 2500 字节明文（1024+1024+452）分帧后的 2554 字节与参考实现逐字节相同 |
| `hap_session::a_stream_opens_across_frames_and_reads_back_in_order` | 任意切分的字节流都能重组为原文 |
| `hap_session::a_tampered_frame_is_refused` | 长度头、密文、tag 任一字节翻转都得不到原文 |

这套对照抓到的真实缺陷（均已修复）：
- TLV8 把 `0xFF` 当「两字节小端长度」→ 实际是「一个满 255 字节的分段」；
- Poly1305 的 r 钳位把最低字节也钳了 → 每条消息的 tag 都错；
- pair-setup M6 的签名输入误用了公钥字段而非 `Identifier`。

## 四、代码改动

| 文件 | 内容 |
|---|---|
| `src-tauri/src/airplay/tlv.rs` | 修正 `0xFF` 分段规则 |
| `src-tauri/src/airplay/chacha.rs` | Poly1305 钳位/素数修正，ChaCha20-Poly1305 信封 |
| `src-tauri/src/airplay/srp.rs` | （测试）3072 位群的期望值改为 RFC 5054 实际字节 |
| `src-tauri/src/airplay/pair_setup.rs` | HAP pair-setup M1..M6；错误信息带上步骤原因 |
| `src-tauri/src/airplay/hap_verify.rs` | 新增：HAP pair-verify M1..M3、控制通道密钥 |
| `src-tauri/src/airplay/hap_session.rs` | 新增：1024 字节分帧 + ChaCha20-Poly1305 的控制通道 |
| `src-tauri/src/airplay/pair_store.rs` | 新增：`%APPDATA%` 下 `pairings.json`，按设备 id 保存身份 |
| `src-tauri/src/airplay/control.rs` | 可切换加密的传输层；`refusal_hint` 改为「配对/RAOP」说明；统一 `AirPlay/320.20` |
| `src-tauri/src/airplay/handshake.rs` | 有配对时走 HAP pair-verify 并开启加密；403 转成 `NEEDS_PAIRING` |
| `src-tauri/src/commands/pairing.rs` | 新增：`pair_begin` / `pair_submit` / `pair_cancel` / `pair_forget` / `pairing_status` |
| `src-tauri/src/commands/stream.rs` | 启动前读取该设备的配对身份 |
| `src/components/PairingDialog.tsx` | 配对码对话框（自动开始、失败可重试、忘记旧配对） |
| `src/App.tsx` | 识别 `NEEDS_PAIRING`，打开对话框并在配对后自动重试投屏 |
| `src-tauri/examples/receiver_probe.rs` | TLV 打印器同步修正分段规则 |

## 四之二：用户关闭密码后的复查（06:00）

关闭 Mac 的投屏密码后再测，错误从 403 变成 `POST /pair-verify (M1) refused: 500`，说明 Mac 根本不实现旧式 pair-verify。
补做一组探测（同一台 Mac）：

```
GET /info（AirPlay/320.20）            200, 1635B, txtAirPlay 里 flags=0x84
POST /pair-pin-start (HKP3)            200
POST /pair-setup M1 (HKP3)             200, 409B（仍是带配对码的 HAP 流程）
POST /pair-setup M1 瞬态 (HKP4)        470 Connection Authorization Required；随后 9B TLV = Error 0x03 + BackOff 0xff
```

结论与改动：

1. `flags` 位 0x80（pyatv 的 `PASSWORD_BIT`）仍置位——**接收端依旧要求配对码**；用户关掉的开关没有生效（需要在 Mac 上把「AirPlay 接收器」关闭再打开）。
2. 470 = AirPlay 的「需要凭据」。之前把瞬态配对放在旧式 pair-verify 之后无条件尝试，每次点投屏都会消耗 Mac 的退避额度。
   现在 `/info` 会解析 `txtAirPlay` 的 `flags`：
   - 无凭据 + `flags & 0x80` → 直接进入配对码流程（`NEEDS_PAIRING`），**不再打扰瞬态配对**；
   - 无凭据 + 未要求密码 → 旧式 pair-verify 不支持（500/501/404）时改走瞬态配对（HKP 4，PIN 3939），成功后用 SRP 会话密钥加密控制通道。
3. 瞬态配对新增参考实现向量（`TRANSIENT_M1..M4`、会话密钥、控制密钥），Rust 逐字节复现。

真机复测：点「iMacX」后错误条直接显示「接收端要求配对：它设置了访问密码」，对话框弹出；`pair_begin` 在真机上返回成功（Mac 显示配对码）。测试期间有一次 `/pair-pin-start` TCP 连接超时（Mac 侧短暂不接新连接），重试即恢复。

## 四之三：关闭密码之后的第二轮（06:05）

| 请求 | 结果 |
|---|---|
| `GET /info` | 200，`txtAirPlay` 仍是 `flags=0x84`；RAOP 的 TXT 是 `sf=0x84`，两个服务都**没有 `pw` 字段** |
| `OPTIONS /`、`GET /` | **401 Unauthorized**，`WWW-Authenticate: Digest realm="airplay", nonce=…` |
| `POST /pair-verify`（旧式） | 500 |
| `POST /pair-setup M1`（瞬态 HKP4） | 200，9 字节 = `Error 0x03 (BackOff) + 0xff/0xdd + Seq 2` |

结论：

1. **`flags` 位 0x80 在 macOS 上不代表「设了密码」**：密码开关前后都是 0x84，RAOP 的 `sf` 也一样。此前按这个位直接弹配对框是误判，已撤销——现在完全按接收端的实际回包决定。
2. 接收端此刻仍要求某种认证：`OPTIONS /` 明确用 **HTTP Digest（realm=airplay）** 质询；而配对入口处于**退避**状态（错误 0x03），退避时间会随每次尝试增长（383s → 221s 仍在计时）。
   频繁重试配对只会让退避更久，因此对话框现在会解析「请等待 N 秒」并倒计时禁用按钮；瞬态配对也只在 470 时**最多重试一次**（给「接受」留 2 秒）。
3. 用户已在 Mac 的连接请求里点过「接受」。若接受生效，退避结束后一次瞬态配对即可进入；若仍然 470，说明该接收端要求的是配对码（HAP）或 Digest 密码，二者是不同机制。

**退避的触发条件（实测）**：只要发起过一次 `/pair-setup` M1 而没有把 M3/M4 走完，接收端就进入退避；
此后每次尝试都只延长退避（383s → 892s），并发起新会话会让上一条连接上的 M1 得到 470
（「已有一个配对会话在进行」）。所以：**一次点击 = 一次完整尝试**，中途放弃的尝试会连累下一次。

另外实测：瞬态配对前**不需要** `/pair-pin-start`（macOS 上 pin-start 之后的 M1 返回 470，
不带的 M1 返回 409）；瞬态路径已去掉这一步，并且 470 时不再自动重试（避免开第二个配对会话）。

退避会随尝试次数指数增长（实测 116s → 221s → 383s → 892s → 2044s ≈ 34 分钟），
期间任何一次 `/pair-setup` 都会让它更长。**清掉退避最可靠的办法是在 Mac 上把「AirPlay 接收器」关闭再打开**
（或重启 Mac），不必干等。

恢复步骤（按顺序，每一步之间不要连点）：
1. Mac：系统设置 → 通用 → 隔空投送与接力 → AirPlay 接收器 → 先关再开；
2. AeroSend：点「iMacX」**一次**；
3. 若 Mac 弹出「接受/拒绝」→ 接受；回到 AeroSend 再点**一次**（接收端在等这个答复时会给第一次请求回 470）；
4. 若弹出四位配对码 → 在对话框输入；
5. 若仍报「没有授权」→ 说明接收端仍在冷却或「允许访问」不是「同一网络」，按提示再检查设置。

代码侧对应的行为：
- 取消「按 flags 判断密码」的预判（macOS 无论是否设密码都广播 `flags=0x84`）；
- 瞬态配对去掉 `/pair-pin-start`，每次点击只发**一次完整的 M1→M3→M4**，不再自动重试；
- 退避错误解析 1 字节与 2 字节两种写法，可显示到 892s/2044s 这类长等待；
- 对话框只在接收端明确要求配对码（401/403 或 TLV 认证错误）时出现，并按「请等待 N 秒」倒计时禁用按钮。

## 四之四：另外两台接收端的复测（14:35）

- **192.168.0.109（iMacX）**：投屏仍返回「接收端没有授权这次投屏」（470）。接收端在收到第一个
  M1 后就会占住唯一的配对会话，我们此前（含排查时的探测）留下的会话和退避会让后续 M1 一直得 470，
  必须由接收端自己清掉——把「AirPlay 接收器」关闭再打开，然后只点一次投屏。
- **192.168.0.37**：不是 Mac，`GET /info` 显示 `ALI-AN00-37[AirPlay]`（安卓手机上的 AirPlay 接收器应用，
  `model` 伪造成 AppleTV3,2）。本次握手走到了 `POST /setup (keys)` 才被 `501 Not Implemented` 拒绝——
  即 pair-verify 与 FairPlay 都已通过，该应用的接收端**没有实现 AirPlay 2 的 SETUP plist**（多数这类
  App 只做 AirPlay 1 镜像）。这不是 Mac 那条链路的问题，未纳入本轮修复。

## 四之五：密码 9966 的真机配对（14:48，关键进展）

用户把 Mac 的 AirPlay 密码设为 **9966** 后，整条认证链路第一次走通：

1. `pair_begin` + `pair_submit("9966")` **成功**——SRP 证明、M4 校验、M5 加密身份、M6 接收端签名全部通过，
   凭据写入 `%APPDATA%\com.aerosend.app\pairings.json`（2.1 KB）。
2. 再次投屏时走 HAP pair-verify（X25519 + ed25519 + ChaCha20-Poly1305），**M1/M3 均 200**。
3. 控制通道加密被接收端接受：在加密通道里 `GET /info` 返回 **200，1637 字节**。
   （Python 独立客户端用同一份凭据也复现了这一步，说明帧格式与密钥方向都正确。）
4. **卡在 `POST /fp-setup`：403 Forbidden**。在加密通道上用 Python 穷举过：
   - `HTTP/1.1` 与 `RTSP/1.0` 两种请求行；
   - 16 字节 `FPLY…`、16 字节零、164 字节三种 body；
   - `X-Apple-ET: 32`、`X-Apple-HKP: 3`、`DACP-ID`、`Active-Remote`、多种 User-Agent；
   - 带 Digest 凭据（从 `/setup` 的 401 质询取 nonce）。
   全部 403，`X-Apple-ProcessingTime: 0`（在路由层就被拒）。
5. 同一加密通道上：
   - `OPTIONS * RTSP/1.0` → **200**（会话通道是活的）；
   - `POST /setup`（二进制 plist）→ **401 Digest** → 用 9966 计算 Digest 后 → **404**；
   - 纯 HTTP/RTSP 的明文连接、RAOP 端口：一律 403。

判定：**配对与加密都不是问题，接收端拒绝的是「建立投屏会话」这一步**（fp-setup 403 / setup 404）。
最可能的原因是 macOS 的「AirPlay 接收器 → 允许 AirPlay 访问」仍为「仅当前用户」：该模式允许配对，
但对非 Apple 发送端不开放镜像会话。其次要确认「AirPlay 接收器」本身处于开启状态。

代码侧：`/fp-setup` 的 403 现在会直接给出这条中文指引，不再只显示通用的 403 提示。

## 四之六：结论——macOS 的「AirPlay 接收器」只给 Apple 发送端开镜像会话

用户在 Mac 上用 iPhone 投屏正常，AeroSend 则稳定停在建立会话这一步。把所有可测的组合测完后：

| 步骤 | AeroSend（配对已完成） | 说明 |
|---|---|---|
| GET /info | 200 | |
| POST /pair-verify (M1/M3) | 200 / 200 | 接收端签名已用存储的 ltpk 校验通过 |
| 加密通道 GET /info | 200，1637B | 帧格式、密钥方向都正确 |
| OPTIONS * RTSP（加密通道） | 200 | 会话通道就是这一条 |
| POST /fp-setup | **403**（HTTP/RTSP、3 种 body、Apple 头、Digest，全 403） | 处理时间为 0ms，路由层拒绝 |
| POST /setup | 401 Digest → 带 9966 计算 Digest → **404**；带 streams / keys / 两者，均 404 | 认证通过后仍无此会话 |
| 明文 HTTP/RTSP、RAOP 端口 | 全部 403 | 未认证连接一律拒绝 |

配对、签名、加密都被接收端接受，仅「建立镜像会话」的入口关闭——这与 Apple 的「AirPlay to Mac」
只对 iPhone/iPad/Mac 开放的定位一致，也不是我们的报文形态问题（同一形态在本项目的接收端 200）。

**用户把「允许 AirPlay 访问」改为「所有人」后复测（07:15）**：`pair-verify`、加密 `/info` 仍然 200，
`/fp-setup` 依旧 403（HTTP/RTSP、ET/HKP 头各组合均试）；明文 RTSP 带 `Apple-Challenge` + Digest 到 7000/5000
也仍是 403。可见限制不在访问范围设置，而是接收端只给 Apple 发送端开镜像会话。

因此这条路径无法再靠补协议步骤打通。可行的替代：

1. **在 Mac 上装第三方 AirPlay 接收端**（例如开源的 UxPlay）。它按公开的 AirPlay 1/2 协议实现，
   AeroSend 的 pair-verify + FairPlay + SETUP 流程正是它为发送端准备的；装好后在设备列表里选它即可。
2. 继续用 Apple 设备投到 Mac 原生接收器。
3. 仍值得在 Mac 上确认「允许 AirPlay 访问 = 同一网络上的所有人」——如果是「仅当前用户」，
   即使放开也可能只对当前用户的 Apple 设备生效。

代码侧（本轮）：
- `/fp-setup` 403 会直接显示「接收端允许配对但拒绝建立投屏会话，请在 Mac 上检查允许访问范围」；
- 配对码/密码、pair-verify、加密通道全部保留——对支持第三方发送端的接收端（UxPlay、Apple TV、本项目接收端）可用。

## 四之七：192.168.0.37（AirReceiver 安卓接收端）已打通

这台设备是安卓上的 **AirReceiver 3.1**（TXT `rmodel=AirReceiver3,1`），只实现 AirPlay 1 的 RTSP 方言。
逐层定位到四个问题，全部修复后真机投屏成功：

| # | 现象 | 根因 | 修复 |
|---|---|---|---|
| 1 | `POST /setup` → 501 | 它只实现 RTSP `SETUP`，不实现 HTTP `/setup` | 鉴权方言决定 SETUP 拼写：旧式 pair-verify → RTSP `SETUP *`；HAP/瞬态 → HTTP `POST /setup`；另一方言在 404/405/501 时兜底 |
| 2 | 兜底后仍 501 | 先发 HTTP `/setup` 收到 501 会**污染连接**，同一连接上随后发 RTSP `SETUP` 也 501（实测：单独发 RTSP 是 200） | 旧式连接直接走 RTSP，不再先试探 HTTP |
| 3 | `the receiver answered SETUP with a zero timingPort` | 它回 `timingPort: 0`；本发送端的时钟来自 WASAPI，不需要接收端 timing | 只记 debug，不中止 |
| 4 | `the stream 110 reply carries no dataPort` | 它把端口写成 2 字节无符号（54531 = 0xD503），而 plist 解码按二进制 plist 的有符号规则扩展成 -11005，被 `> 0` 过滤掉 | 先 `& 0xFFFF` 再判正；新增 `a_port_above_the_sign_bit_is_masked_back` 测试 |

真机结果（1920×1080，30 fps 配置）：

```
running: true, fps 32.2, framesCaptured 187, bytesSent 2.1 MB   （约 12 秒）
20 秒后：framesCaptured 364, bytesSent 5.99 MB, error: null
镜像音频：ports (57280, 50063)，WASAPI 回环 → AAC-LC 已启动
结束时：367 frames captured, 366 pictures sent, 0 stalled
```

## 四之八：推翻「macOS 只给 Apple 开镜像」的结论（15:50）

对照开源发送端 **AirSpan**（DiznyP/AirSpan）后发现它的 `fp-setup` 不是 16 字节全零，而是标准的
FairPlay SAP 报文。用它的 `fairplay-helper.exe` 重放：

```
M1（helper m1）= 46 50 4c 59 03 01 01 00 00 00 00 04 02 00 03 bb   → 200，142 字节（M2）
M3（helper m3 m2）= 164 字节                                          → 200，32 字节（M4）
```

也就是说 **macOS 接受了 FairPlay SAP**，之前所有 `fp-setup 403` 都是因为我们的 M1 尾部字节写错
（`FPLY…` 之后应为 `00 00 00 04 02 00 CC bb`，我们发的是全零）。「Apple 只给自家设备开镜像」的结论作废。

接着按 AirSpan 的顺序继续：

- 控制 `SETUP` 走加密通道、RTSP 帧格式；**需要 HTTP Digest**（realm=airplay，密码 9966）。
  先在没有 Authorization 时拿 401 的 nonce，再在**新连接**上（重新 pair-verify + FPSAP）
  带着 `Authorization: Digest …` 发 SETUP → **200**，回复 `{eventPort, info, skipRecord}`。
  （同一连接上先收 401 再重试会被接收端静默丢弃。）
- 视频 `SETUP`（`streams:[{type:110, streamConnectionID, shk, shiv, latencyMs, timestampInfo}]`）
  目前仍被接收端忽略（无响应超时），下一步需要用 AirSpan 的完整实现对照字段。

AirSpan 的完整架构（可复刻的系统方案）：

```
HAP pair-setup（PIN）/ pair-verify
  → FairPlay SAP（fp-setup M1/M3，LGPL 的 fpsap 核心）
  → 加密控制通道（ChaCha20-Poly1305，1024 字节分帧）
  → RTSP SETUP（控制 / 视频 stream 110 / 镜像音频）＋ Digest（接收端设密码时）
  → 视频：128 字节头 + ChaCha20-Poly1305，密钥 = HKDF-SHA512(sharedSecret,
          "DataStream-Salt<streamConnectionID>", "DataStream-Output-Encryption-Key")
  → PTP/NTP 计时、SETPEERS、心跳
```

与我们现在实现的差异：我们是「HAP + 自造 FairPlay 3 + AES-CTR」，只与自家接收端自洽；
标准发送端是「HAP + FPSAP + DataStream ChaCha20」。要系统性兼容各家接收端，需要补齐后者。

### 代码侧已落地（08:03）

- `src/airplay/fpsap.rs`：FairPlay SAP 的进程边界（LGPL 算法以独立 helper 进程运行），
  `m1()` / `m3(m2)` 通过 base64 与 helper 交互；helper 与 LGPL 许可、来源说明一起放在
  `src-tauri/resources/fpsap/`，打包配置已登记。
- `handshake.rs`：AirPlay 2 会话（HAP / 瞬态）改用 FPSAP；AirPlay 1（旧式 pair-verify）仍走原来的
  16 字节 select。
- 单元测试：`the_opener_is_the_standard_m1` 用真实 helper 校验 M1 为
  `46 50 4c 59 03 01 01 00 00 00 00 04 02 00 03 bb`。

真机结果（macOS，密码 9966）：

```
fp-setup (SAP M1)  → 200，142 字节
fp-setup (SAP M3)  → 200，32 字节
SETUP (keys)       → 401 Unauthorized   ← 下一步：Digest
```

也就是从「fp-setup 403」推进到了「SETUP 401」，并且已用 Python 证明：先用一次未认证的 SETUP 取
`Digest nonce`，然后在**新连接**（重新 pair-verify + FPSAP）上带 `Authorization` 发 SETUP 会得到 **200**。

剩余工作（按依赖顺序）：

1. **Digest 会话**：把 SETUP 改为「先取 nonce，再在新连接上预认证发送」；凭据里保存配对时使用的密码。
2. **视频 SETUP**：macOS 目前对 `streams:[{type:110,…}]` 的 SETUP 不回应（超时，含预认证、
   `X-Apple-Session-ID`、`X-Apple-ProtocolVersion` 都试过）。需要以 AirSpan 的实现逐字段对齐。
3. **DataStream 加密**：视频帧改为 ChaCha20-Poly1305，
   密钥 = HKDF-SHA512(sharedSecret, `DataStream-Salt<id>`, `DataStream-Output-Encryption-Key`)。
4. **计时与心跳**：PTP/NTP、SETPEERS、type-2 心跳；AirSpan 在 macOS/Apple TV 上依赖这些。
5. AirPlay 1 接收端（AirReceiver 等）仍需要**发送端 FairPlay 3 加密**（与我们现有的接收端解密对称），
   与 AirPlay 2 的 SAP 是两套东西。

### 08:20 补充：视频 SETUP 被解锁的关键是 PTP + SETPEERS

macOS 对视频 SETUP 不回应，不是 plist 字段问题，而是**计时模式**：控制 SETUP 声明 `NTP` 时，
接收端一直在等 PTP 计时对端。把控制 SETUP 改成：

```
timingProtocol: "PTP"
timingPeerInfo/timingPeerList: { ID, SupportsClockPortMatchingOverride: true,
                                 DeviceType: 0, Addresses: [本机地址], ClockID: EUI-64 }
```

然后按顺序发 `RECORD`（带 Session/Range/RTP-Info）→ `SETPEERS`（二进制 plist 数组
`[接收端地址, 本机地址]`）→ 视频 SETUP，真机结果：

```
control SETUP (PTP): 200，2272 字节
RECORD:              200
SETPEERS:            200
video SETUP:         200，85 字节 → {streams:[{type:110, dataPort:53276}]}
```

以上每一步都带 Digest（密码 9966）。到这一步，**整条 AirPlay 2 会话协商已被真机完整验证**，
只剩视频数据的加密与发送。

### 代码侧第二轮

- 新增 `src/airplay/ap2.rs`：
  - `DigestChallenge`（解析 401 的 `WWW-Authenticate`，RFC 2069 响应计算；自带 MD5 并有已知向量测试）；
  - `negotiate()`：控制 SETUP（PTP + 对端列表）→ RECORD → SETPEERS → 视频 SETUP → dataPort；
  - `data_stream_key()`：HKDF-SHA512(sharedSecret, `DataStream-Salt<id>`, `DataStream-Output-Encryption-Key`)；
  - `Control::local_addr_ip()` 提供 SETUP/SETPEERS 需要的本机地址。
- 测试总数 306 通过。

剩余（下一步）：
1. `open_with` 接入 `ap2::negotiate` 的两次握手（无认证探针取 nonce → 新连接预认证）；
2. `MirrorWriter` 增加 ChaCha20-Poly1305 模式：128 字节头（`size = 明文+16`，[5]=0x10 表示关键帧，
   NTP 时间戳在 [8..16]，timelineID 在 [40..48]）作为 AAD，nonce = 4 零 + LE64 计数器；
3. PTP 时钟报文（目前只发了 SETPEERS，Apple 接收端在长会话里还会校验 PTP 同步）；
4. AirPlay 1 的发送端 FairPlay 3 加密（与 AirPlay 2 的 SAP 是两套）。

### 08:22 第三轮：应用内跑通 AirPlay 2 全链路

- `open_with` 接入 `ap2::negotiate`：HAP 会话在 FPSAP 之后走 AirPlay 2 分支；
  设了密码的接收端先用**另一条连接**做一次完整握手（pair-verify + FPSAP + 无认证 SETUP）取 Digest nonce，
  再在正式连接上预认证发送；凭据里新增 `password`（配对时保存，旧凭据没有则提示重新配对）。
- `MirrorWriter` 新增 `Cipher::Chacha`：128 字节头作为 AAD、`size = 明文+16`、`[5]=0x10` 标关键帧、
  NTP 在 [8..16]、timelineID 在 [40..48]，nonce = 4 零 + LE64 计数器；编解码参数包按参考实现明文发送
  （option 0x0116）。AirPlay 1 的 AES-CTR 路径保持不变。

真机（macOS，密码 9966，1920×1080）：

```
Mirroring to "iMacX" on port 54107 (AirPlay 2)
running: true, fps 20.0, framesCaptured 516, bytesSent 5.5 MB, framesStalled 0, error: null
```

会话稳定、接收端持续吞下全部数据。剩余待确认：画面是否正常显示（需要看 Mac 屏幕）；
以及镜像音频（stream 96）、PTP 时钟报文、AirPlay 1 的发送端 FairPlay 3。

### 08:32 第四轮：黑屏的三个嫌疑点逐个消除

| 嫌疑 | 处理 |
|---|---|
| timelineID 用错 | 视频头 [40..48] 改为控制 SETUP 回复里的 `timingPeerInfo.ClockID`（接收端自己的 PTP 时钟标识）；读不到才退回首帧时间 |
| 编解码参数包没有时间戳 | `write_codec_config` 增加 NTP 参数，按参考实现写入 |
| 视频包混入非 VCL NAL | 只发送类型 1..5 的 VCL NAL（AVCC 大端长度），与 AirSpan 的 `filterAirPlayVclPayload` 对齐 |
| 缺少心跳 | 每秒一个 type-2 包（头 [4]=2、[6]=0x1e） |
| 缺少事件通道 | 控制 SETUP 回复里的 `eventPort` 建立 TCP 并保持；密钥 = HKDF(sharedSecret, "Events-Salt", "Events-Read/Write-Encryption-Key")（帧格式与 HAP 控制通道相同） |

真机：会话稳定（1080p，约 20 fps，3.1 MB/16 s，0 stalled）。画面是否显示待用户确认。

补充观察到的一个现象：**上一轮会话被强行结束（杀进程）后，接收端会把会话占住约 2–3 分钟**，
期间新的 SETUP 全部超时（10060），但 `/info` 仍 200。排查时不要误判为协议错误。

### 08:36 第五轮：找到黑屏的最可能根因——时间戳时钟域错了

控制 SETUP 的 **200 响应头**里有接收端自己的时钟：

```
X-Apple-ProcessingTime: 1965
X-Apple-RequestReceivedTimestamp: 7080990        ← 毫秒，接收端自己的单调时钟
```

参考实现把媒体时钟锚定为 `received + processing`（毫秒），之后每帧时间戳 = 锚点 + 已过毫秒，
按 32.32 定点打包；**timelineID 用接收端 `timingPeerInfo.ClockID`**。

我们之前用**本机 NTP 墙钟**（秒数约 3.9×10⁹）——与接收端时钟差着六个数量级，接收端把每一帧
都排到了“几个世纪之后”，于是数据全收、画面永远不出现。这与“连接正常、帧在发、屏幕全黑”完全吻合。

修复：`ap2::Session.media_anchor_ms` 解析 200 响应头的两个值；`MirrorWriter` 在 ChaCha 模式下
用 `anchor + elapsed` 生成帧时间戳（视频头与编解码包），AirPlay 1 仍用原来的 NTP。
新增 `media_time_is_the_receiver_clock_plus_elapsed` 测试。307 个测试通过。

真机：会话运行 1080p、约 30 fps、3.8 MB/16 s、0 stalled。

## 四之九：第六轮——按用户要求直接跑 AirSpan 对照，找到系统性根因（2026-11-03）

### 1. AirSpan 在这台 Mac 上并不比 AeroSend 走得远

用同一台 iMacX、同一个密码跑参考项目 AirSpan（用户给的 Windows AirPlay 发送端），它的日志是：

```
[AirSpan] AirPlay selection failed: … Error: AirPlay control SETUP returned 401.
```

七次全部如此：AirSpan 完成 pair-verify / FPSAP 之后，在控制 SETUP 上吃 401 就停了——
它**没有实现 HTTP Digest**，而设了密码的 macOS 接收端要求每个会话请求都带 Digest 授权。
所以「AirSpan 在任何接收端都正常」这条经验，在这台开着密码的 Mac 上不成立；
它的价值在**源码里写明的协议事实**，而不是它的运行结果。AeroSend 这一段的实现（探测 401 →
取 nonce → 预认证重放）是对的，不能照它退回去。

### 2. 真正的根因：我们承诺了 PTP，却没有发送任何 PTP 报文

对照 AirSpan `startAirPlayPtpTiming`（bundle 第 2799–3000 行）与 `initializeAirPlayMediaClock`
（第 5330–5474 行），它的注释把因果说得很直白：

> With a live native PTP transport, AirSpan is the timing master and the media timeline must
> use the same clock identity carried by our gPTP packets. Retain the receiver-clock behavior
> only when the OS refused the PTP ports.

也就是说，一条 PTP 镜像会话里有**三个必须同时成立的事实**：

| 事实 | 我们之前的做法 | AirSpan 的做法 |
|---|---|---|
| 发送端是 gPTP 主时钟（UDP 319/320 单播 Announce + Sync/Follow_Up） | 完全没有，一个时序报文都不发 | 先 bind 319/320，成功才敢写 `timingProtocol: PTP` |
| 视频头 [40..48] 是**时钟标识**（clock identity），不是第二个时间戳 | 把帧时间戳写进了这个字段 | 写 senderClockID |
| 时间线标识 = 谁的时钟在跑：主时钟活着写自己的 ClockID，被系统拒绝才退到接收端 ClockID，NTP 会话写 0 | 一律写接收端 `timingPeerInfo.ClockID` | 与上表一致（第 5379–5384 行） |

接收端把演示时钟锁到一个**没有报文的主时钟**上，每帧的 time-to-paint 就算不出来：
数据全部收下、会话不报错、屏幕永远黑。这与五轮实测的现象逐条吻合，也解释了
「换一个接收端就换一种坏法」——不是各接收端的方言问题，是我们自己给的承诺没兑现。

### 3. 落地：把承诺变成能兑现的

- 新增 `airplay::ptp::PtpMaster`：802.1AS 发送端。Announce 76 B（seq 从 1、1 s、优先级 128/6/128、
  PATH_TRACE 带自己的 ClockID）、Sync 44 B + Follow_Up 96 B（125 ms，时间戳在 34，802.1AS 信息 TLV
  与 Apple OUI TLV 逐字节照抄）、Delay_Req→Delay_Resp、Pdelay_Req→响应+follow-up、Signaling→grant TLV。
  报文与 AirSpan 的构造函数逐字节对齐，由 `the_announce_carries_the_clock_id_where_a_slave_reads_it`、
  `a_sync_is_two_step_across_the_two_ports` 等测试钉住。
- **绑定先于声明**：319/320 在控制 SETUP 之前 bind。绑不上就把这次会话降成 NTP，
  绝不再空口承诺 PTP（`start_grandmaster` 返回 `None` 时 `timing = Ntp`）。
- 新增 `airplay::ntp::NtpTiming`：NTP 分支同样是一句承诺——SETUP 里写的 `timingPort`
  必须有人应答。收到 32 字节、payload type `0xd2` 的查询，回 `0x80 0xd3`、长度 7、
  把查询 [24..32] 的参考时间戳echo 到 [8..16]，本端 NTP 墙钟按 32.32 大端写在 [16..24] 和 [24..32]。
  端口由 `NtpTiming::start` 真实绑定后才写进 plist；连临时 UDP 端口都拿不到时，就只写
  `timingProtocol: NTP` 而不写端口（AirSpan 第 3249–3254 行的条件展开就是这个形状）。
- `MediaClock` 改成两段式：会话创建时先存在（时序报文在它没锚点前发 0），
  控制 SETUP 回复到达后用 `X-Apple-RequestReceivedTimestamp + X-Apple-ProcessingTime` 锚定；
  NTP 会话没有该响应头时退到本端 NTP 墙钟，PTP 会话没有就交给调用方时间戳。
  `set_anchor(0)` 视为「没有锚点」，不覆盖已有值。
- 帧头：视频 [40..48] 只写时钟标识（主时钟在跑 = 本端 ClockID，NTP = 0）；
  编解码参数包的 [40] 是**源宽度浮点**而不是时间戳，编码宽高写在 [16..20]；
  关键帧复用紧跟其后的编解码包时间戳（`pending_stamp`），时间戳单调不回退（`last_stamp + 1`）。
- `deviceID`/`macAddress` 每会话随机（本地管理单播 MAC），ClockID 由它做 EUI-64 派生，与 AirSpan 一致。
- 顺带修掉一个真实的优先级 bug：`seconds * 1e9 + (fraction * 1e9) >> 32` 在 Rust 里
  会先加后移位，`MediaClock::nanoseconds()` 因此给出过错的 PTP 时间戳；已加括号并由测试钉住。

### 4. 本轮验证到哪里（诚实版）

- `cargo check --all-targets` 通过（顺手修了 `examples/mirror_perf.rs` 里过期的 4 参数 `connect`）；
  `cargo test --lib --tests` 全绿：**320 个库测试 + 13 个集成测试，0 失败**，新增的 NTP 应答测试
  包含一次真实的 UDP 往返（发出 `0xd2` 查询、收到 32 字节 `0xd3` 应答并校验回显与 NTP 秒数）。
- **真机未跑**：此刻局域网里一台 AirPlay 接收端都没有——mDNS 广播抓取（`cargo run --example
  advert_dump`，8 秒）返回空，192.168.0.109 不响应 ICMP、7000 端口连不上（Mac 休眠/接收端关闭），
  192.168.0.37 的 5000/7000/7100 也全部关闭。所以「画面出现」这一条仍是待用户现场确认的结论。
- 环境提醒：D: 盘当时只剩 125 MB 可用，release 构建直接失败（磁盘不足，os error 112）。
  清掉本次探查自己产生的 `target-probe/release`（2.5 GB）后恢复到 2.5 GB，本轮全部改用 debug 构建。

### 5. 下一次真机运行的判据（ woke Mac 之后照这个看日志）

1. `gPTP grandmaster up on <本机IP>: clock id 0x…, syncing to 192.168.0.109` —— 承诺兑现了；
   若这行变成 `… the session runs on the receiver's clock`，说明 319/320 被占用，会话应自动是 NTP，
   此时必须看到 `NTP timing ready on …:<port>`。
2. `session clock: Ptp, anchored at <ms> ms (receiver header … + processing …)` —— 时钟域对了。
3. 打开 `RUST_LOG=debug`，收到**第一个来自 Mac 的 Delay_Req / Pdelay_Req** 就是正向锚点：
   它证明接收端真的在跟我们的时钟同步（我们的主时钟会回 Delay_Resp/Pdelay_Resp）。
   只发不收（没有任何入站时序报文）= 接收端没锁上，画面必然还是黑的，那时才需要看下一条。
4. 以上都成立却仍黑屏，剩下的唯一嫌疑就是 FairPlay/SAP 视频流本身，与时间线无关。

## 五、已知限制与下一步

1. **需要用户输入一次配对码**：打开 AeroSend → 点「iMacX」→ 在 Mac 屏幕上读四位码 → 在对话框输入。成功后再点投屏即可，之后不再需要配对码。
2. **RAOP（「音频」条目）无法配对**：macOS 的 RAOP 服务对未配对客户端一律 403 且无质询，协议里没有配对步骤。设了密码的 Mac 音频请走镜像条目 + 「系统声音」。
3. **配对失败会消耗 Mac 的尝试次数**：错误配对码会触发接收端退避，对话框的回执会显示「请等待 N 秒」。
4. 真机「配对成功后完整投屏」未验证；若这一步仍失败，日志会指出是 pair-verify、FairPlay 还是 SETUP。
