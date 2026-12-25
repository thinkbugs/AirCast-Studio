import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import FirewallHelp from "../components/FirewallHelp";
import type { CastStatus, OfferedFile, RendererInfo } from "../types";
import { castStateLabel } from "../labels";

/** Tauri serializes a structured command error as an object like { message }.
 *  Interpolating that directly shows "[object Object]"; unwrap the message. */
function errorText(error: unknown): string {
  if (typeof error === "string") return error;
  if (error && typeof error === "object") {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message.trim()) return message;
    try {
      return JSON.stringify(error);
    } catch {
      return String(error);
    }
  }
  return String(error);
}

interface MediaProps {
  /** Failures are shown in the window-wide bar the app already owns. */
  onError: (message: string) => void;
}

/**
 * The media page: pick a renderer, hand it a video, a photo, a song or a URL,
 * and drive its transport. Every number shown is the device's own — position
 * comes from GetPositionInfo at 1 Hz, volume from GetVolume — so a TV remote
 * stays honest with this screen.
 */
export default function Media({ onError }: MediaProps) {
  const [renderers, setRenderers] = useState<RendererInfo[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [status, setStatus] = useState<CastStatus | null>(null);
  const [offered, setOffered] = useState<OfferedFile[]>([]);
  const [scanning, setScanning] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [address, setAddress] = useState("");
  const [streamUrl, setStreamUrl] = useState("");
  const [streamTitle, setStreamTitle] = useState("");
  const [volume, setVolume] = useState(50);
  /** Where the slider is being dragged to; null when it is tracking the device. */
  const [draftSeek, setDraftSeek] = useState<number | null>(null);
  const selectedIdRef = useRef<string | null>(null);
  selectedIdRef.current = selectedId;

  async function refreshRenderers() {
    try {
      const list = await invoke<RendererInfo[]>("renderers");
      setRenderers(list);
      setSelectedId((current) => {
        if (current && list.some((r) => r.id === current)) return current;
        // Open on something usable rather than on an empty panel.
        return list.find((r) => r.castable)?.id ?? null;
      });
    } catch (e) {
      onError(errorText(e));
    }
  }

  async function refreshOffered() {
    try {
      setOffered(await invoke<OfferedFile[]>("get_offered_files"));
    } catch {
      // The list is decoration; a failed read leaves the previous one.
    }
  }

  useEffect(() => {
    refreshRenderers();
    refreshOffered();
    const id = setInterval(refreshRenderers, 2000);
    return () => clearInterval(id);
  }, []);

  // Position only matters while we hold a session on the selected renderer.
  useEffect(() => {
    if (!selectedId) {
      setStatus(null);
      return;
    }
    setDraftSeek(null);
    let cancelled = false;
    const tick = async () => {
      try {
        const next = await invoke<CastStatus | null>("get_cast_status", {
          rendererId: selectedId,
        });
        if (!cancelled) setStatus(next);
      } catch {
        // One missed poll is not worth an error bar.
      }
    };
    tick();
    const id = setInterval(tick, 1000);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [selectedId]);

  // The device's own volume, asked once per selection.
  useEffect(() => {
    if (!selectedId) return;
    invoke<number>("get_renderer_volume", { rendererId: selectedId })
      .then(setVolume)
      .catch(() => undefined);
  }, [selectedId]);

  const selected = renderers.find((r) => r.id === selectedId) ?? null;

  async function run<T>(label: string, fn: () => Promise<T>): Promise<T | null> {
    setBusy(label);
    try {
      return await fn();
    } catch (e) {
      onError(`${label}: ${errorText(e)}`);
      return null;
    } finally {
      setBusy(null);
    }
  }

  async function scan() {
    setScanning(true);
    try {
      const list = await invoke<RendererInfo[]>("scan_renderers");
      setRenderers(list);
      setSelectedId((current) =>
        current && list.some((r) => r.id === current)
          ? current
          : (list.find((r) => r.castable)?.id ?? null),
      );
    } catch (e) {
      onError(`扫描失败：${errorText(e)}`);
    }
    setScanning(false);
  }

  async function addByAddress() {
    const location = address.trim();
    if (!location) return;
    const added = await run("正在添加设备", () =>
      invoke<RendererInfo>("add_renderer", { location }),
    );
    if (!added) return;
    setAddress("");
    setSelectedId(added.id);
    refreshRenderers();
  }

  async function forget(rendererId: string) {
    await run("正在移除设备", () =>
      invoke<boolean>("remove_renderer", { rendererId }),
    );
    if (selectedIdRef.current === rendererId) setSelectedId(null);
    refreshRenderers();
  }

  async function castPickedFile() {
    if (!selectedId) return;
    const path = await run("打开文件", () => invoke<string | null>("pick_media_file"));
    if (!path) return; // cancelled
    const next = await run("投送文件", () =>
      invoke<CastStatus>("cast_file", { rendererId: selectedId, path }),
    );
    if (next) {
      setStatus(next);
      refreshOffered();
    }
  }

  async function castStream() {
    if (!selectedId || !streamUrl.trim()) return;
    const next = await run("投送 URL", () =>
      invoke<CastStatus>("cast_url", {
        rendererId: selectedId,
        url: streamUrl.trim(),
        title: streamTitle.trim() || streamUrl.trim(),
      }),
    );
    if (next) setStatus(next);
  }

  async function transport(action: "Play" | "Pause" | "Stop") {
    if (!selectedId) return;
    const actionLabel = action === "Play" ? "播放" : action === "Pause" ? "暂停" : "停止";
    const next = await run(actionLabel, () =>
      invoke<CastStatus>("renderer_action", { rendererId: selectedId, action }),
    );
    if (next) setStatus(next);
  }

  async function commitSeek(seconds: number) {
    if (!selectedId) return;
    const next = await run("跳转", () =>
      invoke<CastStatus>("renderer_seek", { rendererId: selectedId, seconds }),
    );
    if (next) setStatus(next);
  }

  async function commitVolume(value: number) {
    if (!selectedId) return;
    await run("音量", () =>
      invoke<void>("set_renderer_volume", { rendererId: selectedId, volume: value }),
    );
  }

  const playing = status?.state === "PLAYING";
  const hasSession = Boolean(status?.active);
  const total = status?.totalSeconds ?? 0;
  const shownPosition = Math.round(draftSeek ?? status?.seconds ?? 0);
  /** What is on the renderer, read off the address we sent it. */
  const kind = status ? mediaKindOf(status.uri) : null;

  return (
    <div className="media-layout">
      <section className="card media-rail">
        <header className="section-head tight">
          <div>
            <h2>可投屏设备</h2>
            <p>{renderers.length > 0 ? `${renderers.length} 台在同一个网络` : "正在搜索局域网里的电视、盒子、音响"}</p>
          </div>
          <button className="btn ghost sm" onClick={scan} disabled={scanning}>
            {scanning ? "扫描中…" : "扫描"}
          </button>
        </header>

        {renderers.length === 0 ? (
          <div className="empty small">
            <span className="empty-icon">
              <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
                <rect x="2" y="7" width="20" height="13" rx="2" />
                <path d="M8 3h8" />
              </svg>
            </span>
            <p>暂时没有搜到设备</p>
            <span>确认设备和本机在同一个网络，或按下面的地址直接添加。</span>
          </div>
        ) : (
          <div className="list">
            {renderers.map((renderer) => (
              <div
                key={renderer.id}
                className={`list-row ${renderer.id === selectedId ? "selected" : ""}`}
              >
                <button
                  className="list-main"
                  onClick={() => setSelectedId(renderer.id)}
                  disabled={!renderer.castable}
                  title={renderer.error ?? renderer.baseUrl}
                >
                  <span className="list-icon">
                    <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
                      <rect x="2" y="4" width="20" height="13" rx="2" />
                      <path d="M8 21h8M12 17v4" />
                    </svg>
                  </span>
                  <span className="list-text">
                    <strong>{renderer.name || renderer.baseUrl}</strong>
                    <span>{rendererDetail(renderer)}</span>
                  </span>
                  <span className="list-flags">
                    {renderer.playing && <span className="badge live">播放中</span>}
                    {!renderer.reachable && <span className="badge off">离线</span>}
                    {!renderer.castable && <span className="badge off">非播放器</span>}
                  </span>
                </button>
                <button className="icon-btn" onClick={() => forget(renderer.id)} title="移除该设备">
                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                    <path d="M18 6L6 18M6 6l12 12" />
                  </svg>
                </button>
              </div>
            ))}
          </div>
        )}

        <div className="media-add">
          <label htmlFor="renderer-address">按地址添加</label>
          <div className="inline-form">
            <input
              id="renderer-address"
              className="input"
              placeholder="192.168.1.9:8290"
              title="设备的 IP 和端口，例如 192.168.1.9:8290"
              value={address}
              onChange={(e) => setAddress(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && addByAddress()}
            />
            <button className="btn soft sm" onClick={addByAddress} disabled={!address.trim()}>
              添加
            </button>
          </div>
        </div>
      </section>

      <section className="media-main">
        {!selected ? (
          renderers.length === 0 ? (
            <FirewallHelp
              title="没有找到可投屏的设备"
              desc="电视、盒子或音响要和本机连在同一个网络里，并在自己的设置中打开投屏接收。第一次使用时，Windows 防火墙会拦住设备的应答，放行一次就好。"
              steps={[
                "确认电视和本机连的是同一个 Wi-Fi 或同一路由器（访客网络通常不让设备互相访问）。",
                "在电视、盒子或音响的设置里打开「投屏 / DLNA / 多屏互动」，多数设备出厂时是关闭的。",
                "点上面的「以管理员身份添加放行规则」，完成后点「重新扫描」。",
                "还是找不到？在左侧「按地址添加」里填设备的 IP 和端口，可以直接投屏。",
              ]}
              onRescan={scan}
            />
          ) : (
            <div className="card empty">
              <span className="empty-icon">
                <svg width="28" height="28" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.4">
                  <path d="M5 12.55a11 11 0 0 1 14.08 0" />
                  <path d="M8.53 16.11a6 6 0 0 1 6.95 0" />
                  <path d="M1.42 9a16 16 0 0 1 21.16 0" />
                  <line x1="12" y1="20" x2="12.01" y2="20" />
                </svg>
              </span>
              <p>还没有选择设备</p>
              <span>在左侧选一台标着「可投屏」的设备，或按地址添加一台。</span>
            </div>
          )
        ) : (
          <>
            <article className="card player">
              <header className="player-head">
                <div>
                  <h2>{selected.name || selected.baseUrl}</h2>
                  <span className="muted">{selected.baseUrl}</span>
                </div>
                <span className={`badge ${selected.castable ? "ok" : "off"}`}>
                  {selected.castable ? "可投屏" : "非播放器"}
                </span>
              </header>

              {hasSession && status ? (
                <>
                  <div className="now">
                    <span className={`now-cover kind-${kind}`}>
                      <KindIcon kind={kind} />
                    </span>
                    <div className="now-body">
                      <strong className="now-title">{status.title}</strong>
                      <div className="now-tags">
                        {kind && <span className="chip">{KIND_LABEL[kind]}</span>}
                        <span className={`chip ${playing ? "live" : ""}`}>
                          {castStateLabel(status.state)}
                        </span>
                      </div>
                    </div>
                  </div>

                  {kind === "image" ? (
                    <p className="field-hint">图片没有进度条；显示期间可以停止，或改投其他文件。</p>
                  ) : (
                    <div className="progress">
                      <span className="time">{formatTime(shownPosition)}</span>
                      <input
                        type="range"
                        className="slider"
                        min={0}
                        max={Math.max(total, 1)}
                        step={1}
                        value={shownPosition}
                        disabled={total <= 0}
                        onChange={(e) => setDraftSeek(Number(e.target.value))}
                        onPointerUp={() => {
                          if (draftSeek !== null) commitSeek(draftSeek);
                          setDraftSeek(null);
                        }}
                      />
                      <span className="time">{formatTime(total)}</span>
                    </div>
                  )}

                  <div className="transport">
                    <button
                      className="round-btn"
                      onClick={() => transport("Play")}
                      disabled={playing || busy !== null}
                      title="播放"
                    >
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                        <path d="M8 5v14l11-7z" />
                      </svg>
                    </button>
                    <button
                      className="round-btn"
                      onClick={() => transport("Pause")}
                      disabled={!playing || busy !== null}
                      title="暂停"
                    >
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                        <rect x="6" y="5" width="4" height="14" />
                        <rect x="14" y="5" width="4" height="14" />
                      </svg>
                    </button>
                    <button
                      className="round-btn"
                      onClick={() => transport("Stop")}
                      disabled={busy !== null}
                      title="停止"
                    >
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor">
                        <rect x="6" y="6" width="12" height="12" />
                      </svg>
                    </button>

                    <label className="volume">
                      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
                        <path d="M11 5L6 9H3v6h3l5 4V5z" />
                        <path d="M15.5 8.5a5 5 0 0 1 0 7" />
                      </svg>
                      <input
                        type="range"
                        min={0}
                        max={100}
                        value={volume}
                        onChange={(e) => setVolume(Number(e.target.value))}
                        onPointerUp={(e) => commitVolume(Number(e.currentTarget.value))}
                      />
                      <span className="time">{volume}%</span>
                    </label>
                  </div>

                  <div className="player-foot">
                    <span>{formatBytes(status.bytesServed)} 已从本机送出</span>
                    <span className="uri" title={status.uri}>
                      {status.uri}
                    </span>
                  </div>
                </>
              ) : (
                <p className="field-hint">
                  {selected.castable
                    ? "空闲。从下面投一个本地文件，或把可访问的流地址交给它。"
                    : "该设备未提供 AVTransport 服务，无法投屏。"}
                </p>
              )}
            </article>

            <div className="source-grid">
              <article className="card source-card">
                <h3>本地文件</h3>
                <p>视频、图片与音乐。用 Windows 原生选择器挑文件，由内置媒体服务器供流。</p>
                <button
                  className="btn primary"
                  onClick={castPickedFile}
                  disabled={!selected.castable || busy !== null}
                >
                  选择媒体文件…
                </button>
              </article>

              <article className="card source-card">
                <h3>流地址</h3>
                <p>粘贴一个电视能打开的播放地址，本机不下载、不转码。</p>
                <div className="stacked-form">
                  <input
                    className="input"
                    placeholder="http://192.168.1.20:8080/live.mp4"
                    value={streamUrl}
                    onChange={(e) => setStreamUrl(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && castStream()}
                  />
                  <div className="inline-form">
                    <input
                      className="input"
                      placeholder="标题（可留空）"
                      value={streamTitle}
                      onChange={(e) => setStreamTitle(e.target.value)}
                      onKeyDown={(e) => e.key === "Enter" && castStream()}
                    />
                    <button
                      className="btn soft"
                      onClick={castStream}
                      disabled={!selected.castable || !streamUrl.trim()}
                    >
                      投送
                    </button>
                  </div>
                </div>
              </article>
            </div>

            {offered.length > 0 && (
              <article className="card">
                <header className="section-head tight">
                  <div>
                    <h2>正在提供</h2>
                    <p>电视正在从这台电脑播放的文件。</p>
                  </div>
                </header>
                <div className="list">
                  {offered.map((file) => (
                    <div className="offered-row" key={file.url}>
                      <span className="list-text">
                        <strong>{file.title}</strong>
                        <span>{file.mime} · {formatBytes(file.size)}</span>
                      </span>
                      <span className="uri" title={file.url}>
                        {file.url}
                      </span>
                    </div>
                  ))}
                </div>
              </article>
            )}
          </>
        )}
      </section>
    </div>
  );
}

// The address, plus the model only when the device calls itself something
// other than that — many renderers repeat the friendly name in both fields.
function rendererDetail(renderer: RendererInfo): string {
  const extra = renderer.model && renderer.model !== renderer.name ? renderer.model : null;
  return extra ? `${renderer.baseUrl} · ${extra}` : renderer.baseUrl;
}

function KindIcon({ kind }: { kind: MediaKind | null }) {
  if (kind === "image") {
    return (
      <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
        <rect x="3" y="3" width="18" height="18" rx="2" />
        <circle cx="8.5" cy="8.5" r="1.5" />
        <path d="M21 15l-5-5L5 21" />
      </svg>
    );
  }
  if (kind === "audio") {
    return (
      <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
        <path d="M9 18V5l12-2v13" />
        <circle cx="6" cy="18" r="3" />
        <circle cx="18" cy="16" r="3" />
      </svg>
    );
  }
  return (
    <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
      <rect x="2" y="4" width="20" height="16" rx="2" />
      <path d="M10 9l5 3-5 3z" />
    </svg>
  );
}

// What kind of media an address points at, from the extension the URL spells
// out. A served file carries its own extension for exactly this reason, and a
// photo has no position to seek to — showing a timeline for one says "broken
// player" when the device is doing precisely what it should.
function mediaKindOf(uri: string): MediaKind {
  const path = uri.split(/[?#]/)[0] ?? uri;
  const dot = path.lastIndexOf(".");
  const ext = dot < 0 ? "" : path.slice(dot + 1).toLowerCase();
  if (["jpg", "jpeg", "png", "gif", "webp", "bmp", "avif", "heic", "heif"].includes(ext)) {
    return "image";
  }
  if (["mp3", "m4a", "aac", "flac", "wav", "ogg", "oga", "opus", "wma"].includes(ext)) {
    return "audio";
  }
  return "video";
}

type MediaKind = "video" | "audio" | "image";

const KIND_LABEL: Record<MediaKind, string> = { video: "视频", audio: "音乐", image: "图片" };

function formatTime(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => n.toString().padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`;
  if (bytes < 1_000_000) return `${(bytes / 1000).toFixed(1)} kB`;
  if (bytes < 1_000_000_000) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  return `${(bytes / 1_000_000_000).toFixed(2)} GB`;
}
