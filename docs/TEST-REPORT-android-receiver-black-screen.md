# 安卓接收端两条问题：镜像黑屏 与 连接被拒 —— 根因与修复报告

日期：2026-11-04。被测发送端：AirCast Studio（仓库 AeroSend）1.0 正式版源码。
接收端：192.168.0.37（安卓），上面跑两个接收应用。

## 现场测量（先量再改）

### 1. 这台机器现在到底在广播什么

`cargo run --release --example advert_dump`（12 秒）抓到的全部 AirPlay 广播里，
`.37` 只有一条：

```
--- 当贝投屏I7._airplay._tcp.local.
    host=Android_3cc10c2f18a74ad7beea27768c79db0a.local. port=39069
    addr=192.168.0.37
    TXT deviceid=6a:09:f1:95:7f:f5  model=AppleTV2,1  features=0x5A7FFFF7,0x1E
    TXT pk=b07727d6…（32 字节）  flags=0x4  vv=2  srcvers=220.68
```

**没有 7000 端口的广播**，但界面上「ALI-AN00-37[AirPlay] 192.168.0.37:7000」这张卡片还在。

### 2. 端口层面

`portprobe.ps1`（1.5 秒超时逐口试连）：

```
port 7000  = OPEN
port 39069 = CLOSED or REFUSED
ping=True
```

### 3. 7000 上是谁、说什么方言

`rawprobe.ps1` 直接对 `.37:7000` 发四种报文：

```
RTSP OPTIONS      → RTSP/1.0 200 OK  Public: ANNOUNCE, SETUP, RECORD, …  Server: AirTunes/211.3
HTTP GET /info    → HTTP/1.1 200 OK  application/x-apple-binary-plist (862 B)
                     其中 rmodel=AirReceiver3,1  model=AppleTV3,2  name="ALI-AN00-37[AirPlay]"
                     statusFlags=4  maxFPS=60  displays{1920x1080}  sourceVersion=211.3
HTTP GET /        → 501 Not Implemented
HTTP GET /feature-flag → 501 Not Implemented
```

即 **AirReceiver 3.1，只实现 AirPlay 1**；它当过发送端选中的接收端，任务 #36 就是在这台上打通的。

### 4. 一次真实镜像会话的全过程（`mirror_e2e`，RUST_LOG 打开）

```
fp-setup select: 200 OK (0 bytes)
fp-setup key message: 200 OK (0 bytes)
the receiver answered SETUP with a zero timingPort
Mirroring to "ALI-AN00-37[AirPlay]" on port 55383
Receiver advertises 1920x1080 at up to 60fps
…
summary: captured 140 sent 140 dropped 0 bytes 1.6 MB
```

发送端一条错误都没有，帧全部发完，TEARDOWN 还回了 200。**问题不在连接，在负载本身。**

## 问题一：黑屏 —— 两个根因假设都被肉眼证伪，剩下的判据只有接收端的屏幕

### 假设一：1.0 把「fp-setup 回 0 字节」误判成「不加密」——已被证伪

`git diff HEAD` 里 1.0 新增的这一处（`airplay/handshake.rs`）把明文/加密交给
`fp-setup` select 回包的长度决定：

```rust
let fairplay = !response.body.is_empty();   // ← select 回 0 字节 ⇒ false ⇒ 明文
encrypt_video: fairplay,
```

当时的推理是：AirReceiver 两步都回 200+0 字节，可它仍会按 FairPlay 派生的密钥去解，
于是明文上去解出来是垃圾。据此改回「永远派生 + 永远加密」，向 `.37:7000` 重投一场，
用户在接收端看着——**「没看到任何画面」**。

明文黑、加密也黑。这条分支不是根因（至多不是唯一根因），
上面那三条「它其实要求加密」的证据也就都撑不住：`TEST-REPORT-airplay-pairing.md:308`
和 221–243 行记的是「会话跑通、帧全发完、无错误」，那正是本节第一条测出来的状态，
**里面没有任何一次肉眼确认过的画面**。把「没有报错」当成「投屏成功」，就是这次绕远路的起点。

### 真正的偏差：对照 UxPlay 的接收端源码，四处都错在负载上

把 UxPlay master 的接收端源码取到本地逐行对照（`raop_rtp_mirror.c`、`mirror_buffer.c`、
`raop_handlers.h`）。128 字节小端头本身没有错——四个独立实现（UxPlay、shairplay-rust、
AirPlayer C#、AirSpan）读的是同一张偏移表。错的是头里的**取值**和**时序**：

| # | UxPlay 的读法（源码依据） | 我们此前发出去的 | 后果 |
|---|---|---|---|
| 1 | `packet[4]=0x00, packet[5]=0x10` 是 IDR，非 IDR 是 `0x00 0x00`（`raop_rtp_mirror.c` 的 payload type 注释） | 永远写 `payload_type=0`，关键帧和普通帧在接收端长得一模一样 | 接收端等不到「可以起解码器」的信号 |
| 2 | 未加密的 SPS+PPS 包 option 恒为 `0x16 0x01`（同文件，h265 是 `0x1e 0x01`） | AirPlay 1 路径写 `option=0`，只有 AirPlay 2 写 `0x0116` | 参数集被当成普通包跳过 |
| 3 | 「SPS+PPS 包后面紧跟一个时间戳**完全相同**的 IDR 包」，时间戳不一致就把参数集丢掉（`prepend_sps_pps && ntp_timestamp_raw != ntp_timestamp_nal` → discard） | 每场会话发完参数集后，用**另一次** `ntp_now()` 发 IDR，两个时间戳必然不同 | 参数集被丢弃，解码器永远起不来 ⇒ 黑屏 |
| 4 | 「0x02 0x00：每秒一次的无负载保活包」（同文件） | `write_heartbeat()` 只在 ChaCha 分支生效，AirPlay 1 一个都不发 | 空闲时接收端先超时 |

第 3 条单独就能解释「一直黑、且不自愈」：参数集丢了，后面每一个 IDR 都没有配套的 SPS/PPS。

### 修复

`airplay/mirror.rs`：

- 新增 `PAYLOAD_IDR = 0x1000`、`OPTION_CODEC = 0x0116`；`write_video` 在关键帧上写 IDR，
  AirPlay 1 与 AirPlay 2 两条路径都写。
- `pending_stamp` 从 `Cipher::Chacha` 提到 `MirrorWriter`：`write_codec_config` 记下自己用的
  时间戳，紧随其后的那一帧**复用它**，之后的帧再回到自己的时钟。
- `write_codec_config` 的 option 不再分方言，一律 `0x0116`。
- `write_heartbeat` 去掉 ChaCha 门槛，AirPlay 1 同样每秒发一次 `type=2, option=0x001e` 的空包。

`airplay/handshake.rs`（密钥那一半，重新按实测来）：

- `stream_keys` 的 ECDH 前置散列改为**条件执行**（UxPlay 的规则：pairing 给了 `ecdh_secret`
  才 `SHA-512(aeskey ‖ ecdh_secret)`，「old protocol」客户端不哈希），空切片就是「本场没有配对」。
- `run_fp_setup` 现在返回 `(key_message, 接收端有没有交出 FairPlay 证书)`。
  select 回空body = 它没有证书 = 它无从得知我们在本机随机构造的 164 字节里藏了什么，
  这种会话就明文发送（`.37:7000` 实测 0 字节 ⇒ 明文）；
  自家接收端与 Hub 都回 **142 字节**，仍然加密，链路不受影响。

### 假设二也被肉眼证伪：格式修完仍然黑屏，问题回到「明文还是加密」

18:26 装好含四处格式修复的新版，用户在 `.37:7000` 上点的仍然是**黑屏**
（18:35 用同一份代码的 example 复跑 35 秒：463 采集 / 462 送出 / 0 卡顿 / TEARDOWN 200）。
于是四个变量凑成了一张 2×2，只有右下格没测过：

| 头部格式 | 明文（`encrypt_video=false`） | FairPlay 3 AES-CTR（`true`） |
| --- | --- | --- |
| 旧（1.0 及以前） | 黑（18:18，PID 24076 = 16:36 构建） | 黑（17:4x，「没看到任何画面」） |
| 新（四处修复后） | 黑（18:26 安装版 + 18:35 example） | **待判**（18:49 已投，35 秒 164 帧 0 卡顿） |

顺带把「回 0 字节 ⇒ 它无从得知密钥」这条推理也推翻——它正是上面那格选错的原因：

- `fairplay::decrypt_aes_key(key_message, ekey)` 用的是**硬编码的 DEFAULT_SAP**
  （`fairplay.rs:102`）加上**我们自己发出去的 164 字节 key_message**；
- 接收端只要读过我们那个 `POST /fp-setup` 就能算出同一把 `aes_key`，
  再按 `stream_keys` 的规则（`"AirPlayStreamKey"/"AirPlayStreamIV" ‖ 十进制 streamConnectionID ‖ eaes`）
  推出流密钥——**它不需要交出任何证书也能加密**；
- 所以 select 回 0 字节只说明「它不展示 FairPlay 证书」，不说明「它不会解密密钥」，
  用它当明文/加密的开关是过度解读。

改法（`handshake.rs`）：AirPlay 1 路径恢复「永远派生」，明文/加密不再由回包长度决定，
而是留一个只在真机 A/B 期间有意义的开关：

```rust
let aes_key = fairplay::decrypt_aes_key(&key_message, &ekey)
    .ok_or_else(|| anyhow!("the FairPlay unwrap produced no key"))?;
let encrypt_video = std::env::var_os("AEROSEND_AP1_CLEAR").is_none();
```

`run_fp_setup` 退回只返回 key message，回包长度降级成一条 info 日志。
默认加密（AirPlay 1 的标准做法），`AEROSEND_AP1_CLEAR=1` 一场明文，
两种都不要再靠「会话没报错」来判断，只能看接收端的屏幕。

### 下一个单变量：编码 profile —— 打之前就该先量，因为它是个空变量

2×2 打满之后，剩下的候选似乎不在头部与密钥上，而在**接收端的解码器肯不肯收这一路流**：
直觉是 libx264 默认给 High profile（CABAC + 8x8），安卓侧解码器不接受时不报错、
什么都不画，从发送端看和黑屏一模一样。于是加了 `AEROSEND_X264_PROFILE` 做单变量对照。

**对照结果是两边相同**，因为这个前提本来就没量过：

```
dump52.bin（18:27，无开关）        profile_idc 0x42   level 40   spsLen 24
dump-baseline.bin（11:12，=baseline） profile_idc 0x42 level 40   spsLen 24
```

`-preset ultrafast -tune zerolatency -bf 0` 已经把 x264 压到 **Constrained Baseline**
（关 CABAC、无 B 帧，profile 自动降级）。也就是说本场从头到尾发的都是最容易解的一路，
而且 316 帧能被 ffmpeg 全解通过。profile 这条假设作废。

教训记在这里：**要对照的变量必须先证明它两边真的不同**（读 SPS 第 2 字节就够），
否则一场真机判据被花在一个 no-op 上。

### 接收端自己也会僵死：判据之前要先确认它还活着

11:02 用裸 socket 对 `.37:7000` 发了三次未完成的 `POST /fp-setup`（三种 M1 变体，
全部 6 秒无应答），之后连 `GET /info` 都不答了，而 TCP 依然 accept：

```
port 7000 : OPEN          port 39069 : closed/refused      ping: True
-> GET /info HTTP/1.1     （5 秒后）GET /info failed: … os error 10060
```

也就是说 AirReceiver 会进入「只接受连接、不处理请求」的僵死态。这种状态下投屏
**照样能连上、照样能塞进去几 MB**（内核缓冲 + 它的 accept 线程还在），画面必然全黑。
所以每场判据之前要先跑一次 `info_dump`：`GET /info` 有 200 才算接收端活着，
否则先让用户在手机上把 AirReceiver 退出重开、停在投屏页面，再谈画面。

顺带把它的身份钉住了（`GET /info` 的 862 字节 plist，`info_dump` 现在会把全部键打出来）：

```
model "AppleTV3,2"   rmodel "AirReceiver3,1"   name "ALI-AN00-37[AirPlay]"
sourceVersion "211.3"   features 0x85a7ffef7   vv 2   pk (present)
statusFlags 0x4         displays 1 item
```

`pk` 有值 = 它确实带着 FairPlay 公钥，`fp-setup` 回 0 字节不是「它不做加密」，
而是它对我们那 16 字节 opener 的回应方式。legacy 路径的 opener 已换成标准 SAP M1
（尾部 `04 02 00 03 bb`；此前是 `FPLY 03 01 01 00` + 8 个零，
正是 四之八 里 macOS 回 403 的同一个原因）。

### 下一个单变量：编码 profile

2×2 打满之后，剩下的候选已经不在头部与密钥上了，而在**接收端的解码器肯不肯收这一路流**：
libx264 默认给 High profile（CABAC + 8x8 变换），安卓侧解码器不接受时不会报错，
只会什么都不画。`AEROSEND_X264_PROFILE=baseline` 把这一路压成 universally-decodable
（CAVLC、无 8x8），是成本最低的一次单变量对照；等接收端复位后先打这一发。

### 一条方法论：自洽陷阱

发送端和自家接收端是同一批人按同一份理解写的，`FrameHeader::parse` 两边连
`payload_type & 0xff` 的掩码都一样——**格式写错了，自己测自己永远测不出来**。
所以这轮的对错判据换成两样：UxPlay 的源码偏移，以及新加的单元测试
`an_airplay_1_key_frame_pairs_with_its_parameter_set`，它按线上字节直接断言
`header[5]==0x10`、`option==0x0116`、IDR 时间戳等于参数集时间戳、保活包是空负载，
并用同一条 keystream 解回来比对 AVCC。

### 负载对不对：不靠人眼的独立锚点

「画面黑」有两种完全不同的原因：送上去的字节根本不是能解的码流，或者码流没问题但接收端
不认这个封装。前者可以机器判，所以把发送端在 socket 上的明文负载全量落盘
（`AEROSEND_DUMP_AVCC`，22 秒一场：409 帧），再用**与本项目无关的第三方解码器**验一遍：

```
node dump2annexb.js dump52.bin dump52.h264
  → codec configs 1, pictures 409, malformed records 0, annexb bytes 6267648
ffmpeg -i dump52.h264 -f null -
  → frame= 409 … 1920x1080, 30 fps      （-v error 一条都不输出）
ffmpeg -i dump52.h264 -vf blackdetect=d=0.1:pix_th=0.10 -f null -
  → 没有任何 black 区间
ffmpeg -i shot-002.png -vf signalstats,metadata=print:YAVG → 166.2   （亮画面，不是全黑）
```

409 帧**全部解得开**，抽出来的 PNG 是真实桌面（1.1–1.7 MB，YAVG≈166）。
也就是说：AVCC 封装、参数集、切片分组、码率与分辨率都没问题，
问题只可能出在接收端对**头部字段**的期待上——正是上面四处偏差所在的位置。

（第一版转换器把 PPS 读早了一个字节，ffmpeg 因此报 `non-existing PPS 0 referenced`。
十六进制对照线上字节 `… c8 f1 83 2a | 01 | 00 04 | 68 ce 3c 80` 证明错在转换器，
不在发送端：SPS 24 字节、pps-count `01`、ppsLen `00 04`、PPS `68 ce 3c 80`。）

### 判据的诚实边界

`.37:7000` 手上这一场跑了 40 秒、769 帧、0 卡顿、TEARDOWN 回 200，比加密那一版
「26–27 秒被 `10054` 复位」活得久；但加密那版**连跑两次，一次没断、一次 27 秒断**，
所以「活过 27 秒」不能算通过判据。画面到底出不出，只有用户在接收端看一眼才知道。

**这一条在 18:18 那次「还是黑屏」上差点反过来误导我们**：当时在跑的是
`C:\Users\戎耀会\AppData\Local\Temp\aerosend-release\release\aerosend.exe`
（PID 24076，**16:36 构建**，不含本轮四处格式修复），而 18:26:53 才装好的新版
（PID 42940，`%LOCALAPPDATA%\AirCast Studio\aerosend.exe`）压根还没被点过。
所以「格式修完还是黑」这个结论**尚未成立**，需要新版肉眼复测。
18:35 用 18:34 重新构建的 example 又跑了一场 35 秒：463 帧采集 / 462 帧送出 / 0 卡顿 /
TEARDOWN 200，等接收端画面判据。

### 根因（这一条是量出来的，不是猜的）：密钥报文的头写成了 M4 的应答头

前面四格（明文/加密 × 旧格式/新格式）都黑，说明变量不在负载上，而在**接收端有没有
一把能用的密钥**。于是把 FairPlay 这一层逐个量：

**一、FairPlay 本身没问题。** `airplay/fairplay_tables.rs` + `resources/fairplay/*.bin`
的全部常量与十张表，和 `omg_hax.h/.c` 逐字节比对**全部 IDENTICAL**（脚本
`tables_parity.js`：message_key 576、message_iv 64、z/x/t_key、default_sap 276、
static_source_1/2、initial_session_key 16、index_mangle 11、s1 10240、s2 36864、
s3 4096、s4 36864、s5–s8 1024、s9/s10 4096）。参考接收端 `playfair.c` 里算会话密钥
用的是**出厂的 `default_sap`**，不是它自己的私钥：

```c
generate_session_key(default_sap, message3, sapKey);   // 只依赖发送端发来的 164 字节
```

所以「我们发随机 ekey、两边各自 playfair-解出同一把 AES key」这个方案是**成立的**；
先前「没有真接收端能解我们的 ekey」那个推论就此证伪。

**二、FPLY 报文头的约定。** 12 字节头 = `FPLY` + 版本 `03` + `01` + **类型** + 3 个 0 +
**大端 u32 = 头之后的字节数**。这条约定由三方一致证实（helper 实际输出、
UxPlay/shairplay 的 `reply_message[]` 与 `fp_header`）：

| 报文 | 头 | 类型 | 声明长度 | 全长 |
| --- | --- | --- | --- | --- |
| M1 开场 | `46 50 4c 59 03 01 01 00 00 00 00 04` | 01 | 4 | 16 |
| M2 应答 | `46 50 4c 59 03 01 02 00 00 00 00 82` | 02 | 130 | 142 |
| M3 密钥报文 | `46 50 4c 59 03 01 03 00 00 00 00 98` | 03 | **152** | **164** |
| M4 确认 | `46 50 4c 59 03 01 04 00 00 00 00 14` | 04 | 20 | 32 |

（M3/M4 两行不是抄的：`fairplay-helper.exe m1` 与 `m3 <challenge>` 就在这台机器上跑，
输出 `M3 164 46 50 4c 59 03 01 03 00 00 00 00 98 03 …`，声明长度读回来正好 152。）

**三、我们发的是什么。** `handshake.rs::run_fp_setup` 把 `fairplay::FP_HEADER` 拷进了
164 字节密钥报文的前 12 字节——而 `FP_HEADER` 是 **M4 应答头**（类型 04、长度 0x14=20）。
于是报文一边是 164 字节，一边自称「类型 4、后面只有 20 字节」，`[12]` 还硬写了 mode 0
（真 M3 的 `[12]` 是 3）。接收端按头解析就收不到这个报文，也就没有密钥：

```
2026-11-04T11:14:41Z  fp-setup key message: 200 OK (0 bytes)      ← 修复前
```

**四、修复。** `run_fp_setup` 现在把密钥报文当 M3 发：优先用接收端 M2 的 challenge 调
helper 算出**真 M3**（164 字节、type 3、len 0x98、mode 3）；算不出来时退回随机报文，
但头照样写成 `FPLY 03 01 03 … 0x98`。退回路径不会算错密钥——`.NET` oracle 的 64 组
向量里 `[12]` 的 mode 0/1/2/3 **各 16 组都覆盖**，四种 mode 都验过。

```
2026-11-04T11:46:30Z  fp-setup key message: FairPlay M3 built from the receiver's challenge
2026-11-04T11:46:30Z  fp-setup key message header: FPLY type 3 payload 152 mode 3
2026-11-04T11:46:30Z  fp-setup key message: 200 OK (32 bytes)     ← 修复后
```

**32 字节 = M4 应答**（12 字节头 + 回显请求的 144..164）。这是这台接收端第一次在
fp-setup 上给出有内容的应答，也是它**接受了密钥报文**的免肉眼判据：之前所有格子跑的
时候，接收端手里根本没有密钥，明文/加密的 A/B 因此都测不出差异。

**五、接收端有密钥之后，把负载再过一遍权威表。** `raop_rtp_mirror.c` 里那段
「packet[4]+packet[5] / packet[6]+packet[7] 见过的值」的注释逐条对：

| 字段 | 权威值（iPad/AirMyPC/Mac 抓包归纳） | 我们线上实测（`keyed60.bin` 记录） |
| --- | --- | --- |
| 视频包 | `0x00 0x00`，option `0x00 0x00` | 同 |
| IDR 包 | `0x00 0x10`（type 5 NAL） | `PAYLOAD_IDR = 0x1000` 小端写出 `[4]=00 [5]=10` ✓ |
| SPS+PPS 包 | `0x01 0x00`，option `0x16 0x01` | `PAYLOAD_CODEC=1` + `OPTION_CODEC=0x0116` ✓ |
| 心跳 | `0x02 0x00`，option `0x1e 0x00` | 同 |
| 参数集后紧跟同一时间戳的 IDR | 必须 | 已有单变量测试守着 |

**只剩一处偏差**：avcC 的第 5 个字节。我们写的是 `0xe0 | 3 = 0xe3`，
Apple 抓包和 ISO/IEC 14496-15 都要求那 6 位保留位是**全 1**，即 `0xff`
（dump 出来实测 `01 42 c0 28 e3 e1 00 18 67 42 …`，第 5 字节正是 `e3`）。
低 2 位同样是 3、NAL 长度仍是 4 字节，宽松解析看不出来，但严格解析拿到的不是 avcC。
已改成 `0xfc | 3`，并把原来「`data[4] & 0x1f == 3`」这条把保留位当成了 0 的断言改成
`data[4] == 0xff`（`cargo test --release --lib`：**338 passed / 0 failed**）。

### 六、M4 到手之后仍然黑屏：这台接收端的 FairPlay 证书不是出厂那一张（20:2x 量出来的）

三次裸 `POST /fp-setup`（`C:\Users\Public\aerosend-verify\fp_cert.mjs`：只发 M1，不建会话、
不占接收端的镜像会话名额）：

```
body 142  46504c59 03010200 00000082 02 03 d0dab75f98066182…
body 142  46504c59 03010200 00000082 02 03 908b5f89474e8e7e…
body 142  46504c59 03010200 00000082 02 03 a1f7f9c9abd8f1ee…
```

**头一模一样**（FPLY、type 2、长度 0x82、`02 03` 即 mode 3——它读懂了我们的 M1 并选了对应证书），
**后面 128 字节每次都不重样**，而且与出厂 SAP 的固定证书
`src-tauri/src/receiver/airplay/fp_replies.rs::REPLIES[3]` 相差 126–128 字节。

对照锚点（同一条判据在自家接收端上为正）：我们自己的接收端、以及参考实现
AirPlayer 的 `AirTunesListener`，对同一个 M1 回的是**逐字节相同的常量**。
出厂 SAP 的证书就是出厂 SAP 的证书，不会变。

结论：这台设备跑的是带自己密钥材料的 FairPlay。它的会话密钥出自
`generate_session_key(设备自己的 SAP, 我们的 M3)`，发送端手上只有出厂 SAP，
**算出来的镜像密钥必然不是它的**。于是每一帧在它那里都被「解密」成噪声，屏幕全黑，
而它的 socket 照样把字节全部收走（1183 帧 / 0 卡顿 / TEARDOWN 200）——
「计数器全绿、人眼全黑」正是这个形状。AirPlay 1 的镜像密钥是**对称**的，
没有证书之外的第二个来源；Apple 泄露的私钥不在讨论范围内，也不会打进产品里。

顺带推翻我自己的一条判据：`AEROSEND_AP1_CLEAR` 那一场「明文也黑」**既不能**证明
「接收端没有我们的密钥」，**也不能**证明「密钥没问题、锅在负载」。那次的 SETUP
仍然交了 `ekey`/`eiv`，接收端于是照旧解密——明文进去、噪声出来，屏幕同样是黑的。
两种假设在这种跑法下**观察上等价**，所以先前那场 A/B 没有裁决力。
真正从未上过线的格子是「**完全不交密钥材料 + 明文**」。

修复（把「该不该加密」从猜变成读）：`airplay/handshake.rs::shares_factory_sap()`
拿 M2 的证书本身判定这场会话能不能共享密钥——能（常量或空应答）就维持
FairPlay AES-CTR；不能（设备自己的证书）就把整场会话声明成不加密：
`setup_keys()` 不再写 `ekey`/`eiv`，视频与镜像音频同时走明文
（`MirrorWriter` 与 `mirror_audio::spawn(…, encrypted, …)` 都听 `encrypt_video`）。
`AEROSEND_AP1_CLEAR` 保留为强制明文的那一格，判据不变。

回归：`cargo test --lib` → **341 passed / 0 failed / 5 ignored**。新增三条，其中两条是给
判据本身找正锚点的：
`a_certificate_of_the_receivers_own_is_not_the_shared_one`（出厂四张常量全认、
空应答认、差一个字节不认、设备证书不认）、
`the_select_answer_says_whether_this_session_can_have_a_key`（同一个 select 脚本、
两种证书 → 两种结论，密钥报文两边都仍是 164 字节）、
`a_session_without_key_material_names_no_key_in_its_setup`（不带密钥的 SETUP 里
`ekey`/`eiv` 都不在，但 `isScreenMirroringSession` 还在——它仍是那场镜像会话）。

### 七、把「设备自己的 SAP」这句推论改成量出来的事实（20:4x 裸探针）

上面那句「它跑的是带自己密钥材料的 FairPlay」是**推论**，不是测量。补了三组不建会话、
不占镜像名额的裸探针（`C:\Users\Public\aerosend-verify\fp_one.mjs`、`probe_stub.mjs`、
`probe_eps.mjs`、`getinfo.mjs`），把能测的都测了：

**一、它的 M4 是我们自己发过去的字节。** 同一条连接上走完 M1→M2→（用 `fairplay-helper m3`
按它的挑战算出真 M3）→M4，两次：

```
run 1  M4 = 46504c590301040000000014 ecafd3752bc1a8d71fcdc3da22982c147b072719
       M4 的 20 字节载荷 == 我们 M3 的 [144..164]（逐字节相等）
run 2  M4 = 46504c590301040000000014 83e00032e535f4b43084b72b58eaac61f360a5dd
       M4 的 20 字节载荷 == 我们 M3 的 [144..164]（逐字节相等）
```

**同一条连接上再发一次 select，它又给一张全新的 M2；把 mode 改成 0 也照样给一张 M2。**
也就是说 select 是无状态的、M4 是回显的：**这台接收端根本没跑 FairPlay 状态机**。
所以「它的证书来自设备自己的密钥」这句要收回——量到的是它**不参与密钥交换**。
它到底有没有拿出厂 SAP 去算 `generate_session_key(我们的 M3)`，从线上看不出来；
但那一格（真 M3 + 出厂 SAP + `ekey`/`eiv`）已经用肉眼判过「黑」，
于是剩下的唯一格子还是「不交任何密钥材料 + 明文」。

**二、它的控制面到处是「什么都答应」。** 逐个端点、每个一条新连接：

| 请求 | 应答 |
| --- | --- |
| `OPTIONS *` | `RTSP/1.0 200 OK`，无 `Public:` 头、无正文 |
| `GET /info` | 200，862 字节 bplist（见下） |
| `GET /server+dstat` | **501 Not Implemented** |
| `POST /pair` | **501 Not Implemented** |
| `POST /pair-verify` | 200，**0 字节** |
| `POST /stream` | **501 Not Implemented** |
| `SETUP /audio` | 不回包（4 s 超时） |

`/pair` 与 `/stream` 都是 501，`/pair-verify` 回空——它不是 AirPlay 2 接收端，
它只是对长得像 AirPlay 的请求一律回 200。这条对判据很重要：**它给的 200 不能当成「接受」**。

**三、它自报的身份（`GET /info` 的 862 字节 plist，第一次抓到——先前那次超时了）：**

```
name = ALI-AN00-37[AirPlay]     rmodel = AirReceiver3,1     model = AppleTV3,2
sourceVersion = 211.3           vv = 2                     statusFlags = 4
features = 35878076151 = 0x8_5A7FFFFF        ← Feature1 bit8=1（自报支持屏幕镜像）
displays = [{1920x1080, maxFPS 60, features 14, uuid …}]
audioFormats = [type 100, type 101]          pk = 32 字节（但没有 /pair，用不上）
```

它自报支持镜像、自报 1920x1080@60，与我们这场会话的参数完全对得上；
`features` 里没有 AirPlay 2 那一位。

**四、明文这一格上线之前，先把线上内容自己验一遍（不需要人眼）。**
`AEROSEND_DUMP_AVCC` 抓那一场 20 秒的明文会话（`e2e7000-clear-dump.log`、`nokey-dump.bin`）：

- 24 条记录 = 1 条 codec config + 23 帧图像，帧长度链逐条走通、无越界；
- avcC 线上实为 `01 42 c0 28 **ff** e1 00 18 67 42 c0 28 …`（上一节修的保留位 `0xff` 确实在帧里）；
- IDR 那帧是 17 个 type-5 NAL，其余帧全是 type-1，AVCC 4 字节长度全部自洽；
- 参数集 + 全部 NAL 拼成 Annex-B 后，`ffmpeg -v error -i nokey.264 -f null -` **零报错**，
  探到 `h264 (Constrained Baseline), yuv420p, 1920x1080`——发给它的是一条能解码的流。

一个必须记下来的干扰项：那一场开头 `DISPLAY1 duplicated frames are all black (lit: 0)`，
采集回落到 GDI BitBlt（R5 220 的老毛病）。回落是有效的——上面 `signalstats` 量到
`YAVG ≈ 201`，画面是亮的、不是黑的。**如果没做这一步，一旦那 20 秒真的在抓黑屏，
人眼的「还是黑」就会被当成协议的裁决**。这类判据之前要先验内容，再验屏幕。

## 问题二：当贝投屏7 报 os error 10061 —— 三个根因叠在一起

### 根因 A：广播比端口活得久

当贝投屏仍在广播 `_airplay._tcp … port=39069`，但该端口 **没有任何进程在监听**
（实测 CLOSED）。这类安卓接收应用把 socket 开在投屏页面前台，退到后台就不监听了，
mDNS 注册却还在。发送端于是对着一个死端口发起会话，用户看到的是一句
`由于目标计算机积极拒绝，无法连接。(os error 10061)` —— 真实但不可行动。

### 根因 B：设备下线的删除键用错了（幽灵卡片的来源）

`airplay/discovery.rs` 里存和删用的不是同一个键：

```rust
// 存：按 host:port:device_type
let id = format!("{}:{}:{}", host, port, device_type);   // discovery.rs:149
devs.insert(id, device.clone());                          // discovery.rs:93

// 删：按 mDNS 的 full_name
devs.remove(&full_name);                                  // discovery.rs:100（修复前）
tx.blocking_send(DiscoveryEvent::DeviceLost(full_name));  // 同上
```

界面侧再按 id 过滤（`commands/discovery.rs:75` `devs.retain(|d| d.id != id)`），
两边永远对不上，**接收端消失后卡片不会移除**。这正是 7000 那张卡片现在还在的原因
（广播里已经没有它了）。

### 修复

1. `discovery.rs`：新增 `names: HashMap<full_name → id>`，ServiceResolved 时登记，
   ServiceRemoved 时按登记的 id 删除，并把 **id**（而不是 full_name）作为 `DeviceLost` 发出。
   没登记过的名字不产生丢失事件。
2. `commands/stream.rs`：发起会话前先做一次 1.5 秒的 TCP 连通性预检
   （`reachable()`，放在 `spawn_blocking` 里）。连不上就：
   - 从设备列表移除这张卡片；
   - 回一句可行动的话，而不是 socket 错误码：

   ```
   当贝投屏I7 没有在 192.168.0.37:39069 监听（由于目标计算机积极拒绝，无法连接。）。
   接收端的投屏应用多半已退出或切到了后台，请在接收端重新打开投屏页面，
   再回到这里重新扫描。这张卡片已经移除。
   ```
3. 新增两个单元测试（`commands/stream.rs` 的 `mod tests`）：
   端口有人听 ⇒ 可达；端口没人听 ⇒ 判死且原因不为空。

### 根因 A 复测（21:0x）：广播不是「撑一会儿」，它一直挂着；而且我们的预检说错了原因

裸 TCP（`tcpcheck.mjs`）和 mDNS 重扫（`advert_dump --seconds 12`）在同一分钟做：

```
37867  ECONNREFUSED (3.1s)   ← 当贝投屏I7 现在广播的正是这个端口
39069  ECONNREFUSED (2.3s)   ← 下午那张卡片上的端口
 7000  OPEN         (0.03s)  ← AirReceiver 3.1，健康
```

`advert_dump` 同时抓到 `当贝投屏I7._airplay._tcp port=37867` **仍在广播**，
而 `_raop._tcp` 的端口已经从 37671 变成 **40479**、主机名从 `Android_3cc10c2f…`
变成 `Android_e4600f40…`。合起来说明两件事：**它的 mDNS 注册和它的 socket 生命周期是脱钩的**，
并且每重新打开一次应用端口就换一个——所以一张卡片可能同时坏在两种地方：
端口死了，或端口搬走了。

第二处要纠正的是我们自己的话。这台手机**回一个 RST 要 2.3–3.1 秒**（安卓拒绝得慢），
而当时 `REACH_TIMEOUT` 是 1500 ms：探针先超时，于是把「没人监听」报成了
`connection timed out`——用户截图里看到的正是这句。下结论前先补了正锚点
（`wake.mjs`）：**同一个活端口在空闲 0 / 5 / 20 / 45 秒后冷连接，4–180 ms 就答**，
所以 1500 ms 不会误杀活着的接收端，它只是**听不到死了那个的回答**。

修复（`commands/stream.rs`）：

1. `REACH_TIMEOUT` 1500 ms → **4 s**，让探针等到网络真正开口。
2. `reachable()` 不再吐 socket 错误串，而是分 `Unreachable::Refused` / `Unreachable::Silent(reason)`，
   文案跟着分岔：
   - 被拒绝 → 「接收端明确拒绝了这个端口，说明它的投屏页面已退出或切到后台。这类应用每次重新打开还会换一个新端口……」
   - 没回应 → 「一直没有回应……多半息屏了、离线了或和这台电脑不在同一个网络，**不是它拒绝了投屏**……」
3. 测试三条：`a_port_with_nothing_behind_it_is_reported_as_refused`（正锚点：回环上真拒绝必须判成 Refused）、
   `a_host_that_never_answers_is_reported_as_silent`（不可路由地址必须判成 Silent）、
   `a_listening_port_is_reachable` 保留。回归 **342 passed / 0 failed / 5 ignored**。

### 根因 C：端口搬走时，名称表删的是新卡片、留的是旧卡片（21:3x 读到代码就发现的）

上一轮的 `names: full_name → id` 表修好了「卡片不会移除」，但对**同一实例名换端口**这种搬走
处理是反的。`id` 里含端口（`discovery.rs:165` `format!("{host}:{port}:{device_type}")`），
所以当贝每次重开应用换端口，`ServiceResolved` 会产出一个**新 id**：

```rust
known.insert(full_name, new_id);   // 名字改指新 id，旧 id 从表里消失
devs.insert(new_id, device);       // 新卡片进列表
// 此时旧卡片 192.168.0.37:39069:airplay 仍在列表里，广播已无人认
```

旧 SRV 缓存过期时 mDNS 只发一条 `ServiceRemoved(full_name)`，而这条名字此刻登记的是**新 id**，
于是删除把**活着的卡片删掉、死卡片留下**。这正好解释实测到的现象：卡片建在 39069 上好几小时，
而广播里早已是 37867。

修复（`airplay/discovery.rs`）：识别「同一个实例名换了地址」这件事，把旧 id 当场退役。
判断逻辑抽成 `superseded_id()`（存进表同时返回被顶替的 id），命中就
`devices.remove(旧 id)` 并发 `DeviceLost(旧 id)`，界面卡片随之消失；
`info!` 记一条 `Receiver moved its endpoint`。同一 id 的重复广播不算搬走。

新增单元测试 `a_re_published_port_replaces_the_endpoint_it_was_built_on`：
首次广播不顶替任何卡片 → 换端口必须顶替旧 id → 同 id 再广播不顶替。
回归 **343 passed / 0 failed / 5 ignored**（`cargo test --release --lib`，`CARGO_TARGET_DIR=target-fix52`）。

> 说明：这一条修的是「卡片陈旧」这个**我们自己的**故障模式。当贝当前的 `37867` 被拒绝不是它造成的——
> 广播里那个端口确实没人听，见下面的端口普查。

### 端口普查：这台手机上此刻没有任何镜像服务（21:4x，`sweep37.mjs` + `identify37.mjs`）

为排除「它把镜像服务搬到了广播之外的端口」这一种可能，把 `192.168.0.37` 的 30000–60000 全扫一遍
（超时 2600 ms，够收到安卓那个慢 RST；判据「connect 事件 = 活」已由 `wake.mjs` 的正锚点撑住）：

```
done 30000-60000: 6 open -> 37899,39137,39223,39411,40299,40479
```

**37867 和 39069 都不在这个名单里。**再逐个问这 6 个活端口说什么协议（每次新连接，先 RTSP `OPTIONS *`、再 HTTP `GET /info`）：

```
=== 37899 ===  RTSP: HTTP/1.1 400 Bad Request  Server: Jetty(8.y.z-SNAPSHOT)   ← 别的应用的 HTTP 服务
               HTTP: 404 Not Found (Jetty)
=== 39137 ===  closed 0B / closed 0B
=== 39223 ===  ECONNRESET
=== 39411 ===  closed 0B
=== 40299 ===  closed 0B
=== 40479 ===  RTSP: RTSP/1.0 200 OK  Server: AirTunes/220.68
               Public: SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER
               HTTP GET /info: 0 字节（不答）
```

结论有三层，都能落到话上：

1. **当贝的镜像监听根本没起来。**广播里的 `_airplay._tcp port=37867` 后面没有 socket，
   整机也没有别的端口应答 AirPlay 形状的请求——不是端口搬走了，是服务没开。
   发送端无论怎么写都建不了会话，这一格**不是我们的协议缺陷**。
2. **它活着的是音频那半边。**40479 是 `_raop._tcp` 登记的端口，`Server: AirTunes/220.68`、
   `Public:` 只有 RAOP 那一套，且不答 `GET /info`——即「音频通道在跑、镜像通道没起」，
   和投屏页面退到后台的行为一致。
3. **因此当前唯一能推进这一格的动作在接收端**：把当贝投屏打开到前台并保持，
   它会重新绑定一个新端口，我们的广播重解析（见根因 C）会把新卡片顶上来。

### 根因 D：当贝投屏I7 其实是「DLNA 渲染器 + AirPlay 音频」，镜像那半边没在跑（21:5x 新证据）

用户补了一句关键信息：**「我用其他设备投屏都是正常的」**。顺着这条查下去，找到了它到底在提供什么服务。

1. **它是一台 UPnP/DLNA MediaRenderer。**单播 M-SEARCH 打到 `192.168.0.37:1900`，
   它回了 24 条：`Server: Linux/5.10.236-android12-9… UPnP/1.0 Cling/2.0`，
   `device:MediaRenderer:1` + `AVTransport/RenderingControl/ConnectionManager`。
   （组播那轮 0 应答——node 的组播走错了网卡，见下面第 4 点，不能拿它当「它不在网上」。）
2. **描述文档与 SOAP 都是活的。**`GET /upnp/dev/37deed94-…/desc` → 200、2191 字节，
   `friendlyName=当贝投屏I7`、`manufacturer=当贝`、`X_DLNADOC=DMR-1.50`；
   `POST …/svc/upnp-org/AVTransport/action` 的 `GetTransportInfo` → **HTTP 200 +
   `CurrentTransportState=NO_MEDIA_PRESENT`**。控制端口正是普查里那个 Jetty 端口 **37899**。
3. **我们的发现链路本来就找得到它。**`ssdp_probe`（逐网卡组播）实测：
   `uuid:37deed94-…::device:MediaRenderer:1 from 192.168.0.37:45416 location http://192.168.0.37:37899/upnp/dev/…/desc`。
   所以「当贝投不了」不是发现失败，是**镜像卡片走的是 AirPlay，而它此刻只有 DLNA + AirPlay 音频**。
4. **顺带量到一个真的故障模式：LOCATION 里的地址不一定可达。**同一台设备，
   单播应答里写的是 `http://10.31.138.103:37899/…`（它另一张网卡的地址），
   我们这侧拨它**超时后复位**；组播应答里写的才是 `192.168.0.37`。
   原代码只信 LOCATION（`device::describe` 拨它、`caster::peer_ip` 用它挑本机网卡），
   于是这类多网卡设备会挂在一个根本路由不到的地址上。
   修复：`upnp/device.rs::dial_hosts()` 先拨**刚刚应答过我们的那个源地址**（端口和路径仍取 LOCATION），
   LOCATION 主机退为兜底；`resolve()` 也用拨通的那个 origin，`caster::peer_ip()` 优先用应答源地址。
   新增 3 条测试（含一条按当贝实测形状构造的 `describe_dials_the_address_that_answered_not_the_one_location_names`），
   回归 **345 passed / 0 failed / 5 ignored**。
   说明：这一格对当贝**不是今天的拦路原因**（组播拿到的 LOCATION 已经可达），
   修的是同类多网卡设备的必然坑。
5. 端口普查补齐到**整个 IPv4 端口空间**（三段连扫，超时 2600 ms）：
   `1-29999 → 11283`；`30000-60000 → 37899,39137,39223,39411,40299,40479`；
   `60001-65535 → 62110`。共 8 个活端口，逐个问协议后只有两个和投屏有关：
   **40479 = AirTunes 音频**、**37899 = 当贝的 DLNA/Jetty 控制服务**；
   11283 / 39137 / 39411 / 40299 收下连接回 0 字节，39223 / 62110 直接复位。
   广播里的 37867 与下午卡片上的 39069 都不在名单里——**整机没有任何 AirPlay 镜像监听**，
   不是「搬到了没扫到的端口」。
   > 这一句在 22:0x 被**推翻**：镜像模块一直在，它就在 40479 上。见下面「根因 E」。

> 测试稳定性记录：`upnp::media_server::tests::honours_a_closed_range_…` 在**我的 300 并发端口扫描
> 结束的那一瞬**红过一次，之后连续 6 轮全绿。归因于我自己的扫描把网络栈打满，不改这条断言。

### 根因 E：当贝的镜像模块在 40479 上，而我们的发送端在第一个认证步骤就放弃了（22:0x，`raop_probe`）

用户的判断是对的：**「airplay 还没有打通」**。前面把 40479 只当 AirTunes 音频口，
是一次**我自己的探针失败**造成的误判——node 裸探针发 `GET /info HTTP/1.1` 4 秒收不到任何字节，
我就把「这个口不讲 HTTP」当成了事实。用我们自己的 `Control` 重发同一个请求，唯一区别是带上
`Accept: application/x-apple-binary-plist`，**40479 回了 836 字节的 plist**，键名里有
`displays`、`features`、`vv`、`audioFormats`、`model`、`pk`、`pi`。有 `displays` 就是镜像模块。
方法论上记一笔：**「没应答」要先排除「我的请求不合它的分诊方式」**，再说那个端口是什么。

新 example `src-tauri/examples/raop_probe.rs`（一个请求一条连接，可单独跑一格，因为这类接收端
会被一个它解析不了的请求打死）实测 `192.168.0.37:40479`：

| 请求 | 应答 |
| --- | --- |
| `OPTIONS * RTSP/1.0` | 200，`Server: AirTunes/220.68`，`Public: SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER` |
| `GET /info HTTP/1.1`（带 Accept plist） | **200，836B plist，含 `displays`** |
| `POST /pair-verify` | 200，**0 字节** |
| `POST /fp-setup` | 200，**0 字节** |
| `SETUP *`（我们的镜像 plist，RTSP 框架） | 10060 超时；紧跟着下一条连接 10054 复位 |
| 之后再碰这个端口 | **10061 拒绝**——AirPlay 服务没了，而 DLNA 的 37899 还活着（22:0x、22:1x 两次都是这个顺序） |

于是 AirPlay 腿的根因分成两边：

- **接收端这边**：它广播 `_airplay._tcp` 的 37867 整机无人监听（根因 A 的老毛病），
  镜像模块实际挂在 `_raop._tcp` 的 40479 上；而且一个它解析不了的 SETUP 会把整个服务带走。
- **我们这边（根因 E，这才是「打不通」的那一格）**：发送端在这台设备上**活不到 SETUP**。
  `run_pair_verify` 收到 200 但报文不足 96 字节，直接 `bail`
  「pair-verify reply is 0 bytes, want at least 96」——可是**200 + 空体说的就是「这里没有认证交换」**，
  和 501 是同一句话；它下一层 `run_transient_pair_setup` 也只有「成功 / 失败」两个出口，
  而这台设备两条交换都不接。**缺的正是「不经任何认证的 AirPlay 1 会话」这一格。**

修复（`src-tauri/src/airplay/handshake.rs`、`src-tauri/src/airplay/discovery.rs`、
`src-tauri/src/commands/stream.rs`）：

1. [`handshake.rs::run_pair_verify`](../src-tauri/src/airplay/handshake.rs)：200 而报文短到不可能
   是 M2 ⇒ 与 404/405/5xx 同一个出口 `Ok(false)`，并记一条日志说明「它不跑认证交换」。
   判据放在 [`pairing.rs::answers_pair_verify`](../src-tauri/src/airplay/pairing.rs)，紧挨那个 96 字节的来源。
2. 新增 `carries_pairing_challenge()`：`POST /pair-setup` 的 M1 回 200 但 TLV8 里没有 `SALT` 与
   `PUBLIC_KEY` ⇒ `run_transient_pair_setup` 返回 `Ok(None)`＝「这里也没有配对」；
   `open_with` 因此有了第三个出口：**开一台无认证的 AirPlay 1 会话**。
   401/403/470 与 TLV 错误码照旧直接报「要先配对」，没有被放宽。
3. `SetupSpelling` 多一个 `Undecided`，`session_setup` 的拒答判据扩成 `declined()`：
   404/405/501 **或 200 + 空体**都算「这个框架它不接」，于是自动改试另一种框架；
   两边都不接时把最后一个应答原样交回去，让真正的失败以它自己的名字出现
   （「the stream 110 reply carries no dataPort」），而不是被我们预先掐死。
4. 无认证**且** FairPlay select 也没给证书 ⇒ 会话**不带任何密钥材料**（`keyless && !select_answered`），
   这正是手机那一格量出来的教训，直接落到新方言上；日志多了一句这个原因。
   `AEROSEND_AP1_CLEAR=1` 仍可用来单独验证加密这一格。
5. `discovery.rs::mirror_endpoints()`：镜像卡片先拨自己播报的端口，不通再试**同一 `pk` 的另一条播报**
   的端口（当贝＝用 `_airplay` 卡片的身份，拨 `_raop` 的 40479）。不同身份、不同主机不合并，
   手动输入的地址没有 TXT 就只有它自己；`stream_start` 的预检按这张名单逐个试，
   失败文案列出所有试过的端口，成功且换了端口时日志写明「mirrors on 另一条播报的端口」。

新增 3 条测试，回归 **348 passed / 0 failed / 5 ignored**：

- `a_receiver_that_runs_no_pairing_still_opens_an_airplay_1_session`：桩完全按上面那张表搭
  （`/info` 有 pk；pair-verify / pair-setup / fp-setup 全回 200+0 字节；HTTP `POST /setup` 空体；
  只有 RTSP `SETUP *` 给 `dataPort`）。断言会话真的走到 `RECORD`、取到 7100、不是 AirPlay 2 会话、
  是明文、且 keys SETUP 里没有 `ekey`/`eiv`——**这条证明了新代码路径真的跑到了线上**。
- `a_mirror_card_also_offers_the_port_of_its_other_advert` / `another_identity_or_an_other_host_is_not_the_same_receiver`。

### 根因 F：我们把 `GET /info` 问成了它不肯答的形式（22:2x，真机 + 新测试）

上一轮「40479 不答 HTTP」的判断，源头是我们的**探针**没带接收端要的头部。这次量的是同一个形状：

| 对 `192.168.0.37:37639` 发的请求 | 结果 |
| --- | --- |
| `GET /info`（只有 `User-Agent`） | **0 字节**（不拒绝，就是不答） |
| `GET /info` + `Accept: application/x-apple-binary-plist` | **200 + 836 字节 plist**，键含 `displays`、`pk`、`deviceID`、`model`、`sourceVersion=220.68` |

而我们发送端握手的第一问就是这个 `GET /info`，`read_advert` 当时只带 `User-Agent`
（`airplay/handshake.rs:409`）。后果不是报错，是**拿不到 `pk`**，于是 `read_identity` 只能退回去问
`/pair-setup`——一台本来就没在做配对的设备，被我们多绕了两步、还绕进「它不回答」的假象里。

修复：`info_headers()` 统一带上 `Accept`（Apple 自己的接收端两种形式都答，加了不亏）；
`pair-verify` 之后那把加密 `GET /info` 探测同样走 `info_headers()`；诊断件 `info_dump`、
`receiver_probe` 的「单独连接」锚点也补上——**这两件工具就是上一格错判的来源**，所以
`receiver_probe` 现在把带 / 不带 `Accept` 两行并排列出来，形式差异看得见。
新增测试 `the_advert_is_asked_in_the_form_the_receiver_answers`：桩接收端按真机一样设闸
（不带 `Accept` 就回 0 字节），断言①会话拿到了名字和 `pk`，②**线上字节里真的有这个头部**
（不是只在代码里拼了），③同一台不带头部时确实回 0 字节（负锚点，防止桩总是点头）。

### 根因 G：**证伪**——「无配对会话不该混 ECDH 密钥」这条原则被人眼推翻（22:26 画面 / 22:4x 复查）

我在 22:3x 把这一格记成了新的根因，理由是 `stream_keys` 的文档写的原则：
`ecdh_shared` **为空**才代表「这场会话没配对」，长度 32 就表示「有密钥，混进去」。而根因 E 的无认证分支
存的是 `[0u8; 32]`——有长度、不是空——于是推出「我们拿 32 个 0 当共享密钥，产出一把接收端没同意过的
密钥流，帧发出去了但每帧解成噪声」。听着自洽，还补了两条测试。**这条推断是错的，被用户的屏幕推翻**：

> 用户 22:4x：「刚才我看到正常投屏了。」

判据要落到具体哪一场：22:26（25 秒 / 52 帧 / 0 丢弃）与 22:28（15 秒）两场都是
`AirPlay 1 mirror cipher: FairPlay 3 AES-CTR`，且都跑在**修复前**的形状上——也就是
`eaes = SHA-512(aesKey ‖ 32 个 0)`。画面正常动，就说明当贝自己算的正是这一把：
它没做配对，但代码里那个 32 字节缓冲区是**清零**的，混进去混的就是零。
我 22:3x 改成的「不混」反而会把这一格改坏。

处理（22:4x，全部落码 + 回归）：

1. 默认形状回到「无配对 ⇒ 交 32 个 0」，`MirrorSession::shared_secret` 退回 `[u8; 32]`，
   文档改成按实测写（写明「这一形状是 22:26 在人眼前验过的」），不再写那条被推翻的原则。
2. 另一个形状留成单变量开关 `AEROSEND_AP1_NO_ECDH_HASH=1`（`stream/mirror.rs` 读它并交空切片）：
   别的接收端可能不清零，这时一场就能 A/B 出来，不用重新猜。
3. 那条按错误原则写的测试改名并重述：`an_unpaired_session_skips_the_ecdh_stage` →
   `the_unhashed_shape_is_not_the_same_keystream_as_a_zeroed_one`，只断言**两种派生互不等价**
   （这是机械事实），不再断言哪一种「正确」。
4. 新增真机形状测试 `a_keyless_receiver_holding_the_factory_sap_mirrors_under_a_zeroed_secret`：
   select 回工厂 SAP、key message 回 32 字节、两个 SETUP 走 RTSP ⇒ 断言 `encrypt_video` 为真、
   第一个 SETUP **必须**带 `ekey`/`eiv`（它拒绝明文会话的线上形状）、密钥流取混零那一支。
5. 回归 **350 passed / 0 failed / 5 ignored**；22:39 的包带的是改反了的那版，已重新打包（见下表）。

这一格留下的方法论教训，和任务清单里那条「测量根因再记录」是同一件事：**「我们以为接收端会怎么算」
不能当判据，屏幕上有没有画面才是**；我这次是先写了根因和测试、再拿真机去对，顺序反了。
真机判据先于代码判断——22:26 那两场本来就是为了拿判据跑的，我把它们的日志读成了「协议通过」，
却没等到人眼结果就把相反方向的改动落了码。

> 另一个仍然成立的事实（不受这次翻案影响）：当贝**要求**密钥。`AEROSEND_AP1_CLEAR=1` 那场在
> `SETUP *` 应答前就被关掉连接（0 帧），和 AirReceiver 3.1（回显桩、收明文）正好相反。
> 这条是接收端行为，测量方式没有依赖原则推断。

## 回归与验证状态

| 项 | 状态 | 证据 |
| --- | --- | --- |
| 库测试 | **338 passed / 0 failed / 5 ignored** | `cargo test --release --lib`，隔离 `CARGO_TARGET_DIR=target-fix52`；比上一版多两条：`an_airplay_1_key_frame_pairs_with_its_parameter_set`、`an_unpaired_session_skips_the_ecdh_stage` |
| 明文 + 新格式向 .37 投屏 | 会话正常：40 秒 769 帧、0 卡顿、0 错误、TEARDOWN 回 200，全程没有被复位 | `e2e7000-clear2.log`（17:48），画面用游标巡回脚本制造真实变化 |
| 静态屏幕那一场 | 45 秒只有 43 帧、1.0 fps——内容自适应本来就不发帧，不能拿它当「接收端收了画面」的证据 | `e2e7000-clear.log`（17:47） |
| 落盘负载能否被第三方解码 | **通过**：409/409 帧解得开，1920×1080，blackdetect 零区间，抽帧 YAVG≈166 | `dump52.bin` → `dump52.h264` + ffmpeg（18:31） |
| 新版安装后是否真被用过 | 18:18 那次「还是黑屏」点的是 16:36 的旧 Temp 构建，不含格式修复；新版 18:26:53 才装好 | 进程表 PID 24076 / 42940 |
| 手机是否出现画面 | **待用户肉眼确认**（唯一可用的 AirPlay 1 真机就是这台）。18:35 用 18:34 重建的发送端又投了一场：35 秒 463 采集 / 462 送出 / 0 卡顿 / TEARDOWN 200 | `e2e7000-live4.log` |
| 接收端是否接受了 FairPlay 密钥报文 | **修复后通过**：密钥报文回 **32 字节 M4**（修复前 0 字节），报文头实测 `FPLY type 3 payload 152 mode 3`；11:46 起又跑了一场 90 秒加密会话 | `e2e7000-m3header.log`、`e2e7000-keyed-90s.log` |
| FairPlay 与参考实现是否一致 | **通过**：十张表与全部常量逐字节 IDENTICAL，会话密钥两边都由出厂 `default_sap` 推出，随机 ekey 方案成立 | `tables_parity.js` 输出 |
| 待肉眼：接收端有密钥之后的画面 | 加密会话 90 秒进行中（2026-11-04 19:4x），等用户看一眼 | 用户判据 |
| 当贝重投 | **待用户确认**：需先在电视/盒子上把当贝投屏打开到前台 | 预检提示是否可行动 |
| 它到底有没有在协商 FairPlay | **没有**：两轮真 M3 的 M4 载荷 == `M3[144..164]` 逐字节回显；同一连接重复 select 各得一张新 M2；改问 mode 0 也照样回 M2 | `fp_one.mjs`、`probe_stub.mjs`（20:4x，不建会话） |
| 它的 200 能不能当「接受」 | **不能**：`/pair`、`/stream`、`/server+dstat` 都 501，`/pair-verify` 回 200 但 0 字节，`OPTIONS *` 无 `Public:`——它不是 AirPlay 2 接收端 | `probe_eps.mjs` |
| 它自报的能力 | `GET /info` → 862 字节 plist：`rmodel=AirReceiver3,1`、`model=AppleTV3,2`、`vv=2`、`statusFlags=4`、`features=0x8_5A7FFFFF`（Feature1 bit8=1 自认支持镜像）、displays 1920×1080 maxFPS 60 | `info7000.bin` + plistlib |
| 明文这一格线上到底是什么 | **一条解得开的亮画面**：24 条 dump（1 codec config + 23 帧），avcC 第 5 字节线上是 `ff`，Annex-B 重封装 ffmpeg 零报错解出 `Constrained Baseline 1920×1080`，`YAVG≈201`（非黑）；同场 23 帧 0 卡顿、TEARDOWN 200 | `nokey-dump.bin`、`e2e7000-clear-dump.log`（20:46） |
| 采集回落会不会把「黑」算到协议头上 | 那场开头 DXGI 报 duplicated frames all black (lit: 0) → GDI BitBlt 回落成功（编码内容是亮的） | 同上 |
| 库测试（本轮改动后） | **341 passed / 0 failed / 5 ignored** | `cargo test --release --lib`，`CARGO_TARGET_DIR=target-fix52` |
| **待肉眼：不交任何密钥材料的明文会话** | **通过（用户 21:0x 确认：「上面那个接收端已经完全正常了」）**——这一格就是根因的裁决：AirReceiver 3.1 要的是完全不交密钥材料的明文会话 | 用户判据 + `e2e7000-nokey.log` |
| 当贝投屏I7 为什么连不上 | 端口 37867 / 39069 实测 **ECONNREFUSED**，而它的 mDNS 还在广播 37867；`_raop` 端口已换到 40479 ⇒ 广播与 socket 脱钩，且每次打开换端口 | `tcpcheck.mjs` + `advert_dump`（21:0x） |
| 我们的预检有没有说错原因 | **说错了**：1500 ms 听不到安卓 2.3–3.1 s 才回的 RST，把「拒绝」报成「超时」；已改 4 s + 两种结局两套文案 | `wake.mjs`（活端口 4–180 ms）、`commands/stream.rs` |
| 库测试（预检改动后） | **342 passed / 0 failed / 5 ignored** | `cargo test --release --lib` |
| 当贝手机上到底有没有镜像服务 | **没有**：30000–60000 全扫只有 6 个活端口，37867 / 39069 都不在内；6 个里只有 40479 说 AirTunes，且 `Public:` 是 RAOP 那一套、不答 `GET /info`，37899 是 Jetty HTTP，其余三个 accept 后 0 字节 / 复位 ⇒ 不是端口搬走，是镜像监听没起来 | `sweep37.mjs`、`identify37.mjs`（21:4x） |
| 卡片搬端口时会不会留死卡片 | **会，而且是反的**：`names[full_name]` 改指新 id 后，旧广播过期触发的 `ServiceRemoved` 删掉的是**新**卡片、留下死卡片（实测 39069 卡片存活数小时）。已改为同实例名换地址当场退役旧 id | `airplay/discovery.rs::superseded_id`（21:3x） |
| 库测试（发现层改动后） | **343 passed / 0 failed / 5 ignored**（新增 `a_re_published_port_replaces_the_endpoint_it_was_built_on`） | `cargo test --release --lib`，`CARGO_TARGET_DIR=target-fix52` |
| 安装产物有没有带上这两处改动 | **带上了（从包里解出来验的）**：`7z e` 把 `aerosend.exe` 从 nsis 安装包里抽出来（20827136 字节、21:27），里面能查到 `moved its endpoint`、`接收端明确拒绝了这个端口`、`一直没有回应` 三条新串；直接 grep `*-setup.exe` 是查不到的，因为载荷被压缩。包内载荷与 `target-fix52/release/aerosend.exe` 只在 15777643 字节之后不同（msi / nsis 两次 bundle 标记打补丁），载荷本身一致 | `nsisout/aerosend.exe` + `cmp`（21:29） |
| 当贝到底提供什么服务 | **DLNA DMR-1.50 + AirPlay 音频**：`Cling/2.0`、`friendlyName=当贝投屏I7`、AVTransport `GetTransportInfo` → 200 `NO_MEDIA_PRESENT`（控制口 37899）；40479 答 AirTunes；镜像口 37867 无监听 | `ssdp_dangbei.mjs`、SOAP 探针（21:5x） |
| 我们的 DLNA 发现有没有漏掉它 | **没漏**：`ssdp_probe` 逐网卡组播抓到 `uuid:37deed94-…::MediaRenderer:1 from 192.168.0.37:45416 location http://192.168.0.37:37899/…` | `ssdp_probe.exe`（21:5x） |
| LOCATION 地址不可达这一格 | **实测存在**：同一设备单播应答写 `http://10.31.138.103:37899/…`，拨它超时后复位；已改为先拨应答源地址、LOCATION 退为兜底，`peer_ip` 同规则 | `upnp/device.rs::dial_hosts`、3 条新测试 |
| 库测试（DLNA 拨号改动后） | **345 passed / 0 failed / 5 ignored**（`media_server` 那条 range 测试在我的 300 并发扫描结束瞬间红过一次，之后连续 6 轮 + 复扫 3 轮全绿） | `cargo test --release --lib`，`CARGO_TARGET_DIR=target-fix52` |
| **当贝能不能被 Windows 侧推流（端到端）** | **能**：本机 ffmpeg 生成 8 秒 640×360 测试片 → `SetAVTransportURI` 200 → `Play` 200 → 手机回头来取文件（`GET /dangbei-test.mp4 range=bytes=0-`）→ `GetTransportInfo` 连续 **PLAYING / OK**，`RelTime` 0→2→4→7→8、`TrackDuration=00:00:08` 对得上 → `Stop` 200。所以「投不了」只发生在 AirPlay 镜像那半边，DLNA 这半边整条链路是通的 | `dangbei-test.mp4`、`dlna_cast_dangbei.mjs`（21:5x） |
| 最新安装包 | 21:48 的 nsis/msi 同时含三处改动（预检 4 s + 两套文案、广播换端口退役旧卡片、DLNA 先拨应答源地址），晚于 `device.rs` 21:40 / `discovery.rs` 21:24 | `target-fix52/release/bundle/*` |
| **当贝的 AirPlay 镜像到底活着没有（22:2x 重测）** | **活着，就在 `_raop` 的口上**：这次它广播 `_airplay`=42893 / `_raop`=37639（两条 `pk` 完全相同 `b07727…54e7`），42893 拨过去 2179 ms 收到 RST（拒绝），37639 23 ms 连上；对 37639 发带 `Accept: application/x-apple-binary-plist` 的 `GET /info` → **200 + 836 字节 plist，键里有 `displays`**。镜像模块在，端口不是广播里那个 | `advert_dump`（22:22）、`raop_probe 192.168.0.37:37639 "GET /info"`（22:24） |
| 会话能不能走到出图（真机） | **能，而且人眼确认过**：`mirror_e2e 192.168.0.37:37639 25 15` → 无认证 AirPlay 1 会话 → dataPort 42493 → RECORD → 25 秒内 `captured 53 sent 52 dropped 0`，退出码 0；跑完再问 `/info` 仍 200 + 836 字节。**用户 22:4x 回报「刚才我看到正常投屏了」，指的就是这两场（22:26 / 22:28），当贝的 AirPlay 镜像腿到此打通** | `e2e-db-37639.log`（22:26）、`e2e-db-37639-info.log`（22:28）+ 用户口述 |
| 它要不要密钥（A/B 实测） | **要**：同一台、同一口，`AEROSEND_AP1_CLEAR=1` 强制明文 → 控制连接在 `SETUP *` 应答前就关闭（`closed before answering SETUP *`，0 帧）。与 AirReceiver 3.1 相反（那台是回显桩、接受完全不交密钥材料）。它的 `fp-setup` select 回 **142 字节工厂 SAP**、key message 回 **32 字节**，是真的在做 FairPlay | `e2e-db-37639-clear.log`（22:29:54） |
| 明文被拒之后 | AirPlay 服务随之死掉：37639 从 OPEN 变 10061 拒绝，DLNA 37899 仍开。**每次实测都要把投屏页重新开到前台**，这条要记进操作成本 | 端口复查（22:30） |
| 库测试（Accept + 无配对密钥改动后） | **350 passed / 0 failed / 5 ignored**（新增 `the_advert_is_asked_in_the_form_the_receiver_answers`、`a_keyless_receiver_holding_the_factory_sap_mirrors_under_a_zeroed_secret`） | `cargo test --release --lib`，`CARGO_TARGET_DIR=target-fix52` |
| 新包有没有真的带上改动 | **验过字节**：22:39 那版 nsis/msi 用 `7z e` 解出载荷 20957696 字节，能查到 `application/x-apple-binary-plist`、`runs no pairing exchange`、`接收端明确拒绝了这些端口`、`the port of its other advert`（根因 E + F 在内），与 `target-fix52/release/aerosend.exe` 逐字节只差 3 个 bundle 标记字节。**但那版含 22:3x 改反了的密钥方向（根因 G 已证伪），不能发**。22:48 的 nsis（34543647 字节）/ 22:46 的 msi 是回退后重打包的：再解一次载荷（20955136 字节）验得 `AEROSEND_AP1_NO_ECDH_HASH` 在、旧方向的 `AEROSEND_AP1_ECDH_ZEROS` **已消失**、`Accept` 头部与跨播报端口日志都在。**注意**：旧文案串「明确拒绝了<u>这个端口</u>」已不存在，换端口后是复数「这些端口」，按旧串 grep 会误判成没带上 | `nsisout2/aerosend.exe`、`nsisout3/aerosend.exe` + `cmp -l`（22:40 / 22:49） |
| 当贝这一格最终状态 | **打通，人眼确认**：用户 22:4x「刚才我看到正常投屏了」，指的是 22:26 / 22:28 那两场对 `192.168.0.37:37639` 的会话（`sent 52 dropped 0` / `FairPlay 3 AES-CTR`） | 用户口述 + `e2e-db-37639*.log` |
| 最终交付包（22:5x，用户要求重打包） | **nsis `AirCast Studio_1.0.0_x64-setup.exe` 34530078 字节 22:54:52 / msi `AirCast Studio_1.0.0_x64_en-US.msi` 47136768 字节 22:53:26**，`tauri build` 退出码 0（日志 `build-2255.log`）。这是本轮最后一版，与 22:48 那版内容相同（源码最后改动 22:43:44），只是时间更新，用于交付。解包再验一次载荷 20955136 字节：`AEROSEND_AP1_NO_ECDH_HASH` 在（2 处）、旧方向 `AEROSEND_AP1_ECDH_ZEROS` 0 处、`x-apple-binary-plist` 在、`runs no pairing exchange` 在、跨播报端口日志在、`FairPlay 3 AES-CTR` 在；与 `target-fix52/release/aerosend.exe` 只差 3 个 bundle 标记字节 | `nsisout4/aerosend.exe` + `cmp -l`（22:56） |

## 归因：为什么「几乎每个接收端都出过问题」

用户的疑问是「别的投屏软件好像每个接收端都正常」。按量到的事实分账，本轮记录在案的三次失败里
**两次是我们的协议实现、一次是接收端没开服务**，而我们的实现问题现在都修完并有人眼锚点：

| 接收端 | 真正的原因 | 归属 | 现状 |
| --- | --- | --- | --- |
| iMacX（macOS 原生） | 我们的时间线承诺（PTP/NTP）不对、`TEARDOWN` 没点名会话、`GET /info` 被 User-Agent 403 | **我们**（三处） | 屏幕已确认有画面 |
| AirReceiver 3.1（安卓 App，伪装 AppleTV3,2） | 密钥报文头写成 M4 应答头（应为 M3/type3/len 0x98）、avcC 保留位 `0xe3` 应为 `0xff`、codec config 与 IDR 时间戳不配对，最后是「它根本不参与 FairPlay 交换，必须完全不交密钥材料走明文」 | **我们**（四处） | 用户 21:0x 确认正常 |
| 当贝投屏I7 | 21:5x 那格的结论（「整机没有任何 AirPlay 镜像监听」）在 22:2x 被**自己的实测推翻**：镜像模块一直在，只是挂在 `_raop` 的端口上、且要求带 `Accept` 才答 `GET /info`。卡住它的两处都在我们：发送端在第一个认证步骤就放弃（根因 E），以及握手第一问的形式它不肯答（根因 F） | **接收端**（广播的镜像端口无人监听，模块换在另一个口）+ **我们**（两处方言） | **22:26 起用户确认「正常投屏了」**；我 22:3x 多记的一条根因 G 已被这句人眼判据证伪并回退 |

为什么商用发送端看起来不出这些：

1. **它们发的是同一套 Apple 实现**。接收端（包括这类国产 App）是照着苹果发送端的线上行为写的，
   出厂就兼容；第三方按协议文档 + 开源参考实现重写一遍，偏差只能一个一个接收端试出来。
   本轮的四条偏差（M3 头、avcC 保留位、config/IDR 配对、无密钥明文）全都不报错——
   接收端只是给一个黑屏，这是这类问题最难自曝的地方。
2. **很多商业产品不承诺第三方接收端**。它们跑自己的「发送端 + 接收端」配对（电视端装同一个 App），
   互操作面只有自家协议，看起来自然「每个设备都正常」。我们承诺的是任何 AirPlay 接收端，
   这个矩阵就是成本本身。
3. **接收端的实现质量差异极大且不可预测**。同一台手机上 AirReceiver 能镜像、当贝只把音频通道开着；
   macOS 冷启动会在 SETUP 上挂 15 秒；AirReceiver 跑一两场会自己僵死。
   这些不是发送端能抵消的，只能把预检和文案做对，让用户看到可行动的一句话。

因此诚实的结论是：**三个接收端的协议腿全部打透，且都有人眼锚点**——iMac、AirReceiver 3.1、
当贝投屏I7（22:26 起「正常投屏了」）。当贝这一格花的时间最长，因为它的镜像模块既不在广播的端口上、
又要按它自己的形式才肯答第一问；这两处都是我们的实现问题，不是它「只支持 DLNA」。
中途我在 22:3x 多记的一条根因（密钥该不该混零）是**推断而不是测量**，被人眼判据推翻后已回退，
过程记在根因 G 那一节。

## 顺带发现（不属于这两项，先记）

1. `%APPDATA%\com.aerosend.app` 里的 `pairings.json` / `settings.json` 在 15:58 不见了，
   目录现在是空的，且当前没有 AirCast Studio 进程在跑。最可能是卸载/重装 1.0 时
   把应用数据一起清了。**iMac 的配对需要重做一次**（输入四位码）。
   如果确认是卸载器清的，这是个要修的产品问题。
2. `info_dump` 对 `.37:7000` 发 `GET /info` 直接超时（10060），
   而同一报文用原始 socket 发却在几秒内拿到 200 + 862 字节 plist。
   说明 AirReceiver 回 `GET /info` 慢，我们的控制通道读超时对它仍然偏短（任务 #43 只调过 macOS）。

## 复现命令

```bash
# 广播 + 端口 + 方言
CARGO_TARGET_DIR=… cargo run --release --example advert_dump -- --seconds 12
powershell -File C:\Users\Public\aerosend-verify\portprobe.ps1
powershell -File C:\Users\Public\aerosend-verify\rawprobe.ps1 -Ip 192.168.0.37 -Port 7000

# 带握手轨迹的真实镜像会话（RUST_LOG 已在本仓库 example 里接上）
RUST_LOG="aerosend=debug,info" cargo run --release --example mirror_e2e -- 192.168.0.37:7000 20 30

# 回归
cargo test --release --lib
```
