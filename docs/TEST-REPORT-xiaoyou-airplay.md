# 小柚投屏：镜像是真的，我们的密钥交接还没对上

日期：2026-11-06 测量，2026-11-07 重写。接收端：小柚投屏（`tv.huan.xiaoyoucast`，HONOR X50，
192.168.0.37，控制口 7000，另有 5000 同答 `GET /info`；ESKIT SDK，TV 侧 UI 是 WebView，
故 `uiautomator dump` 恒空）。发送端：AeroSend `target-lebo/release`（私有 `CARGO_TARGET_DIR`，
与并行会话的构建隔离）。设备 11-07 起离台，本轮之后只做代码与离线验证。

> **前一版的标题「AirPlay 镜像是播报，不是实现」和它的 §1、§6 一并作废**，作废理由见 §1。
> 保留的测量在 §2–§4，它们没有被推翻；被推翻的是我从这些测量里推出的那句结论。

## 1. 判决翻转：真 iPhone 投得上（#101 已答）

前一版 §6 事先写下预测：iPhone 会在 pair-verify 阶段验不过它公布的 `pk`，因此镜像应当起不来。
实测（用户口头确认，设备随后离台，无 adb 存档）：**iPhone 投上去了**。

这条锚点同时否掉两件事：

- 「小柚的镜像是桩」——不成立。它能出画面，说明它有一条完整可通的镜像路径。
- 「负档是我这边的字节问题还是它的问题」——前一版 §1 用「六格一致为负 + 解码器实例 0」来回答
  这个问题，现在这个推理作废：它自己有实现，那六格的负读数只说明**我们没走对它那条路**，
  而不能说明别的东西。

同一轮还把「`/info` 的 `pk` 全 0 所以它没有真身份」这条也削弱了：iPhone 能投，说明它的身份
要么只在某条路径上参与（例如只对走 AirPlay 1 的客户端），要么它的验签在发送端侧被跳过。
前一版 §2 的字节读数仍然有效——`/info` 里确实是 32 个 0，mDNS 里确实是 `19c3fd2d…33f8`——
但「它公布身份却不按身份签」这个解释已经不是唯一解。

现在的假设收敛成一句：**小柚走的是 AirPlay 1 里"把会话密钥用 RSA 包起来交给接收端"那一支**，
而我们从来没有发过那一支。§5 是这条假设的离线证据，§6 是明天要跑的一格命令。

## 2. 身份与协商面（测量，未作废）

`GET /info HTTP/1.1`（7000 口，RTSP 帧，843 字节 bplist，`.verify/info-body.bin`，
经 `.verify/bplist-dump.cjs` 解码）：

```text
pk = 32 字节全 0            vv = 2               model = AppleTV3,2
sourceVersion = 220.68      deviceID = 1c:00:00:00:00:00   macAddress = 1c:00:00:00:00:00
features = 0x1E5A7FEFF7     statusFlags = 68     pi = b08f5a79-db29-4384-b456-a4784d9e6055
displays = [1920x1080 @60Hz, maxFPS 30, features 14, uuid e5f7a68d-…]
audioFormats mask = 0x3fffffc
```

mDNS TXT（`.verify/xiaoyou-txt.cjs`）里同一 `pk` 位置是真 Ed25519 公钥
`19c3fd2d0b4bc5d39b3372119f094a963a785a63d772c3d5f266e021a7c933f8`，`features` 中间一字节不同
（`0x527FEFF7` vs `0x5A7FEFF7`），`deviceid` 仍是 `1c:00:…` 占位。播报照抄 Apple TV 模板。

**播报里没有 `et`，也没有 `rk`**，RAOP 的读腿全部是空包：

| 探测 | 回答 |
|---|---|
| `GET /?et` | `HTTP/1.1 200 OK`，无 body |
| `GET /parameter?et` | `HTTP/1.1 200 OK`，无 body |
| `DESCRIBE *` | `HTTP/1.1 200 OK`，无 body |
| `GET /info`（RTSP 帧） | `RTSP/1.0 200 OK` + 843 B plist |

`.verify/probe-info.cjs` 一次跑十种请求写法（`rtsp_plist`/`http_get`/`rtsp_get_et`/`rtsp_describe`…），
每种一条独立 socket、8 s 超时、原始字节存档（`.verify/info-<variant>.bin`）。写法清单本身是必要的：
这台服务对不认识的写法是**关连接**而不是报错，跟服务停了看起来一模一样。

读数含义：它不实现 RAOP 协商腿，因此没有任何"回答型"oracle 能替我们把密钥方言说清楚。
这与 PigeonCast（#59，HTTP 全回空 200）是同一类签名。既然问不出来，就只能发出去试——这就是 §5。

## 3. 已跑的负档（arm 状态：镜像确实在收）

`AEROSEND_AP1_APPLE_FIELDS=1` 是让小柚真正进入镜像的门（iPhone 形态自报字段），每格都带。
带门之后的负档（会话日志在 `.verify/xiaoyou-session/rungs/cell-*/`）：

| 档 | 变量 | 会话内证据 |
|---|---|---|
| seal | `AEROSEND_MIRROR_SEAL=derived` / `=fairplay` / `=clear` | 日志有 `mirror seal pinned to …`，图片实发 133–361 张 |
| 派生方式 | `AEROSEND_AP1_NO_ECDH_HASH=1` | 同上，墙不变 |
| 载荷封法 | `AEROSEND_MIRROR_FRAMING=prefixed` / `AEROSEND_MIRROR_ANNEXB` / `AEROSEND_MIRROR_INLINE_SPS` | 同上 |
| 媒体方言 | `AEROSEND_MEDIA_AP2=1` | `media sealed as an AirPlay 2 DataStream` |
| 音频协商 | `AEROSEND_AP1_ASK_AUDIO=1` | 同上 |
| 认证 | pair-verify 验签通过 / 不通过两态 | 两态均无画面 |
| 明文 | `AEROSEND_AP1_CLEAR=1` | `mirror cipher: cleartext` |

墙侧判定用 `screencap` 字节数 + 1x1 灰度均值 + 逐样本 `mCurrentFocus`，基准页 `1517663 B / YAVG 63`。
两处作废记录照旧：某格前台是 `com.filedrop.app`；某格采样中途被 HONOR 桌面顶掉。

「它到底收没收到流」这一格有正面锚点，不需要靠日志干净来推断：
`rungs/cell-1/session.log:40` 我方最大单帧 `100393 bytes`，同场接收端解码器
`used-max-input-size` 读到同量级的输入块——**帧被解析并交给了解码器**，不是网络层就丢了。
这条读数是控制台读的，没进存档文件；`xiaoyou-matrix.sh` 已改为把每格的变量写进
`cell-N/env`、把接收端仪器一起归档，明天不会再出现"证据无处可查"。

## 4. 接收端侧取证（11-06，未作废）

字节级桥（`.verify/xiaoyou-proxy.cjs`，控制 7000 + 媒体 7100 各保留接收端自己的端口号）
实测的请求序列、媒体腿 2.9–3.6 MB 与 `paused on backpressure → resumed after drain`、
以及桥的第一版只 `pause()` 不 `drain` 导致 16 s 只过 103 121 B 那个仪器坑，见前一版 §4 的记录，
全部照搬有效；作废的只是「所以它是桩」那句推论。

监听套接字生命周期表（前一版 §5）同样保留：服务消失后只有重启 app 才回到监听表，
重新进入页面不足以恢复；唤醒后 WebView 有几次只画顶栏（`195224 B`），端口在、页面不在，
此时墙上判定不可用。

## 5. 本轮开发：`ekey` 的 RSA 交接档（默认关闭）

AirPlay 1 镜像这一支有两种"把会话密钥交到接收端"的写法：FairPlay 交换（我们一直在发的 72 字节
`ekey`），以及**用 AirPlay RSA 身份把 16 字节会话密钥直接加密后放进 `ekey`**——后者又分两种
padding：OAEP-SHA1（RAOP 音频那条腿用的，我们接收端已经在解）和 PKCS#1 v1.5（UxPlay 那一类
镜像接收端用的）。接收端对 `SETUP` 无论 blob 里是什么都回 `200`，所以 padding 必须是独立一档，
不能靠回包区分。

身份这一层先量清楚再动手，两个假设都是被测量否掉的：

- `.verify/dump-raop-modulus.cjs`：`RAOP_KEY_DER` 是 **PKCS#1、2048 位**（模数 257 个 DER 字节，
  p、q 各 1024 位）。我先前"密钥位数不对/抄错了"的假设**证伪**。
- `.verify/validate-raop-key.cjs`：7 项关系全过（`p·q==n`、`e·d≡1 mod λ(n)`、`dp≡d mod p−1`、
  `dq≡d mod q−1`、`qinv·q≡1 mod p`、`m^(ed)≡m`、以及 p、q 通过 Miller–Rabin）；
  `.verify/check-raop-primes.cjs` 额外证明它能被 OpenSSL 原样导入。
  它与规范的 `AIRPORT_PRIVATE_KEY`（`MIIEpQIBAAKCAQEA59dE8q…`）一致，即 AirPort Express 那把私钥，
  不是 iTunes 那把 1024 位公钥。

代码（都不设变量就不进这条路径）：

- `src-tauri/src/receiver/airplay/crypto.rs`：`wrap_aes_key_pkcs1` / `unwrap_aes_key_pkcs1`
  （CNG `BCRYPT_PAD_PKCS1`，`pszAlgId` 为空——v1.5 不做摘要）。
- `src-tauri/src/airplay/handshake.rs`：`EkeySpelling {Fairplay, RsaOaep, RsaPkcs1}`、
  `spelling_of` / `spelling_from`（名字与进程环境分开，默认档可被测试观察到）、
  `ekey_blob`（blob 生成从会话里抽出来，测试能直接拿到线上真正发出去的那串字节）。
  `AEROSEND_AP1_EKEY=rsa|oaep|pkcs1|rsa-pkcs1`，名字不认识就 warn 并回落到 FairPlay 默认。
  `a=rsaaeskey`（ANNOUNCE SDP）仍然固定用 OAEP，`announce.rs` 一行没改，
  这样 `EKEY` 保持单一变量。

离线证明链（全部 `cargo test --offline --lib` 通过，共 420 passed / 0 failed）：

| 证明 | 测试 |
|---|---|
| Node 生成的 v1.5 密文能被 Rust 侧身份解出（跨语言，密钥同一把） | `the_raop_key_unwraps_a_pkcs1_wrapped_session_key`（向量 `.verify/pkcs1-vector.txt`，344 字符由 `.verify/embed-pkcs1-vector.cjs` 机械写入并按 rustc 的续行规则回读校验 `identical: true`） |
| 两种 padding 互不可解（否则一档变一档，格子无法解释） | `the_two_wrappings_are_not_interchangeable` |
| 真正发到线上的 blob：默认 72 字节随机、pinned 时 256 字节且能开回会话密钥 | `the_session_blob_is_random_by_default_and_the_key_when_wrapped` |
| 变量名 → 档位映射、label 回读 | `each_ekey_name_selects_one_spelling`、`only_a_wrapped_spelling_carries_the_key` |
| 不设变量 = 默认档 | `no_variable_leaves_the_ekey_on_the_fairplay_spelling` |
| 兼容不变式：三处 SETUP body 的字段与开关之前逐字相同 | `the_default_setup_bodies_carry_what_they_carried_before_the_switch` |

发出去的包本身也验了一层：`target-lebo/release/examples/mirror_e2e.exe` 最终构建于
2026-11-07 00:56:06（3 283 456 B），比所有产品源码都新，二进制里能查到三条只有新代码才会打的
日志串：`carries the session key`、`names no ekey spelling`、`not the 2048-bit AirPlay key`
三条串——明天跑的格子用的就是这一版。构建只报 exit 0 不作数：第一次后台构建 exit 0 但
exe 的时间戳没变（那条命令以 `tail` 结尾，exit 0 是 `tail` 的），重跑并 grep 到 `Finished`
才有新的。向量的方向也一样：`raop-padding-oracle.cjs --check` 原本会顺手重写
`pkcs1-vector.txt`，于是"校验"过的字节和 Rust 里那份字面量已经不是同一串，现在改成
check 模式不写文件，并让 `embed-pkcs1-vector.cjs` 在回读不等于向量时拒绝落盘。

## 6. 明天的一格命令

设备回到台面后，先 `bash .verify/xiaoyou-page-up.sh` 恢复页面与监听，再：

```bash
bash .verify/xiaoyou-ekey-cells.sh
```

五格（每格只改交接写法，`APPLE_FIELDS` 全程在）：默认档（已知负，做仪器锚点）、
`ekey=rsa` × `seal=fairplay`、`ekey=pkcs1` × `seal=fairplay`、`ekey=rsa` × `seal=derived`、
`ekey=pkcs1` × `ANNOUNCED_KEYS=1` × `seal=fairplay`。

判定顺序照旧：先看墙上字节/YAVG 变没变，再看 `mirrorLayers`（`EsAirPlayActivity` 图层）和
`codec=` 行；**日志里没有 `ekey` 那两行 pin 串 = 这格没跑到这一档，作废**，不算负。
若五格全负，剩下的候选就不是写法而是内容本身（例如它对 `ekey` 之外还有要求），
那一格需要的是"抓到 iPhone 实际发出的那份 blob"——而抓 iPhone 的报文要用接收端侧转储，
不是我们的发送端。

## 7. 兼容

`AEROSEND_AP1_EKEY`、`AEROSEND_MIRROR_SEAL`、`AEROSEND_AP1_APPLE_FIELDS` 全部默认关闭；
不设变量时 blob 仍是 72 字节随机数、`unencrypted` 的判定式与开关之前一致、三处 SETUP body 字段
由 §5 的最后一条测试锁住。iMac / AirReceiver / hub / 当贝 / 乐播看到的请求不变。
