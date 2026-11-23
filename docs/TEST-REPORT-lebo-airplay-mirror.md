# 乐播投屏（多屏互动K4）镜像互操作测试记录

日期：2026-11-05　发送端：AeroSend（AirCast Studio）`src-tauri`，release
接收端：`192.168.0.37:52266`，`Server: AirTunes/220.68`，`model=AppleTV3,2`，
`vv=2`，`features=0x1e5a7ffff7`，`/info` 广告 1920x1080 显示，`pk` 为 32 字节 Ed25519。

## 一、被测症状

会话能建立、`dataPort` 能拿到、字节按我们给出的码率被吞下、`TEARDOWN` 回 200，
但接收端一直停在「正在投屏」加载圈，一帧画面都不出。用户三次人眼锚点：

- 「没有看到任何画面，一直处于 「正在投屏」的加载圈」
- 「没有画面，仍在加载圈。在 5k/s-15k/s 之间转」
- Annex-B 一档跑完后：「② 仍是「正在投屏」加载圈」

这条锚点是本轮唯一有效判据：日志干净不等于有画面。

## 二、本轮已修复（根因，非绕过）

**媒体口按 `u16` 大端长度前缀分帧**。旧实现按裸记录写，超过 64 KB 的图被截断，
乐播在 1.41 s 左右 RST。改为 `[len][record]`，超长图切成多条真实记录（同一时间戳、
同一类型，头里的 `size` 只说自己那段负载）。

验证（日志均在 `D:\codeX\AeroSend\`）：

| 日志 | 档位 | 结果 |
|---|---|---|
| `e2e_audio_1.log` | 裸整记录（修复前） | 05:38:25 写视频即 10054，会话被接收端结束 |
| `e2e_prefixed_720.log` | 前缀 + 720p | 最大图 141857 B，前 1 张拆包，会话存活 |
| `e2e_prefixed_480.log` | 前缀 + 480p | 最大图 67553 B，前 1 张拆包，会话存活 |
| `e2e_nosplit.log` | 前缀 + 852x480 / 600 kbps | 前 39 s（含开场 IDR）全部单包装得下，最大 73017 B 才拆；会话 99 s+，0 停顿 |
| `e2e_ap2_seal_prefixed.log` | AP2 DataStream seal + 前缀 | 首图 25004 B，0 拆包、0 无法装包，gPTP 主时钟在跑，会话 105 s+ |

截断/断流问题消失：25/29/99/105 s 多场会话，均以 `TEARDOWN 200` 结束。

## 三、本轮证伪的假设

1. **「画面不出是因为图被拆包，接收端不会重组」**——证伪。`e2e_nosplit.log` 是正向锚点：
   开场 IDR 与随后 39 s 的每一条记录都在单个前缀包里，字节流形状与能出画面的接收端一致，
   乐播仍不出画。任务 #65。
2. **「乐播要的是 AP2 DataStream 封条」**——证伪。`AEROSEND_MEDIA_AP2=1` + 前缀（此前该
   组合从未跑过，只跑过裸记录且 1.47 s 即死）：首图 25004 B、0 拆包、0 装不下、会话 105 s+，
   无画面。
3. **「密钥折进 stream 110 SETUP 这个形状它可能会收」**——证伪。`e2e_key_in_stream.log`：
   专用密钥 SETUP 被拒后折叠重试，`SETUP (stream 110)`（同一 plist 里带 `ekey`/`eiv`/`streams`）
   依旧 `603 Handshake Auth Error`，会话才回落明文。**两种形状的带密钥 SETUP 都被拒，密钥这条腿
   在乐播上按工厂 SAP 走不通**（任务 #67）。
4. **「画面不出是因为负载用 AVCC 长度前缀，它要 Annex-B 起始码」**——证伪（人眼锚点 ②）。
   `e2e_annexb_1..2.log`：`AEROSEND_MIRROR_ANNEXB=1` + 前缀 + 明文，日志确认代码路径跑到
   （`mirror NAL spelling: Annex-B start codes`），60 s 内 216 采集 / 215 发送 / 0 停顿 / 0 拆包 /
   1.1 MB / `TEARDOWN 200`，发送内容离线自证为真实亮画面（见第六节），用户人眼仍是「正在投屏」加载圈。
   任务 #70。
5. 结合更早的档位（裸/前缀 × 明文/FairPlay 派生/原键/AP2-ChaCha × 整包/拆包），
   **AirPlay 1 媒体内容侧的形状空间在乐播上已穷尽**：明文的合法 H264 它照单全收却不渲染。

**本轮对本报告判读方式的一处自我更正**：上面第 5 条里「原键（raw key）明文封条」这一格其实从未真的
跑过。字节流路径的 `build_cipher` 调用方一直传 `eiv=&[]`，而只有 `eiv.len()==16` 才会进入按封条
分档的分支，所以字节流会话**永远**落在 `Seal::Derived`（`SHA-512("AirPlayStreamKey"‖ekey)` 派生对）；
`RawKey`/`Clear` 只存在于数据报方言的梯子里。现在补了 `AEROSEND_MIRROR_SEAL` 引脚并把
`MirrorWriter::connect` 的 `eiv` 参数接上
[mirror.rs:`seal_pin`](../src-tauri/src/airplay/mirror.rs)，这一格才成为可问的问题。

## 四、接收端实测事实（不是推测）

- pair-verify 完成，但其回复对不上自己 `/info` 广告的 `pk`（签名验不过）。
- `fp-setup` select 回它自己的 142 字节证书（非工厂证书）；对它生成的真 M3 回 32 字节。
- stream 110 SETUP（带 mirror flags、无密钥）→ `200` + `dataPort`，媒体口按前缀吞流。
- 带 `ekey`/`eiv` 的 SETUP → `603 Handshake Auth Error`；streams-less 形态另有 `500` + `Connection: close`。
- 镜像音频 stream 96 SETUP → **`604 Internal Audio Server Error`**。

只读方言探测（`dialect_probe`，`probe_lebo_3.log`；不建会话、不投流，所以跑多少场都不消耗乐播）：

- 它的证书**跨 4 条全新连接逐字节相同**：`46 50 4c 59 03 01 02 00 00 00 00 82 02 03` + 128 字节固定正文，
  mode=3。与工厂常量 `REPLIES[3]` 相比：**前 14 字节（FPLY 头 + mode）完全相同，后 128 字节全部不同**。
  正向锚点同批采集：PigeonCast（同一 `AppleTV3,2`/`220.68` 家族）的 M2 与 `REPLIES[3]` **0 字节差异**；
  早前测过的 AirReceiver 则是每次握手换一个 body。所以乐播是一个**固定身份证书**，不是随机桩。
- `POST /feedback (q=2)`、`GET /server-dinfo`（RTSP 与 HTTP 两种封装）、`GET /statistics` 全部
  `200 OK` **0 字节**；`POST /pair-verify` M1 → `200` 96 字节。对照 iMac 原生接收端：同一组只读问题
  除了 `GET /info` 一律 403。可见「回 200」依旧不能读成「接受」，但也说明它对 AP2 的应答是空壳。

## 五、AirPlay 1 的媒体密钥有两代，乐播属于早的那一代

**先前结论「镜像密钥只有 `default_sap` 一条路、没有 RSA」是错的，错在取证范围。**
它只核对了 UxPlay 随源码带的 libairplay 胶水（`lib/fairplay_playfair.c`：`fairplay_setup` 直接抄
`reply_message[mode]` 常量、`fairplay_handshake` 回显 M3 尾部、`fairplay_decrypt(ekey)` 走
`playfair.c` 的 `default_sap`）。那条路确实不需要设备私钥，但它只是 AirPlay 1 的**后一代**
（FairPlay/playfair）。本轮读了另外两份权威源码，前一代的密钥腿是公开可实现的：

1. **`deepin-community/shairplay`（libairplay 血统）里同时带两套实现**：除 `playfair.c` 之外还有
   `src/lib/rsakey.c` —— `rsakey_decrypt()` 就是 RSA 私钥运算 + OAEP(SHA-1, MGF1) 去填充，
   `rsakey_decode()` 是普通 base64；`src/lib/raop_handlers.h` 里 ANNOUNCE 的 SDP 属性
   `rsaaeskey` / `aesiv`（以及 `fpaeskey`）解析出来直接送进 `rsakey_decrypt`；
   `src/lib/sdp.c` 给出属性名。`juhovh/shairplay` 同一棵树。
2. **`rbouteiller/airplay-esp32`** 的 `main/rtsp/rtsp_rsa.c` 里就是那把 2048 位 AirPlay 私钥
   （PEM 常量），用 `MBEDTLS_RSA_PKCS_V21` / `MBEDTLS_MD_SHA1` 解 256 字节 blob；
   同一文件另有 `rsa_apple_challenge_response`（fp-aes 那代的挑战应答）。
   pipewire / owntone / go-airplay 的 SDP 模板同样带 `a=rsaaeskey:` + `a=aesiv:`。

所以两代的分别是：

| | 密钥怎么到接收端 | 发送端需要什么秘密 |
|---|---|---|
| 早一代（RAOP/ANNOUNCE） | `ANNOUNCE` 的 SDP 体里 `a=rsaaeskey:<base64 RSAES-OAEP-SHA1(AirPlay 公钥, 16 字节 AES 密钥)>`（2048 位 ⇒ 256 字节）+ 明文 `a=aesiv:<base64 16 字节 IV>` | **不需要**：公钥模数是公开知识，每个接收端持同一把私钥 |
| 后一代（FairPlay/playfair） | `fp-setup` 取证书 → M3 → M4，SETUP 的 `ekey`（72 字节）由双方按 SAP 做 playfair 解密 | 需要工厂 SAP（或设备私钥），第三方接收端只有在自己实现一致时才解得出 |

**乐播自己报的就是早一代的口径**：`OPTIONS` 的 `Public:` 里第一位是 `ANNOUNCE`（我们一场都没发过），
`603 Handshake Auth Error` / `604 Internal Audio Server Error` 是 RAOP 服务器错误码而不是 AirPlay 2 的码。
按这个读法，此前所有实测事实一次性自洽：它按我们给的码率吞字节、不渲染、还干净地结束会话——
因为它手里没有任何能对上我们封条的密钥；而早一代的密钥只能由发送端用 ANNOUNCE 交出去，
这一腿不可能被「偶然」模仿出来：不发，接收端就永远解不出。

本项目的接收端做的是同一件事的另一半证据：`receiver/airplay/rtsp.rs` 的 `Sdp::parse` 就读
`rsaaeskey`/`aesiv`，`receiver/airplay/crypto.rs` 里 `RsaIdentity::raop()` + `unwrap_aes_key()`
用的正是同一把公开私钥与 OAEP-SHA1 —— 所以离线自测能拿自己的接收端当判据。

## 六、Annex-B 一档：跑完，人眼判「仍无画面」

载荷的 NAL 拼写：发送端一直发 AVCC（4 字节大端长度），本轮加了操作者引脚
`AEROSEND_MIRROR_ANNEXB=1`，让记录保留编码器自己的起始码写法（编解码配置记录同时改成
`00 00 00 01 SPS 00 00 00 01 PPS`，其余一字节不动）
[mirror.rs:`annexb`](../src-tauri/src/airplay/mirror.rs)。
会话启动会 `warn!` 一行 `mirror NAL spelling: Annex-B start codes`，用来证明这条代码路径真的跑到了。

```bash
RUST_LOG=info AEROSEND_MIRROR_FRAMING=prefixed AEROSEND_MIRROR_ANNEXB=1 \
AEROSEND_E2E_RES=480 AEROSEND_E2E_KBPS=600 AEROSEND_DUMP_AVCC=mirror_annexb.dump \
target-probe/release/examples/mirror_e2e.exe 192.168.0.37:52266 60 15
```

判读（人眼）：

1. 出画面 → 根因是「它把 AVCC 长度前缀当负载读了」，接收端侧的 NAL 拼写要进阶梯。
2. 仍无画面 → 明文这条路在乐播上穷尽（分帧、拆包、NAL 拼写各证伪一次）。

实际跑了四场（`e2e_annexb_1..4.log`，同一引脚、同一档位）：

| 日志 | 时长 | 结果 |
|---|---|---|
| `e2e_annexb_1.log` | 30 s / 15 fps | 32 图 0 停顿，`TEARDOWN 200 OK` |
| `e2e_annexb_2.log` | 60 s / 15 fps | 224 图 0 停顿，`TEARDOWN 200 OK`，首图 33438 B、0 拆包 |
| `e2e_annexb_3.log` | 120 s 计划 | 43 s、393 图后被对端断开（`10053`，控制口先关，TEARDOWN 未送达）——乐播服务跑到第三场的老毛病 |
| `e2e_annexb_4.log` | 90 s 计划 | 握手第一条 `POST /pair-setup` 就 10060：服务已死，需要重开播页 |

发出去的内容已离线自证（避免「发的是黑屏」这类误判）：`AEROSEND_DUMP_AVCC` 落 225 条明文记录
（1 条配置 + 224 图），剥掉 5 字节记录头拼成 `annexb_check.264`，开头即
`00 00 00 01 67 42 c0 1e …`（SPS），ffmpeg 解 60 帧**无一条报错**，
`signalstats YAVG ≈ 94.9`（亮内容，非黑），第 1 帧 PNG 是清晰的真实桌面。
所以这一格人眼仍无画面，判据落在接收端，不在我们发的字节。

## 七、补上缺失的那条密钥腿：ANNOUNCE + `rsaaeskey`/`aesiv` + 原键 AES-CTR

按第五节的读法，这一腿是发送端唯一还没问过乐播的问题，实现全部来自公开材料：

- 新模块 [announce.rs](../src-tauri/src/airplay/announce.rs)：随机 16 字节 AES 密钥与 16 字节 IV，
  密钥用 AirPlay 公钥做 **RSAES-OAEP(SHA-1, MGF1)** 包装（CNG，与本项目接收端
  `crypto::RsaIdentity` 同一套），拼出带 `m=video 0 RTP/AVP 110` + `m=audio 0 RTP/AVP 96`、
  两条 `a=rsaaeskey:` / `a=aesiv:`、`a=framesize:` / `a=framerate:` 取自接收端广告的 SDP。
- 会话侧 `announce_media_key()` 在 AP1 分支里、带密钥 SETUP 之前发
  `ANNOUNCE *` + `Content-Type: application/sdp`；`200` 才算成功，被拒只 `warn!` 并回落原形状。
  一旦成功：SETUP **不再携带任何密钥材料**（`ekey`/`eiv` 都不发，避免同时给两条互斥的密钥声明），
  `eiv` 用 ANNOUNCE 里那条，`aes_key` 用解包出来的那条。
- 封条由此第一次成为可问的变量：`AEROSEND_MIRROR_SEAL=derived|fairplay|clear`
  （`fairplay`/`raw`/`rawkey` 都映射到「原键不派生」），并在启动时 `warn!` 一行证明代码路径跑到。

离线自证（不消耗乐播）：

- `airplay::announce` 两测——它生成的 SDP 交给**本二进制自己的接收端**
  （`receiver::airplay::rtsp::Sdp::parse` + `RsaIdentity::unwrap_aes_key`）能还原出同一把
  AES 密钥与 IV；SDP 里 framesize/framerate/m-line 与广告一致、`a=rsaaeskey:` 恰好两条。
- `airplay::handshake` 两测——ANNOUNCE 只发一条、体是 SDP、密钥可还原；HTTP 拼写的会话不发 ANNOUNCE。
- 套件结果：`cargo test --lib` **368 passed / 0 failed / 5 ignored**（`--test-threads=1`）。
- **跨实现核对**（自己解自己只能证明两端一致，不能证明线上格式对）：新增
  `examples/announce_dump.rs` 把真实要发出去的 SDP 打到 stdout、把随机的 AES 密钥/IV 打到 stderr，
  校验脚本 `C:\Users\Public\aerosend-verify\check_announce.cjs` 用 **OpenSSL（node crypto）**
  和**第三方源码里的 AirPlay 私钥**（airplay-esp32 `rtsp_rsa.c` 的 PEM）去解 `a=rsaaeskey:`，结果：

  ```text
  our DER base64 == reference body : true      ← 内置的就是那把公开密钥（模数逐字节相同）
  reference public key == ours     : true
  wrapped length                   : 256       ← 2048 位
  aesiv length                     : 16 | matches the key file: true
  OAEP-SHA1 unwrap, REFERENCE key  : 28249af41816eb5d5ae5403ae1ab9209
  the sender made up               : 28249af41816eb5d5ae5403ae1ab9209
  EQUAL                            : true
  OAEP-SHA256 also opens (should be false): false   ← 负向锚点：换哈希就解不开
  ```

  即：填充方案（OAEP-MGF1-SHA1、空 label）、密钥身份、256 字节长度、`aesiv` 的 16 字节
  都按第三方实现判过一次，且带一个负向锚点。

跑法（一场只问这一件事）：

```bash
RUST_LOG=info AEROSEND_AP1_ANNOUNCE=1 AEROSEND_MIRROR_SEAL=fairplay \
AEROSEND_MIRROR_FRAMING=prefixed AEROSEND_E2E_RES=480 AEROSEND_E2E_KBPS=600 \
target-lebo/release/examples/mirror_e2e.exe 192.168.0.37:52266 60 15
```

判读规则先写下：`ANNOUNCE` 被拒 → 这条腿归它自己的 FairPlay 身份，第三方发送端不可达；
`ANNOUNCE` 200 且出画面 → 根因确认，进梯子默认档；`ANNOUNCE` 200 仍无画面 → 密钥已交到手
却不渲染，剩下的问题在媒体传输形状本身。

实测（2026-11-05，两档都跑到发画面，机器侧证据齐全）：

| 会话 | 分辨率 / 码率 | ANNOUNCE | 首图与拆包 | 存活 | 人眼 |
| --- | --- | --- | --- | --- | --- |
| `mirror_e2e`（480p/600k） | 854x480 | `200 OK`，SDP 1188 字节 | 全程整记录，0 拆包 | 111 s、568 图、2.7 MB 后被 RST | — |
| 产品路径（app，CDP 起流） | 1920x1080 / 4000k | `200 OK`，同一行日志 | 首图 94677 字节 → **1 张被拆成多记录**（上限 65407） | 17 s、269 图后被 RST | ② 仍是「正在投屏」加载圈 |

产品那场的日志逐条证明代码路径跑到（`app_lebo_1.log`）：

- `the receiver's pair-verify reply does not verify against the key it advertised … the exchange
  is completed without a key` + `pair-verify completed without a verified signature; continuing
  on the same connection with the legacy session with no key` ——**旧安装版那个硬报错弹窗已经不存在**，
  当前构建在签名验不过时继续用同一条连接把会话走完（任务 #72 的答案）。
- `fp-setup select: 200 OK (142 bytes)` → `fp-setup key message: 200 OK (32 bytes)`（M3/M4 走完）。
- `the media key is announced as an SDP attribute: 1188 bytes of body, asked for by AEROSEND_AP1_ANNOUNCE`。
- `AirPlay 1 mirror cipher: announced: the AES key wrapped under the AirPlay public key in an
  ANNOUNCE body, which is the key a receiver in the RAOP line can hold`。
- `mirror seal pinned to fairplay (AEROSEND_MIRROR_SEAL)` ——公告的 `aesiv` 是 16 字节，
  所以封条分支第一次真正被读到：这一档发的是**原键 AES-CTR(公告密钥, 公告 IV)**，不派生。
- `SETUP (stream 96)` 仍 `604 Internal Audio Server Error`，会话按视频单腿继续。

判读落在规则第 3 条，但要按拆包规则把两档分开：**480p 那档（0 拆包）才是这一格的干净判定**，
1080p 那档因为唯一的 IDR 被切成多条记录，按方法论本就不能出画面，它的人眼结论只算旁证。
所以确认的结论是：`ANNOUNCE` 200 + 原键封条 + u16 前缀整帧记录，乐播收下全部字节、活到 111 秒、
仍不渲染。密钥这一腿不再是问题；剩下的是**同一把密钥怎么被用在流上**——`AEROSEND_MIRROR_SEAL`
的另一档（`derived`：由公告密钥再走 `SHA-512("AirPlayStreamKey"/"AirPlayStreamIV")` 派生一对），
是这一腿上唯一还没问过乐播的封条形状（下一格，一个变量）。

另有一条从参考源码读出来的判读，能解释为什么带 `ekey` 的 SETUP 一律 `603`：参考实现
（UxPlay `lib/fairplay.c`，本地 `ref_fairplay_playfair.c`）的 `fairplay_handshake` 把发送端的
164 字节 M3 原样存下、`fairplay_decrypt` 一律用 `default_sap` 解 `ekey`；也就是说**能解出我们
`ekey` 的前提是接收端也用工厂 SAP**。乐播的 M2 是一张 142 字节的固定非工厂证书（第三方自己的
FairPlay 身份），它的 SAP 就不是 `default_sap`，我们算出的会话密钥与它算出的不是同一把，
于是 `603`——这一格不是我们报文写错，而是那条腿在数学上不可达。早一代（ANNOUNCE）恰好是
唯一不需要接收端私钥的密钥通路，也正是这一档被 `200` 收下的原因。

**这条推断在本轮被自己的对照实验钉死了（2026-11-05 19:14，`e2e_announced_keys_lebo.log`）**：
上面那个 `603` 是在「什么都没公告」的会话上量到的，所以还有另一种读法——RAOP 形态的服务器把
密钥处理器挂在「会话已被公告」这个状态上，`603` 说的不是密钥而是顺序。于是加了一档
`AEROSEND_AP1_ANNOUNCED_KEYS=1`：先 `ANNOUNCE`（`200 OK`，SDP 1188 字节），再把 `ekey`/`eiv`
折进 stream 110 SETUP。实测乐播**依旧 `603 Handshake Auth Error`**。判据是状态码本身，不用人眼：
`603` 与公告无关，它拒的就是这把 `ekey` 的内容 —— 即它的 SAP 不是工厂 `default_sap`，
而我们只能算工厂 SAP 的那一把。FairPlay 这条腿对第三方发送端不可达，写死，不再重跑。

同一场的两处自我更正（都已改代码，不只是记档）：

- 会话在带密钥 SETUP 被拒后**掉到了明文**，而日志仍打印 `AirPlay 1 mirror cipher: announced: …`
  ——日志在说谎。判据是「决定性探针必须在自己的日志里自证」，所以 cipher 分支改成按真正生效的
  声明打印（`fairplay_claim` / `announced && encrypt_video`），并且被拒后不再回落明文：
  公告出去的密钥是它回答过 `200` 的那一条声明，会话继续用它（`handshake.rs`）。
- 顺手否掉一个我自己起的假设：RAOP 的腿是 `ANNOUNCE → SETUP → RECORD`，会不会缺第三条腿？
  查代码 `start_recording` 本来就挂在镜像路径上（[handshake.rs:557](../src-tauri/src/airplay/handshake.rs)），
  乐播对它回 200 —— 假设不成立，而且**没有为它消耗任何一场会话**。

只读探测同时补上了一条选档依据（同一台，不建会话）：`OPTIONS *` 的
`Public: ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER, POST`
——方法表以 `ANNOUNCE` 开头且含 `RECORD`，正是任务 #69 要的「按回答判定实现了哪几条腿」的位。

## 八、验证边界（诚实声明）

- 「有画面」只有用户人眼能判定；本报告所有绿灯都以人眼锚点收尾，日志只用于定位。
- 乐播的 AirPlay 服务跑一两场会话就消失（且 Android 后台会冻结监听套接字：connect 成功但
  不回包），因此每场运行都是稀缺资源，档位用环境变量钉死，不做无目的重跑。
- 本机 release 单元套件本轮结果：360 passed，3 个 `upnp::media_server` 回环用例在并发下
  报 10054；单跑该模块 16 passed / 0 failed（`--test-threads=1`），非本次改动引入。

## 九、603 的第二义：会话没被「描述」过（2026-11-05 19:34–19:46，端口 52244）

> **本节结论已被同一台乐播在 19:57 推翻，见第十节。** 两格之间唯一的差别不在
> 「公告在前还是在后」，而在接收端自己处于什么状态；表格保留，是因为它记录的确实是
> 当时观察到的两个答复。

产品路径在乐播上弹「握手失败」（用户截图），零变量复现同一句话：

```
the stream SETUP was refused (SETUP (stream 110) was refused: 603 Handshake Auth Error);
asking for the video the legacy way
… the receiver took neither a stream SETUP nor a UDP transport:
SETUP (video over UDP) was refused: 604 Internal Audio Server Error
```

关键在**这条 SETUP 里根本没有密钥**（`keys` 已空，`unencrypted` 为真），它仍被 `603` 拒。
把同一台、同一端口、同一请求体的两档并排放：

| 会话 | 前置 | 不带密钥的 stream 110 SETUP | 之后 |
| --- | --- | --- | --- |
| 19:34 `e2e_audio_transport_lebo.log` | `ANNOUNCE` 200（SDP 1188 字节） | **`200 OK` + dataPort** | 首图 30272 字节 0 拆包、94 图、22 s 后被 RST |
| 19:45 `e2e_plain_lebo.log` | 什么都没公告 | **`603 Handshake Auth Error`** | 落到 UDP 腿 → 604 → 硬报错弹窗 |

单变量成立：`603` 除了「拒这把 `ekey` 的内容」（第七节），还有一义是
**「这条会话还没被描述过」**——RAOP 状态机的顺序规则（`ANNOUNCE` 描述 → `SETUP` 绑定 →
`RECORD` 起流）是真的，而且它不需要任何密钥就能验证。第七节里那句
「不带密钥的 SETUP 回 200」之所以成立，是因为那一场里 `ANNOUNCE` 已经先被收下——
当时没把这两件事分开，是本轮的第三处自我更正（更正的方式是把它写进默认梯子，而不是只写进文档）。

于是默认路径新增一档（[handshake.rs](../src-tauri/src/airplay/handshake.rs)）：stream SETUP
被 `603` 拒、且此前什么都没公告过时，**先发一次 `ANNOUNCE`（RSA-OAEP 包裹的会话密钥 +
明文 `aesiv`），再在同一条连接上重问 SETUP**；只试一次，再拒就是它的答案。
配套修了一个会致命的细节：会话的 IV 现在跟随公告里那 16 字节
（`eiv: announced.map(claim.iv).unwrap_or(eiv)`），否则密钥交到手、IV 却是本地随机数，
两侧解出的 keystream 不同，画面永远是不含信息的噪声。

判据（不需要人眼）：新增测试
`a_receiver_that_binds_only_after_the_stream_is_described_is_announced_to`——桩接收端在未公告时
回 603、公告后回 200，断言请求顺序是 `SETUP → ANNOUNCE → SETUP`、`data_port` 落在重问的那条上、
`encrypt_video` 为真，并且**把 ANNOUNCE 的 SDP 正文按接收端的做法解回来**，
逐字节等于会话用来封流的密钥。全量 371 项测试通过（0 失败），
`603` 之外的接收端不会走进这一档，第七节列过的已正常接收端不受影响。

同场补的两条腿的判决：

- **音频的 `Transport:` 形态（任务 #74）关闭**：`AEROSEND_AP1_AUDIO_TRANSPORT=1` 发出
  `RTP/AVP/UDP;unicast;client_port=…` 的 stream 96 SETUP，乐播回
  `604 Internal Audio Server Error`；回落后 plist 形态这一次**反而 `200 OK`**，
  端口 `(47347, 38955)`、951 包 AAC 真实发出（`Mirror audio live … on UDP 38955`）。
  也就是说它不是「没有音频腿」，而是「只认 plist 那一种问法」。
- **RAOP 音频（L16）这条判别路走不通**：新加的 `AEROSEND_RAOP_KEYS` 让 ANNOUNCE 带上
  `a=rsaaeskey`/`a=aesiv` 并用连续 AES-CTR 只封载荷（12 字节 RTP 头保持明文，
  测试 `an_announced_audio_key_survives_the_wrap_and_the_seal` 把「包出去能解回来」
  与「一条 keystream 跨两个包」都钉住）。实测乐播对 RAOP 的 `SETUP *` + `Transport:`
  一律 `604`（明文与带密钥两档都一样，`raop_keys_lebo.log`），
  ANNOUNCE 却回 `200` ——它收下描述但不给音频绑端口，
  所以「它到底有没有 AirPlay 私钥」这个判别不能靠耳朵在乐播上做。

## 十、同一台乐播换了认证栈：603 不再由「有没有描述」决定（2026-11-05 19:55–20:20，端口 52244）

用户报告的是**最新版乐播**上的产品弹窗。零变量复现（默认梯子，480p/600k，不拆 IDR）：
`SETUP(603) → ANNOUNCE(200) → SETUP(603) → UDP(604)` → 硬报错。也就是说第九节写进默认的
那一档**在最新版上不成立**；把它判死的是同一台、同一端口上的对照格：

| 时刻 | 档位 | 结果 |
| --- | --- | --- |
| 19:34 | 先 `ANNOUNCE` 后 `SETUP`（`AEROSEND_AP1_ANNOUNCE`） | `200 OK` + dataPort，94 图 |
| 19:55 | 默认梯子：`SETUP → ANNOUNCE → SETUP` | 第二次仍 `603` → `604` |
| 19:57 | 先 `ANNOUNCE` 后 `SETUP`（同 19:34 那一格） | **`603` → `604`** |
| 20:03 | 同上 + 验签结论落进日志 | `603` → `604` |
| 20:15 | `ANNOUNCE` 打在会话自己的 URI 上（新档 `AEROSEND_AP1_ANNOUNCE_SESSION`） | `603` → `604` |
| 20:09 | `ANNOUNCE` 后把控制通道切到 pair-verify 密钥（新档 `AEROSEND_AP1_ENCRYPT_CONTROL`） | 它连 `POST /fp-setup` 都不答了（10060） |

19:34 与 19:57 是同一格、同一台、同一端口，答复却相反 —— **变量在接收端自身，不在
公告的顺序**。第九节把结论建立在一格没有重复过的观察上，是本轮第四处自我更正。

只读探测器给出的新事实（`dialect_lebo_52244.log`，不建会话、不推流）：

- **这台乐播现在跑真配对栈**：`pair-verify` M2 的签名**能用它 `/info` 里公布的那把 32 字节
  密钥验通过**（旧版公布的是 22 字节 + 10 个 0，签不通）。`AEROSEND_AP1_ENCRYPT_CONTROL`
  那一档同时说明它的控制面仍是明文 RTSP：一旦这条连接切到 HAP 封包，它一个字都不回。
- `_raop._tcp` 与 `_airplay._tcp` 仍然**同端口 52244**（没有独立的镜像端口可换）。
- `Public:` 仍含 `ANNOUNCE`，`fp-setup` 的 M4 仍是回显我们 M3 的末 20 字节，
  `/server-dinfo` 404、`POST /feedback` 200。

因此 `603` 在这版上的读法只剩两条，都不再由发送端能改的东西决定：
它要么在等一把**它自己能解出来的媒体密钥**（FairPlay 设备密钥那条腿，第七节的结论），
要么它的镜像模块此刻根本不在接客（这台设备的服务跑几场就退化，第八节记过）。
两者的判别都需要**重启乐播后、按「一格一变量、并且把同一格正反各跑一次」重做**，
外加人眼确认屏幕上是否出现配对码/确认提示 —— 若出现码，产品侧要走的是已实现的
配对输入（任务 #34/#35），而不是继续加梯子档位。

代码侧本轮的落点（全部保持默认路径不变，新行为一律由开关钉住）：

- 验签结果写进日志（`pair-verify verified against the key the receiver advertised…`），
  第六节说的「负面结果要自带证据」在这里同样成立：现在的日志能直接区分
  「它跑了认证交换」与「它只是把播报当装饰」。
- `announce_media_key` 增加 target 与「为什么发这次公告」两个参数：日志现在打的是
  `announced as an SDP attribute to rtsp://192.168.0.37:52244/2200968268 …`，
  不再把梯子触发的那次公告误标成「由 `AEROSEND_AP1_ANNOUNCE` 要求」。
- `RECORD` 与 `ANNOUNCE` 一起跟随会话 URI（同一档位内三件事必须一致，否则等于同时改两个变量）。
- 第九节那一档保留（对「只缺描述」的接收端仍是正确答案），注释改成两义并列，
  并把本轮对照表写进去；新增测试 `an_announcement_can_be_addressed_at_the_session_it_describes`
  钉住 target 真的进入了请求行。全量 **372 项测试通过（0 失败）**。

## 十一、绑定门找到了：连接上必须先有一次「会被 603 拒的带密钥 SETUP」（2026-11-05 20:25–20:35，端口 52244）

第十节留下「同一格正反相反，变量在接收端自身」。把六场的**请求序列**逐行对齐之后，这个结论站不住：
相反答复从来不是同一格，差别在**第一个 stream SETUP 里有没有密钥**。本轮第五处自我更正，也是对自己不利的一边：

| 时刻 | 日志 | 这条连接上 SETUP 的顺序 | 裸绑那一次 | 会话寿命 |
| --- | --- | --- | --- | --- |
| 19:34 | `e2e_audio_transport_lebo.log` | 带 announced `ekey` → **603** → 不带密钥 | **`200` + dataPort 38865** | 22 s 后 RST |
| 20:27 | `e2e_keyed_then_plain_lebo.log` | 带 announced `ekey` → **603** → 不带密钥 | **`200` + 37753** | **92 s**、380 图、3943 音频包、0 拆包 |
| 20:29 | `e2e_clear_on_keyed_bind_lebo.log` | 同上（封流钉成明文） | **`200` + 39405** | 75 s、281 图 |
| 20:33 | `e2e_forced_fairplay_key_lebo.log` | 带 **FairPlay** `ekey` → **603** → 不带密钥 | **`200` + 40567** | 49 s、122 图 |
| 19:45 / 19:55 / 20:03 / 20:15 | `e2e_plain/default_ladder/verdict/announce_uri_lebo.log` | **不带密钥就是第一个 SETUP** | **`603`** → UDP 腿 `604` → 硬报错 | 不成立 |
| 20:30 | `e2e_bare_announced_lebo.log` | 带 announced `ekey` → 603 → 不带密钥（裸记录分帧） | **`200` + 41863** | **6.5 s** 即 RST，仅 18 图 |

所以：

- **绑定门 = 「先交一次密钥、被拒，再裸绑」**。密钥本身被拒（`603`）不是障碍，而是入场券：它的 RAOP 状态机在拒掉那次密钥声明之后才允许裸 SETUP 绑上。公告在前还是在后、公告打在 `*` 还是会话 URI、pair-verify 是否验签、控制面是否切 HAP —— 第十节逐条试过，都不是它。
- 这把「603 的两义」收成一个：**它拒的是那把密钥的内容，不是请求的位置**。第九节那一档之所以看似成立，是因为 19:34 那一格里「公告在前」与「先拒密钥再裸绑」两件事同时为真——是混杂变量，不是因果。

**分帧是机内可判的（不需要人眼）**：同一个绑定形态、同一把封流密钥，只把 `AEROSEND_MIRROR_FRAMING` 从 `prefixed` 换成 `bare`，会话从 75–92 秒缩到 **6.5 秒即被 RST**（正锚：20:27/20:29 两格除分帧外完全相同）。一个不解析媒体流的接收端不会因为分帧改变寿命；**它按 u16 长度前缀读这条 TCP 流**，这一点现在是实测结论，不再是从截断反推的假设。

**密钥矩阵按构造收口**：它能被递出密钥的两条路都试过了，且都在同一批会话里当场被拒 ——
`SETUP` 里的 FairPlay `ekey`（`the key-bearing stream SETUP was refused … opening the session in the clear`）、
`ANNOUNCE` 里 RSA-OAEP 包裹的 `rsaaeskey`（第七、八节）。一个拒收发送端全部密钥声明、却仍愿意绑定并吞下 2.3 MB 媒体的接收端，
只可能按一把**发送端从未交给它的密钥**在解；出厂 SAP 能推出来的那把我们手里就有，已随 20:33 那格一并判掉。
剩下的就是它自己的 FairPlay **设备密钥**（授权材料）—— 这不是协议没打通，而是授权边界，
`shares_factory_sap` 判「证书不是出厂四张常量之一」正是为它准备的分支。

**音频侧本轮新增一档，因为旧观察不可归因**：镜像音频的加不加密跟随 `session.encrypt_video`
（[stream/mirror.rs:473](../src-tauri/src/stream/mirror.rs#L473)），所以「密钥格里的静音」根本没法回答「它读不读明文」。
`AEROSEND_MIRROR_AUDIO_CLEAR=1` 在 [stream/mirror_audio.rs:104](../src-tauri/src/stream/mirror_audio.rs#L104)
只把音频单独降级成明文、绑定与视频都不动，并打一行 `mirror audio seal pinned to clear` 自证。
待判：明文音频出声 = 它读明文载荷，那视频黑屏就只剩载荷格式（Annex-B/AVCC、分辨率档位）可走；
明文音频仍不出声 = 耳朵在这台设备上失效，转做机内判据（分帧差分已经给出第一个可用的）。

20:33 那格的实际载荷是**明文视频 + 明文音频**（`encrypt_video` 在密钥被拒后置假，seal 钉不住一条不加密的会话），
人眼结论以那一场的答复为准；若仍是黑屏，则「明文不读」与「 announced 不读」两格都在同一绑定形态上成立，
本产品线对这台接收端的结论就固定在第十一节末尾那句授权边界上。

代码侧本轮落点（默认路径未变）：`AEROSEND_MIRROR_AUDIO_CLEAR`（仅钉音频封流，带自证日志行）；
`cargo check --release --example mirror_e2e` 通过，全量套件仍需在下一格前复跑。
