import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { FilePeer, ReceivedFile, TransferSnapshot } from "../types";

/**
 * The file transfer page: this machine as a drop target for the room.
 *
 * The server is a SnapDrop-compatible page: a phone opens the QR code, and the
 * desktop appears in its peer list. A phone that picks the desktop relays the
 * file over the socket the page already speaks; anything else can POST to
 * `/upload`. This page is the switch, the join code, and the receipt.
 */
export default function Files() {
  const [snapshot, setSnapshot] = useState<TransferSnapshot | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [draftDir, setDraftDir] = useState("");
  const [draftPort, setDraftPort] = useState("7878");
  const [flash, setFlash] = useState<string | null>(null);

  async function refresh() {
    try {
      const next = await invoke<TransferSnapshot>("transfer_status");
      setSnapshot(next);
    } catch (e) {
      setError(String(e));
    }
  }

  useEffect(() => {
    void refresh();
    const id = setInterval(() => void refresh(), 2000);
    const stop = listen<ReceivedFile>("transfer-file", (event) => {
      setFlash(`${event.payload.name} 已收到`);
      window.setTimeout(() => setFlash(null), 3200);
      void refresh();
    });
    return () => {
      clearInterval(id);
      void stop.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    if (!snapshot) return;
    setDraftName(snapshot.status.deviceName);
    setDraftDir(snapshot.status.storageDir);
    setDraftPort(String(snapshot.status.port));
  }, [
    snapshot?.status.deviceName,
    snapshot?.status.storageDir,
    snapshot?.status.port,
  ]);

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

  const running = snapshot?.status.running ?? false;

  function start() {
    return run("正在开启…", async () => {
      const port = Number(draftPort) || 7878;
      // Persist the draft first: picking a directory and pressing 开启传送
      // should use that directory, not the previously saved one.
      await invoke<TransferSnapshot>("transfer_set_config", {
        deviceName: draftName,
        storageDir: draftDir,
        port,
      });
      const next = await invoke<TransferSnapshot>("transfer_start", { port });
      setSnapshot(next);
      setNotice(next.status.url ? `传送页已就绪：${next.status.url}` : "传送页已就绪");
    });
  }

  function stop() {
    return run("正在停止…", async () => {
      const next = await invoke<TransferSnapshot>("transfer_stop");
      setSnapshot(next);
      setNotice("传送已停止");
    });
  }

  function saveConfig() {
    return run("正在保存…", async () => {
      const next = await invoke<TransferSnapshot>("transfer_set_config", {
        deviceName: draftName,
        storageDir: draftDir,
        port: Number(draftPort) || 7878,
      });
      setSnapshot(next);
      setNotice("已保存");
    });
  }

  async function pickDir() {
    try {
      const picked = await invoke<string | null>("transfer_pick_dir");
      if (picked) setDraftDir(picked);
    } catch (e) {
      setError(String(e));
    }
  }

  async function sendTo(peer: FilePeer) {
    try {
      const path = await invoke<string | null>("transfer_pick_file");
      if (!path) return;
      setBusy("正在发送…");
      setError(null);
      const reply = await invoke<string>("transfer_send", { peerId: peer.id, path });
      setNotice(`已发送到 ${peer.name}：${reply}`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  }

  const files = snapshot?.received ?? [];

  return (
    <div className="stack">
      {error && <div className="banner danger">{error}</div>}
      {notice && !error && <div className="notice">{notice}</div>}
      {flash && <div className="notice">{flash}</div>}

      <section className={running ? "transfer-live" : "hero transfer-intro"}>
        {running && snapshot?.status.url ? (
          <div className="transfer-body">
            <div className="join-card">
              {snapshot.status.qr ? (
                <img className="join-qr" src={snapshot.status.qr} alt="传送页二维码" />
              ) : (
                <div className="join-qr placeholder">QR</div>
              )}
              <div className="join-text">
                <span className="hero-screen-tag">手机扫码，或直接在浏览器打开</span>
                <strong className="join-url">{snapshot.status.url}</strong>
                <span className="field-hint">
                  页面里把文件拖到「{snapshot.status.deviceName}」即可；也可以对 /upload
                  直接 POST 一个 multipart 文件。
                </span>
              </div>
            </div>

            <div className="receiver-side">
              <div className="metric-grid two">
                <Metric label="本次已收" value={String(files.length)} unit="个" />
                <Metric
                  label="总计"
                  value={formatBytes(files.reduce((sum, file) => sum + file.bytes, 0)).split(" ")[0]}
                  unit={formatBytes(files.reduce((sum, file) => sum + file.bytes, 0)).split(" ")[1]}
                />
                <Metric label="端口" value={String(snapshot.status.port)} />
              </div>

              <div className="field compact">
                <div className="field-main">
                  <label>保存目录</label>
                  <p className="field-hint path-hint">{snapshot.status.storageDir}</p>
                </div>
                <div className="field-control">
                  <button
                    className="btn ghost sm"
                    onClick={() => void invoke("transfer_open_dir", { path: snapshot.status.storageDir })}
                  >
                    打开
                  </button>
                </div>
              </div>

              <div className="actions">
                <button className="btn danger" onClick={() => void stop()} disabled={!!busy}>
                  {busy ?? "停止传送"}
                </button>
              </div>
            </div>
          </div>
        ) : (
          <>
            <div className="receiver-visual">
              <span className="receiver-visual-icon blue">
                <svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
                  <path d="M12 3v12M7 10l5 5 5-5" />
                  <path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2" />
                </svg>
              </span>
              <strong>让手机把文件丢过来</strong>
              <span>开启后会出现一个二维码，手机扫码即可发送照片、视频与文档；不需要装任何 App。</span>
            </div>

            <div className="hero-copy">
              <h2>局域网文件传送</h2>
              <p>
                本机运行一个 SnapDrop 兼容的传送页：手机在浏览器里就能把文件传进来，也可以直接
                POST 到本机端口。收到的文件按「设备名 + 时间」落盘，列表只记本次会话。
              </p>

              <div className="field compact">
                <div className="field-main">
                  <label htmlFor="transfer-name">设备名称</label>
                  <p className="field-hint">手机页面上看到的名字。</p>
                </div>
                <div className="field-control">
                  <input
                    id="transfer-name"
                    className="input wide"
                    value={draftName}
                    onChange={(e) => setDraftName(e.target.value)}
                    disabled={running}
                  />
                </div>
              </div>

              <div className="field compact">
                <div className="field-main">
                  <label htmlFor="transfer-dir">保存目录</label>
                  <p className="field-hint">{draftDir || "选择一个文件夹"}</p>
                </div>
                <div className="field-control">
                  <button className="btn ghost sm" onClick={() => void pickDir()} disabled={running}>
                    选择…
                  </button>
                </div>
              </div>

              <div className="field compact">
                <div className="field-main">
                  <label htmlFor="transfer-port">端口</label>
                  <p className="field-hint">默认 7878。改端口后手机需要用新地址。</p>
                </div>
                <div className="field-control">
                  <input
                    id="transfer-port"
                    className="input narrow"
                    type="number"
                    value={draftPort}
                    onChange={(e) => setDraftPort(e.target.value)}
                    disabled={running}
                  />
                </div>
              </div>

              <div className="actions">
                <button className="btn primary" onClick={() => void start()} disabled={!!busy}>
                  {busy ?? "开启传送"}
                </button>
                <button className="btn ghost" onClick={() => void saveConfig()} disabled={!!busy || running}>
                  保存设置
                </button>
              </div>
            </div>
          </>
        )}
      </section>

      <section className="section">
        <header className="section-head">
          <div>
            <h2>发送到另一台 AirCast Studio</h2>
            <p>
              {running
                ? snapshot?.status.peers.length
                  ? `${snapshot.status.peers.length} 台在线`
                  : "正在寻找同一局域网内开启传送的设备"
                : "开启传送后才能发现其他设备"}
            </p>
          </div>
        </header>

        {snapshot?.status.peers.length ? (
          <div className="card">
            <div className="list">
              {snapshot.status.peers.map((peer: FilePeer) => (
                <div className="offered-row" key={peer.id}>
                  <span className="list-icon">
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
                      <rect x="2" y="4" width="20" height="13" rx="2" />
                      <path d="M8 21h8M12 17v4" />
                    </svg>
                  </span>
                  <span className="list-text">
                    <strong>{peer.name}</strong>
                    <span>{peer.host}:{peer.port}</span>
                  </span>
                  <button
                    className="btn soft sm"
                    onClick={() => void sendTo(peer)}
                    disabled={!!busy}
                  >
                    发送文件…
                  </button>
                </div>
              ))}
            </div>
          </div>
        ) : (
          <div className="card empty">
            <p>{running ? "还没有发现其他设备" : "传送未开启"}</p>
            <span>两台电脑都打开「文件 → 开启传送」，它们会通过 mDNS 自动出现在这里。</span>
          </div>
        )}
      </section>

      <section className="section">
        <header className="section-head">
          <div>
            <h2>本次收到的文件</h2>
            <p>{files.length > 0 ? `${files.length} 个` : "还没有收到文件"}</p>
          </div>
          {files.length > 0 && snapshot && (
            <button
              className="btn ghost sm"
              onClick={() => void invoke("transfer_open_dir", { path: snapshot.status.storageDir })}
            >
              在资源管理器中打开
            </button>
          )}
        </header>

        {files.length === 0 ? (
          <div className="card empty">
            <span className="empty-icon">
              <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
                <path d="M12 3v12M7 10l5 5 5-5" />
                <path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2" />
              </svg>
            </span>
            <p>开启传送后，手机发来的文件会出现在这里</p>
            <span>文件本体直接落到保存目录，这里只是本次会话的回执。</span>
          </div>
        ) : (
          <div className="card">
            <div className="list">
              {files.map((file) => (
                <div className="offered-row" key={file.path + file.at}>
                  <span className="list-icon">
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
                      <path d="M14 3v5h5" />
                      <path d="M6 3h8l5 5v11a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z" />
                    </svg>
                  </span>
                  <span className="list-text">
                    <strong>{file.name}</strong>
                    <span>
                      {formatBytes(file.bytes)} · {formatWhen(file.at)}
                    </span>
                  </span>
                  <span className="uri" title={file.path}>
                    {file.path}
                  </span>
                </div>
              ))}
            </div>
          </div>
        )}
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

function formatBytes(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`;
  if (bytes < 1_000_000) return `${(bytes / 1000).toFixed(1)} kB`;
  if (bytes < 1_000_000_000) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  return `${(bytes / 1_000_000_000).toFixed(2)} GB`;
}

function formatWhen(at: number): string {
  const seconds = Math.max(0, Math.round((Date.now() - at) / 1000));
  if (seconds < 60) return "刚刚";
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分钟前`;
  return `${Math.floor(seconds / 3600)} 小时前`;
}
