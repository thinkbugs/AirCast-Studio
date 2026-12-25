import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import MirrorStage, { type StageStats } from "../components/MirrorStage";
import type {
  BrowserStatus,
  DlnaStatus,
  MonitorInfo,
  ReceiverSettings,
  ReceiverStatus,
} from "../types";

/** A mirror surface is fed by exactly one transport at a time. */
type Source = "airplay" | "browser";

/**
 * The receiving page: this machine as a cast target.
 *
 * The page is one wall and three doors. The wall on top is whatever the
 * senders are actually painting — the shared decoder for AirPlay and the
 * browser channel, or the renderer's own screen for DLNA. The three doors
 * below are the transports, each with its own switch, so an operator can see
 * at a glance which one to open without reading three different layouts.
 */
export default function Receiver() {
  const [settings, setSettings] = useState<ReceiverSettings | null>(null);
  const [status, setStatus] = useState<ReceiverStatus | null>(null);
  const [browser, setBrowser] = useState<BrowserStatus | null>(null);
  const [dlna, setDlna] = useState<DlnaStatus | null>(null);
  const [running, setRunning] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [draftPort, setDraftPort] = useState("5000");
  const [stage, setStage] = useState<StageStats | null>(null);
  const [monitors, setMonitors] = useState<MonitorInfo[]>([]);
  const [monitor, setMonitor] = useState<number>(0);
  const [stageOpen, setStageOpen] = useState(false);
  const [source, setSource] = useState<Source>("airplay");
  /** When the current sender connected. The engine's `seconds` counts audio
   *  frames, so a mirror-only session would show 00:00. */
  const [connectedAt, setConnectedAt] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());

  const refresh = useCallback(async () => {
    try {
      const [next, mirror, renderer] = await Promise.all([
        invoke<ReceiverStatus | null>("receiver_status"),
        invoke<BrowserStatus | null>("browser_status"),
        invoke<DlnaStatus | null>("dlna_status"),
      ]);
      setStatus(next);
      setRunning(next !== null);
      setBrowser(mirror);
      setDlna(renderer);
      setStageOpen(await invoke<boolean>("receiver_stage_state"));
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    setConnectedAt((current) => (status?.connected ? (current ?? Date.now()) : null));
  }, [status?.connected]);

  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, []);

  useEffect(() => {
    invoke<ReceiverSettings>("receiver_settings")
      .then((loaded) => {
        setSettings(loaded);
        setDraftName(loaded.name);
        setDraftPort(String(loaded.port));
      })
      .catch((e) => setError(String(e)));
    invoke<MonitorInfo[]>("receiver_monitors")
      .then((list) => {
        setMonitors(list);
        const target = list.find((item) => item.primary) ?? list[0];
        setMonitor(target?.index ?? 0);
      })
      .catch(() => undefined);
    void refresh();
    const id = setInterval(() => void refresh(), 1000);
    return () => clearInterval(id);
  }, [refresh]);

  const mirroring = Boolean(status?.mirroring);
  const browserLive = Boolean(browser?.listening);
  const browserCasting = Boolean(browser?.connected);
  const dlnaLive = dlna !== null;
  const dlnaPlaying = dlna?.phase === "playing";

  // Whoever starts sending owns the picture; the operator can still override.
  useEffect(() => {
    if (mirroring) setSource("airplay");
    else if (browserCasting) setSource("browser");
  }, [mirroring, browserCasting]);

  const openStage = useCallback(async (index: number) => {
    try {
      await invoke("receiver_stage_open", { monitor: index });
      setStageOpen(true);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  const closeStage = useCallback(async () => {
    try {
      await invoke("receiver_stage_close");
    } catch {
      // Already gone.
    }
    setStageOpen(false);
  }, []);

  async function run(label: string, action: () => Promise<void>) {
    setBusy(label);
    setError(null);
    setNotice(null);
    try {
      await action();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  }

  function start() {
    return run("正在开启…", async () => {
      const next = await invoke<ReceiverStatus>("receiver_start", {
        name: draftName.trim() || settings?.name,
        port: Number(draftPort) || 0,
      });
      setStatus(next);
      setRunning(true);
      setNotice(`已在 ${next.address}:${next.port} 广播「${next.name}」`);
    });
  }

  function stop() {
    return run("正在停止…", async () => {
      await invoke("receiver_stop");
      setStatus(null);
      setRunning(false);
      setNotice("AirPlay 接收已停止，广播已撤销");
    });
  }

  async function saveIdentity() {
    await run("正在保存…", async () => {
      const next = await invoke<ReceiverSettings>("set_receiver_settings", {
        settings: { name: draftName.trim(), port: Number(draftPort) || 0 },
      });
      setSettings(next);
      setNotice("已保存：AirPlay 广播、浏览器投屏与 DLNA 设备名都使用这个名字");
    });
  }

  function startBrowser() {
    return run("正在开启…", async () => {
      const next = await invoke<BrowserStatus>("browser_start");
      setBrowser(next);
      setNotice(`浏览器投屏已监听 ${next.address}，配对码 ${next.code}`);
    });
  }

  function stopBrowser() {
    return run("正在关闭…", async () => {
      await invoke("browser_stop");
      setBrowser(null);
      setStage(null);
      setNotice("浏览器投屏通道已关闭");
    });
  }

  function startDlna() {
    return run("正在开启…", async () => {
      const next = await invoke<DlnaStatus>("dlna_start", { monitor });
      setDlna(next);
      setNotice(`DLNA 渲染器已广播为「${next.name}」，画面将铺满选中的显示器`);
    });
  }

  function hideDlna() {
    return run("正在收起…", async () => {
      await invoke("dlna_hide");
      setNotice("DLNA 画面已收起；再次点「放到扩展屏」可重新显示");
    });
  }

  function stopDlna() {
    return run("正在下线…", async () => {
      await invoke("dlna_stop");
      setDlna(null);
      setNotice("DLNA 渲染器已下线");
    });
  }

  /** The renderer's picture is its own window; send it to the chosen screen. */
  function showDlna() {
    return run("正在放置…", async () => {
      await invoke("dlna_monitor", { monitor });
      setNotice("DLNA 画面已放到选中的显示器");
    });
  }

  const liveAirplay = running && status !== null;
  const live = liveAirplay || browserLive;
  const sources: Source[] = [];
  if (liveAirplay) sources.push("airplay");
  if (browserLive) sources.push("browser");
  const shown: Source = sources.includes(source) ? source : (sources[0] ?? "airplay");
  const mirrorLive = shown === "airplay" ? mirroring : browserCasting;
  // The channel this wall is pointed at is open, whether or not someone is
  // sending yet: attaching the decoder now means the first frame lands without
  // waiting for the status poll to notice a new sender.
  const stageArmed = sources.includes(shown);
  // DLNA owns no decoder here: its window is the picture, this side only reports.
  const wallLive = mirrorLive || dlnaPlaying;

  return (
    <div className="stack">
      {error && <div className="banner danger">{error}</div>}
      {notice && !error && <div className="notice">{notice}</div>}

      <section className="receiver-live">
        <header className="session-head">
          <span className={wallLive ? "live-dot" : "status-dot connecting"} />
          <h2>
            {wallLive
              ? "正在接收画面"
              : live || dlnaLive
                ? "已就绪，等待投屏"
                : "接收未开启"}
          </h2>
          {sources.length > 1 && (
            <div className="source-switch">
              {sources.map((item) => (
                <button
                  key={item}
                  className={item === shown ? "active" : ""}
                  onClick={() => setSource(item)}
                >
                  {item === "airplay" ? "AirPlay" : "浏览器"}
                </button>
              ))}
            </div>
          )}
          <span className="session-target">
            {sources.length > 0
              ? shown === "airplay"
                ? status?.name
                : browser?.name
              : dlna?.name}
          </span>
          <span className="session-host mono">
            {sources.length > 0
              ? shown === "airplay"
                ? `${status?.address}:${status?.port}`
                : browser?.address
              : dlna
                ? hostOf(dlna.location)
                : ""}
          </span>
          {sources.length > 0 && (
            <span className="session-timer">
              {formatDuration(connectedAt ? (now - connectedAt) / 1000 : 0)}
            </span>
          )}
        </header>

        <div className="receiver-body">
          <div className="stage-shell">
            {sources.length === 0 ? (
              <div className="stage">
                <div className="stage-placeholder">
                  <span className="stage-pulse" />
                  {dlnaLive ? (
                    <>
                      <strong>DLNA 的画面在它自己的窗口里</strong>
                      <span>
                        系统媒体引擎（macOS 为 AVPlayer）直接渲染视频，不经过这里的解码面。用下面 DLNA 卡片里的「放到扩展屏」把它铺满选中的显示器。
                      </span>
                    </>
                  ) : (
                    <>
                      <strong>下面开启任意一种接收</strong>
                      <span>
                        手机的控制中心、浏览器扩展、投屏 App 都能把画面送到这台电脑；三种来源可以同时开着。
                      </span>
                    </>
                  )}
                </div>
              </div>
            ) : stageOpen ? (
              <div className="stage stage-elsewhere">
                <div className="stage-placeholder">
                  <span className="stage-pulse" />
                  <strong>画面在投屏窗口中</strong>
                  <span>投屏窗口在另一块屏幕上全屏显示；这里保持可操作，也可以把它叫回来。</span>
                  <button className="btn soft sm" onClick={() => void openStage(monitor)}>
                    回到本窗口
                  </button>
                </div>
              </div>
            ) : (
              <MirrorStage active={stageArmed} source={shown} onStats={setStage} />
            )}
          </div>

          <div className="receiver-side">
            {shown === "airplay" && status ? (
              <>
                <div className="metric-grid two">
                  <Metric label="已收帧" value={status.mirrorFrames.toLocaleString()} />
                  <Metric label="关键帧" value={status.mirrorKeyframes.toLocaleString()} />
                  <Metric
                    label="画面"
                    value={status.mirrorWidth ? `${status.mirrorWidth}×${status.mirrorHeight}` : "—"}
                  />
                  <Metric label="解码帧率" value={stage ? String(stage.fps) : "—"} unit="fps" />
                  <Metric
                    label="传输延迟"
                    value={status.mirrorLatencyMs ? status.mirrorLatencyMs.toFixed(0) : "—"}
                    unit="ms"
                  />
                  <Metric label="丢弃帧" value={status.mirrorDrops.toLocaleString()} />
                </div>
                <p className="field-hint">
                  {status.connected
                    ? status.mirroring
                      ? "投屏端已连接，画面正在传输。"
                      : "投屏端已连接，等待画面。"
                    : `还没有设备连上来。在控制中心里选「${status.name}」即可。`}
                  镜像音频（AAC-ELD）只统计不播放；RAOP 音频会直接送到系统默认输出。
                </p>
              </>
            ) : browser ? (
              <>
                <div className="metric-grid two">
                  <Metric label="已收帧" value={browser.frames.toLocaleString()} />
                  <Metric label="关键帧" value={browser.keyframes.toLocaleString()} />
                  <Metric
                    label="画面"
                    value={browser.width ? `${browser.width}×${browser.height}` : "—"}
                  />
                  <Metric label="解码帧率" value={stage ? String(stage.fps) : "—"} unit="fps" />
                  <Metric label="丢弃帧" value={browser.drops.toLocaleString()} />
                  <Metric label="连接端" value={browser.peer ? baseName(browser.peer) : "—"} />
                </div>
                <p className="field-hint">
                  {browser.connected
                    ? "浏览器扩展已连上，画面正在传输。"
                    : `在浏览器扩展里填 ${browser.address} 与配对码 ${browser.code}。`}
                  这条通道传的是 H.264 关键帧+帧序列，与 AirPlay 镜像共用同一个解码面和同一个投屏窗口。
                </p>
              </>
            ) : null}

            {dlna && (
              <div className="receiver-dlna-strip">
                <Fact label="正在播" value={dlna.uri ? baseName(dlna.uri) : "—"} title={dlna.uri ?? undefined} />
                <Fact label="播放状态" value={phaseText(dlna.phase)} />
                <span className="source-idle">
                  DLNA 的画面是系统媒体引擎自己的窗口：{monitors.length > 1 ? "已跟随上面选好的显示器全屏，可在 DLNA 卡片里重新放置。" : "在这块屏幕上全屏，可在 DLNA 卡片里重新放置。"}
                </span>
              </div>
            )}

            <div className="actions">
              {sources.length > 0 &&
                (stageOpen ? (
                  <button className="btn soft" onClick={() => void closeStage()}>
                    收起投屏窗口
                  </button>
                ) : (
                  <button className="btn soft" onClick={() => void openStage(monitor)}>
                    打开投屏窗口
                  </button>
                ))}
            </div>
          </div>
        </div>
      </section>

      <section className="card receiver-bar">
        <div className="receiver-bar-field">
          <label htmlFor="receiver-name">设备名称</label>
          <input
            id="receiver-name"
            className="input"
            value={draftName}
            onChange={(e) => setDraftName(e.target.value)}
            disabled={running}
          />
        </div>
        <div className="receiver-bar-field narrow">
          <label htmlFor="receiver-port">RTSP 端口</label>
          <input
            id="receiver-port"
            className="input narrow"
            type="number"
            value={draftPort}
            onChange={(e) => setDraftPort(e.target.value)}
            disabled={running}
          />
        </div>
        <div className="receiver-bar-field">
          <label htmlFor="receiver-monitor">投屏窗口放在</label>
          <div className="select">
            <select
              id="receiver-monitor"
              value={monitor}
              onChange={(e) => setMonitor(Number(e.target.value))}
            >
              {monitors.map((item) => (
                <option key={item.index} value={item.index}>
                  {item.name} · {item.width}×{item.height}
                  {item.primary ? "（主屏）" : ""}
                </option>
              ))}
              {monitors.length === 0 && <option value={0}>默认显示器</option>}
            </select>
          </div>
        </div>
        <button
          className="btn ghost"
          onClick={() => void saveIdentity()}
          disabled={!!busy || running}
        >
          保存名称与端口
        </button>
        <p className="field-hint receiver-bar-hint">
          名称由三种接收共用；改完要重新开启接收才生效。投屏窗口和 DLNA 画面都落在选中的这块屏上。
        </p>
      </section>

      <section className="source-grid">
        <div className="card source-card">
          <header className="source-head">
            <strong>AirPlay 接收</strong>
            <span className={`status-dot ${liveAirplay ? "" : "off"}`} />
          </header>
          <p className="field-hint">
            iPhone、iPad 与 Mac 的控制中心。本机跑完整的 AirPlay 1 链路：mDNS 广播、RTSP 控制、
            pair-verify 授权、FairPlay 解密与 H.264 镜像通道。
          </p>
          {liveAirplay && status ? (
            <div className="source-facts">
              <Fact label="广播名" value={status.name} />
              <Fact label="地址" value={`${status.address}:${status.port}`} mono />
              <Fact label="授权" value={status.paired ? "pair-verify 已通过" : "等待连接"} />
            </div>
          ) : (
            <p className="source-idle">未开启。开启后控制中心里会出现上面填的设备名称。</p>
          )}
          <div className="actions">
            {liveAirplay ? (
              <button className="btn danger" onClick={() => void stop()} disabled={!!busy}>
                {busy ?? "停止 AirPlay 接收"}
              </button>
            ) : (
              <button className="btn primary" onClick={() => void start()} disabled={!!busy}>
                {busy ?? "开启 AirPlay 接收"}
              </button>
            )}
          </div>
        </div>

        <div className="card source-card">
          <header className="source-head">
            <strong>浏览器投屏</strong>
            <span className={`status-dot ${browserLive ? "" : "off"}`} />
          </header>
          <p className="field-hint">
            浏览器扩展把标签页编码成 H.264，通过局域网 WebSocket 连过来，画面与 AirPlay 共用同一个投屏窗口。
            配对码六位数，改码需重新开启通道。
          </p>
          {browserLive && browser ? (
            <div className="source-facts">
              <Fact label="连接地址" value={browser.address} mono />
              <Fact label="配对码" value={browser.code} mono />
              <Fact label="状态" value={browser.connected ? "扩展已连接" : "等待扩展"} />
            </div>
          ) : (
            <p className="source-idle">
              未开启。端口固定 9407，扩展的局域网搜索只找这个端口；被占用时先关掉另一个接收端。
            </p>
          )}
          <div className="actions">
            {browserLive ? (
              <button className="btn danger" onClick={() => void stopBrowser()} disabled={!!busy}>
                {busy ?? "关闭通道"}
              </button>
            ) : (
              <button className="btn soft" onClick={() => void startBrowser()} disabled={!!busy}>
                {busy ?? "开启浏览器投屏"}
              </button>
            )}
          </div>
        </div>

        <div className="card source-card">
          <header className="source-head">
            <strong>DLNA / UPnP 渲染器</strong>
            <span className={`status-dot ${dlnaLive ? "" : "off"}`} />
          </header>
          <p className="field-hint">
            本机以 MediaRenderer 身份广播，手机投屏 App、Kodi 等控制点可以把视频或音乐推过来；
            播放由系统媒体引擎负责。
          </p>
          {dlnaLive && dlna ? (
            <>
              <div className="source-facts">
                <Fact
                  label="设备地址"
                  value={hostOf(dlna.location)}
                  mono
                  title={dlna.location}
                />
                <Fact label="播放状态" value={phaseText(dlna.phase)} />
                <Fact
                  label="正在播"
                  value={dlna.uri ? baseName(dlna.uri) : "—"}
                  title={dlna.uri ?? undefined}
                />
              </div>
              {dlna.error && <p className="source-warn">{dlna.error}</p>}
            </>
          ) : (
            <p className="source-idle">未上线。SSDP 广播与 SOAP 控制端口都是 8290。</p>
          )}
          <div className="actions">
            {dlnaLive ? (
              <>
                <button className="btn soft" onClick={() => void showDlna()} disabled={!!busy}>
                  {busy ?? "放到扩展屏"}
                </button>
                <button className="btn ghost" onClick={() => void hideDlna()} disabled={!!busy}>
                  收起画面
                </button>
                <button className="btn danger" onClick={() => void stopDlna()} disabled={!!busy}>
                  {busy ?? "下线渲染器"}
                </button>
              </>
            ) : (
              <button className="btn soft" onClick={() => void startDlna()} disabled={!!busy}>
                {busy ?? "开启 DLNA"}
              </button>
            )}
          </div>
        </div>
      </section>
    </div>
  );
}

function Metric({ label, value, unit }: { label: string; value: string; unit?: string }) {
  return (
    <div className="metric">
      <span className="metric-label">{label}</span>
      <span className="metric-value">
        {value}
        {unit && <em>{unit}</em>}
      </span>
    </div>
  );
}

function Fact({
  label,
  value,
  mono,
  title,
}: {
  label: string;
  value: string;
  mono?: boolean;
  title?: string;
}) {
  return (
    <div className="source-fact">
      <span className="metric-label">{label}</span>
      <span className={mono ? "mono" : ""} title={title}>
        {value}
      </span>
    </div>
  );
}

function formatDuration(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => n.toString().padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}

function phaseText(phase: string): string {
  switch (phase) {
    case "playing":
      return "播放中";
    case "paused":
      return "已暂停";
    case "loading":
      return "缓冲中";
    case "stopped":
      return "已停止";
    case "ended":
      return "已播完";
    case "error":
      return "播放出错";
    default:
      return "空闲";
  }
}

/** A URI or `host:port` peer is long; show the interesting tail. */
function baseName(value: string): string {
  const tail = value.split(/[\\/]/).filter(Boolean).pop() ?? value;
  return tail.length > 42 ? `${tail.slice(0, 39)}…` : tail;
}

/** The `host:port` a description URL points at — what a controller types. */
function hostOf(url: string): string {
  const withoutScheme = url.replace(/^https?:\/\//, "");
  const host = withoutScheme.split(/[/?#]/)[0];
  return host || url;
}
