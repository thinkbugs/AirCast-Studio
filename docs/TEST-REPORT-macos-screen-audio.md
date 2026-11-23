# AeroSend 镜像音频（AirPlay 2 方言）根因定位与真机打通测试报告

- 日期：2026-11-04
- 现象：AeroSend 投屏到已配对的 iMac（`iMacX`，`192.168.0.109:7000`，AirPlay 密码 9966）时**有画面、无声音**；
  互操作用例在 15 s 处报 `timed out after 15.0100874s waiting for mirrored audio reaches the receiver's ports`。
- 被测构建：`src-tauri` 工作区（未提交，HEAD 为 `b95478f`），示例 `mirror_with_pairing` 与
  集成用例 `a_real_airplay_receiver_takes_our_mirroring_handshake`
- 接收端：macOS 原生 AirPlay 接收端（`iMacX`），已 HAP 配对，凭据存于 `%APPDATA%\com.aerosend.app`
- 机器：i9-14900KF / RTX 5080 / 96 GB / Win11 26200；采集走 `\\.\DISPLAY1`（AMD R5 220 适配器，DDA 全黑自动回退 GDI）

## 1. 结论

**根因是架构缺口，不是参数没调对。** AirPlay 2 握手分支把 stream 96 的协商结果直接丢掉：
`src-tauri/src/airplay/handshake.rs` 里 AP2 分支写死 `audio_ports: None`，而仓库里唯一的镜像音频泵
`src/stream/mirror_audio.rs` 说的是 **AirPlay 1 方言**——AAC-LC（`ct=4`、1024 采样/包）+ AES-128-CBC（FairPlay
`ekey`/`eiv`）。也就是说 `ap2.rs` 里那段 `ct=2` 的 stream 96 声明是"愿望"，从来没有对应的发送实现；
macOS 收下声明后等的是 **ALAC verbatim + ChaCha20-Poly1305**，一个字节也不会等到。

本轮补齐该方言并接通会话，三次真机连投全部成立：stream 96 协商 200 OK、泵按 352 采样/包实时发出、
TEARDOWN 200 OK 收尾。互操作用例转绿，并且**音频方言的判定被写进了断言**（见 §6）。

> 未证明的只有一件事：**iMac 上是否真的出声**。本机能证明到"封包正确、投递到接收端亲自指定的端口、
> 接收端 15 s 内不拆会话"；声音需要人耳。中枢自研接收端只统计 stream 96 字节、没有 ALAC 解码器，
> 因此它无法替代这个判断（见 §7）。

## 2. 根因证据

| 证据 | 位置 | 说明 |
|---|---|---|
| AP2 分支丢弃音频协商 | `src/airplay/handshake.rs`（`MirrorSession` 构造，AirPlay 2 分支） | `audio_ports: None` 为字面量，不是"协商失败后的降级"；降级路径另有 `warn!` |
| 唯一泵只说 AirPlay 1 方言 | `src/stream/mirror_audio.rs` | AAC-LC 帧 + AES-128-CBC，`ekey`/`eiv` 来自 FairPlay `SETPEERS`/`POST` |
| 声明与实现不一致 | `src/airplay/ap2.rs` stream 96 plist | 声明 `ct=2`/`spf=352`/`shk`，而发送侧没有 `ct=2` 的任何编码器 |
| 用例读数形状 | 修复前一次运行 | 视频握手 3.9 s 完成、`1920x1080 negotiated, 2 picture(s) already on the data port`，随后音频等待整整 15.01 s 超时——链路健康，只有音频为 0 |

## 3. 两种 stream 96 方言（同一条流，两套字节）

| 项 | AirPlay 1（旧接收端，`mirror_audio.rs`） | AirPlay 2（macOS/AppleTV，`stream/ap2_audio.rs`） |
|---|---|---|
| 协商 | FairPlay `ekey`/`eiv` + SDP `ct=4` | SETUP plist `ct=2`、`spf=352`、`sr=44100`、`audioFormat=0x40000`、`shk`=共享密钥前 32 字节 |
| 载荷 | AAC-LC 访问单元，1024 采样 | ALAC verbatim 帧，352 采样（未压缩，帧内**不含 frame-size 字段**） |
| 加密 | AES-128-CBC，每包从 `eiv` 重置，只加密整块 | ChaCha20-Poly1305，nonce 为 12 字节（`nonce[4..6] = seq` 小端），AAD 为 RTP 头的 `[4..12]`，尾部附 8 字节 nonce |
| SSRC | — | PTP 且 timeline≠0 时为 0；NTP 会话为 `streamConnectionID` 低 32 位 |
| 同步 | 每 3 s RTP↔NTP 同步包 | 边界强制 + 周期 announce：PTP `0xd7`（28 字节，纳秒 + timeline）每 900 ms；NTP `0xd4`（20 字节，32.32 紧凑时钟）每 250 ms |
| 延迟声明 | — | `latencyMin = 250 ms`（100 ms 时接收端保持流量但不出声，故取硬件验证过的 250 ms） |
| 丢包 | 不重传（README 旧限制） | 接收端在音频 control 口发 `0xd5`，本端以 `0xd6` + 原始包（保留 512 包历史）应答 |

## 4. 实现落点

- `src/airplay/handshake.rs`：`MirrorSession` 新增 `audio: Option<ap2::AudioStream>`，AP2 分支把会话协商到的音频流
  交给上层；AirPlay 1 分支保留 `audio_ports` 与 `audio: None`。`audio_control_port` 的含义改为"是否请求这条流"。
- `src/airplay/ap2.rs`：`Request.audio` 决定是否 SETUP stream 96；`setup_audio()` 自己绑定一对 UDP 口并在
  plist 里上报（接收端只会采纳"它自己命名的那对端口"发来的包），读回复时把带符号 16 位端口按 `& 0xFFFF` 取低 16 位；
  RECORD 的 `RTP-Info` 与 pump 的起始 `seq/rtptime` 用同一对随机数，避免"声明一个位置、发另一个位置"。
- `src/capture/audio_encoder.rs`：新增 `AudioOutput::S16Le` 与 `AudioEncoder::pcm()`——ALAC verbatim 不需要
  编码器，只需要 ffmpeg 完成重采样与下混（WASAPI mix format 实测 44100 Hz 2ch float32）。
- `src/stream/ap2_audio.rs`（新增）：泵本身。抓取→PCM→按 1408 字节整帧发出；节拍沿用旧泵的"半个缓冲提前轮询"，
  本轮补上空闲 sleep（无输入且无输出时按 `poll_gap` 休眠），避免空转抢编码器的 CPU。
- `src/stream/mirror.rs`：按协商结果分派方言——有 `session.audio` 走 AP2 泵，只有 `audio_ports` 走旧泵，
  两者都没有则 `warn!` 后继续只投画面。

## 5. 单元测试（`stream::ap2_audio`，6 个）

| 用例 | 钉住的行为 |
|---|---|
| `a_verbatim_frame_announces_its_type_and_carries_no_size_field` | 帧首 3 位类型为 1、`has-size` 位为 0、末尾 3 位结束元素——多出 4 字节的 size 字段会把每个采样错位 1 位，整条流变噪音 |
| `the_samples_of_a_verbatim_frame_read_back_as_they_came_in` | 采样按大端位序写入、可按小端 PCM 读回 |
| `an_audio_packet_opens_with_only_what_the_header_and_trailer_carry` | 用包头 `[4..12]` 作 AAD、包尾 8 字节作 nonce 的一半，AEAD 能解开且明文等于原帧 |
| `the_ssrc_follows_whichever_clock_the_session_runs_on` | PTP 下 SSRC=0，NTP 下 SSRC=连接 id 低 32 位（后者填 0 时接收端收下即丢弃） |
| `an_announce_names_the_clock_the_session_is_locked_to` | `0xd7`/`0xd4` 两种形状、边界标记 `0x90`、以及"渲染位置 = 包位置 − 250 ms"在两种时钟下字段顺序相反 |
| `a_retransmission_request_answers_with_the_original_packet` | `0xd5` → `0xd6` + **原始字节**（重新密封会得到不同的 tag 而被丢弃），并计数 1 问 1 答 |

回归：`cargo test --lib` **329 passed / 0 failed**；`test_audio` 1、`test_capture` 2、`test_mirror_audio` 1、
`test_pipeline` 4、`test_session_e2e` 1 全绿（各 target 单独构建运行）。

## 6. 真机测量

### 6.1 互操作用例（已配对接收端）

```text
AEROSEND_PEER=192.168.0.109:7000 cargo test --test test_interop_airplay -- \
  --ignored --nocapture --test-threads=1 a_real_airplay_receiver_takes_our_mirroring_handshake
```

```text
[  3927ms] the receiver completes the AirPlay 2 handshake
        1920x1080 negotiated, 1 picture(s) already on the data port
[     0ms] mirrored audio reaches the receiver's ports
sent    19 frames captured, 0 dropped, 18 pictures, 0.2 MB, 1.8 fps, 0.1 Mbps, 60.8 ms latency
audio   315392 sample frames, 896 RTP packets, 1.30 MB
test result: ok. 1 passed; 0 failed
```

音频等待从"整整 15.01 s 超时"变为 **0 ms**（检查时计数器已在走）。断言改为按方言判定：
`audio_frames_sent / rtp_packets_sent ∈ {352, 1024}`——本次为 315392 / 896 = **恰好 352**，即会话走的是
AirPlay 2 ALAC 路径；旧的 `% 1024 == 0` 断言已删除（它只可能通过 AirPlay 1 路径，本身是错的期望）。

### 6.2 产品路径（`mirror_with_pairing`，20 s，本机播 440 Hz 正弦）

`C:\Users\Public\aerosend-audio\run-131526.log`：

```text
INFO control SETUP answered 200 OK in 115 ms
INFO screen-audio SETUP answered 200 OK: receiver ports (53981, 55310), our ports (61542, 61543)
INFO AirPlay 2 screen audio negotiated: receiver ports (53981, 55310)
INFO Screen audio live: 44100Hz 2ch -> ALAC verbatim 352 samples on UDP 55310, announce to UDP 53981 (Ptp timeline 0x4c7087fffed19d98)
INFO Screen audio pump stopped: 2164 packets, 3.13 MB, 0 retransmission request(s) answered 0 time(s)
INFO Capture pump stopped; tearing down mirroring
INFO TEARDOWN rtsp://192.168.0.109:7000/30135495166642338 answered 200 OK
INFO Mirroring session ended: 194 frames captured, 193 pictures sent, 0 stalled at the socket, 761728 audio frames, 3.13 MB audio
```

| 观察项 | 数据 | 判读 |
|---|---|---|
| stream 96 协商 | `200 OK`，接收端给出 `(53981, 55310)` | 接收端承认这条流，并亲口指定了收包端口 |
| 发包速率 | 2164 包 / 17.3 s = 125.1 包/s | ×352 采样 = 44 032 采样/s，与 44.1 kHz 实时吻合（不burst、不欠发） |
| 计数自洽 | 2164 × 352 = 761 728 | 与会话结束的 `761728 audio frames` 完全一致，泵没有半帧发号 |
| 重传请求 | 0 次 | 局域网无丢包，接收端无需重传；该读数只能说明"没有被要求"，不能反证接收端在解 |
| 会话存活 | 20 s 全程无 `error`，TEARDOWN 200 OK | 接收端未因音频字节无法解密而拆会话 |
| 视频侧 | 194 帧采集 / 193 帧发出、10.7 fps、末次延迟 63 ms | 静态桌面下 DDA 不出帧，属既有机器边界，与本轮改动无关 |

### 6.3 顺带复现的一次 macOS 慢答复

同日另一场运行里 `control SETUP answered 200 OK in 11520 ms`（`receiver header 69141745 + processing 11512`）。
这正是把 SESSION 级 `SESSION_READ_TIMEOUT` 放宽后仍能被容纳的情形：接收端冷启动时坐足十几秒再答 200，
普通 LAN 读超时会在答案到达前把 socket 判死（前一轮已按此结论修复，本轮为第二次独立观测到该形状）。

## 7. 未证明 / 限制

- **是否出声未经人耳确认**。已证明的是协商、封包格式、投递端口与会话存活；ALAC verbatim 的解码与
  ChaCha20-Poly1305 的解锁是否被 macOS 采纳成 PCM，只能靠听。
- 自研中枢接收端不解 AirPlay 2 镜像音频（只统计字节），故不能作为替代判据。
- 音频与视频未做时间轴互校：两侧共用同一个 `MediaClock` 锚点与 announce 机制，但没有 A/V 漂移测量。
- 未覆盖 AppleTV 硬件与 AirReceiver（安卓）的 AirPlay 2 音频路径；后者只走 RTSP SETUP 方言。
- 本轮为让 macOS 采纳 `ct=2` 声明而没有回退到"AAC-LC 冒充 AP2"的路径：若某接收端只接受 `ct=4`，
  当前 AP2 泵不会自动降级，会停在"协商失败→只投画面"。

## 8. 环境事件（与代码无关，但影响本轮）

- **D: 盘 127 GB 已用满，剩余 111 MB**。`cargo build --tests --examples` 在链接阶段连续失败，
  先后报 `link.exe failed: exit code 1318`、`exit code 1102`（commitment limit），单 target 构建才通过；
  页面文件在 C:（分配 14.5 GB / 峰值 6.8 GB），提交余量 16.7 GB。**本轮改用
  `CARGO_TARGET_DIR=C:\Users\戎耀会\AppData\Local\Temp\aerosend-target` 构建与运行**，未删除任何仓库文件。
  D: 盘需要清理，否则会同时卡住会议中枢的构建。
- 上一轮遗留的互操作运行（PID 25664 测试二进制及其 cargo 13788/10784，11:54 启动）在音频等待里挂死，
  会占住 iMac 的镜像会话并污染后续测量，已按 PID 核对命令行后终止。

## 9. 复现

```text
# 1) 已配对（配码一次即可，凭据与密码存 %APPDATA%\com.aerosend.app）
cargo run --example pair_headless -- 192.168.0.109:7000 9966

# 2) 产品路径：20 s 连投，本机需有正在播放的声音（WASAPI loopback 只镜像实时播放）
ffplay -nodisp -autoexit -loglevel quiet -f lavfi -i "sine=frequency=440:duration=24" &
RUST_LOG=info cargo run --example mirror_with_pairing -- 192.168.0.109:7000 20

# 3) 互操作用例（含方言断言）
AEROSEND_PEER=192.168.0.109:7000 cargo test --test test_interop_airplay -- \
  --ignored --nocapture --test-threads=1 a_real_airplay_receiver_takes_our_mirroring_handshake

# 4) 单元测试
cargo test --lib
```
