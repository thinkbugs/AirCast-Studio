import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import FirewallHelp from "../components/FirewallHelp";
import type { AppState, Device } from "../types";
import { deviceTypeLabel } from "../labels";

interface DevicesProps {
  devices: Device[];
  state: AppState;
  scanning: boolean;
  rescanning: boolean;
  onSelectDevice: (device: Device) => void;
  onRescan: () => void;
}

export default function Devices({
  devices,
  state,
  scanning,
  rescanning,
  onSelectDevice,
  onRescan,
}: DevicesProps) {
  const [manualHost, setManualHost] = useState("");
  const [manualPort, setManualPort] = useState("7000");
  const [manualName, setManualName] = useState("");
  const [adding, setAdding] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);

  const streaming = state === "streaming";
  const mirrorable = devices.filter((d) => d.type === "airplay").length;
  const audioOnly = devices.length - mirrorable;

  async function handleAddManual() {
    if (!manualHost.trim()) return;
    setAdding(true);
    setAddError(null);
    try {
      await invoke("add_manual_device", {
        host: manualHost.trim(),
        port: parseInt(manualPort) || 7000,
        name: manualName.trim() || undefined,
      });
      setManualHost("");
      setManualPort("7000");
      setManualName("");
      onRescan();
    } catch (e) {
      setAddError(String(e));
    }
    setAdding(false);
  }

  return (
    <div className="stack">
      <section className="card discover-bar">
        <div className="discover-main">
          <span className={`status-dot ${scanning ? "streaming" : "idle"}`} />
          <div>
            <h2>{scanning ? "正在监听局域网" : "设备发现已停止"}</h2>
            <p>同时查找 AirPlay 电视 / 电脑和 DLNA 设备；设备在同一网络、且都开着投屏时才会出现。</p>
          </div>
        </div>
        <div className="discover-counts">
          <div>
            <strong>{mirrorable}</strong>
            <span>可镜像</span>
          </div>
          <div>
            <strong>{audioOnly}</strong>
            <span>仅音频</span>
          </div>
        </div>
        <button className="btn soft" onClick={onRescan} disabled={rescanning}>
          {rescanning ? "扫描中…" : "重新扫描"}
        </button>
      </section>

      {devices.length === 0 ? (
        <FirewallHelp
          title="还没有搜到设备"
          desc="设备搜不到，多数是这台电脑的防火墙挡住了设备的应答，或者两边其实不在同一个网络。放行一次防火墙通常就能解决。"
          steps={[
            "确认电脑和设备连的是同一个 Wi-Fi 或同一路由器（访客网络通常不允许设备互相访问）。",
            "设备端要开着投屏接收：Apple TV / Mac 打开「AirPlay 接收器」，电视或盒子打开「投屏 / DLNA / 多屏互动」。",
            "点上面的「以管理员身份添加放行规则」，完成后点「重新扫描」。",
            "急着用时可以在下面按 IP 手动添加；手填的设备没有 AirPlay 2 身份，当前只能投音频。",
          ]}
          onRescan={onRescan}
        />
      ) : (
        <section className="section">
          <header className="section-head">
            <div>
              <h2>可接收设备</h2>
              <p>{devices.length} 台 · 点一下即开始{streaming ? "（镜像进行中，先结束当前会话）" : ""}</p>
            </div>
          </header>

          <div className="device-grid">
            {devices.map((device) => (
              <article className="device-tile" key={device.id}>
                <span className={`device-icon ${device.type}`}>
                  <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
                    {device.type === "raop" ? (
                      <>
                        <path d="M9 18V5l12-2v13" />
                        <circle cx="6" cy="18" r="3" />
                        <circle cx="18" cy="16" r="3" />
                      </>
                    ) : (
                      <>
                        <rect x="2" y="3.5" width="20" height="13.5" rx="2" />
                        <path d="M8 21h8M12 17v4" />
                      </>
                    )}
                  </svg>
                </span>
                <div className="device-tile-main">
                  <strong>{shortName(device.name)}</strong>
                  {device.model && device.model !== device.name && <span>{device.model}</span>}
                  <span className="device-addr">
                    {device.host}:{device.port}
                  </span>
                </div>
                <div className="device-tile-foot">
                  <span className={`badge ${device.type === "airplay" ? "ok" : ""}`}>
                    {deviceTypeLabel(device.type)}
                  </span>
                  <button
                    className="btn soft sm"
                    onClick={() => onSelectDevice(device)}
                    disabled={streaming}
                  >
                    {device.type === "airplay" ? "开始镜像" : "投送声音"}
                  </button>
                </div>
              </article>
            ))}
          </div>
        </section>
      )}

      <section className="card manual">
        <header className="section-head tight">
          <div>
            <h2>手动添加</h2>
            <p>局域网内的 AirPlay 接收端；手填的设备没有 AirPlay 2 身份，当前只能投音频。</p>
          </div>
        </header>
        {addError && <div className="banner danger inline">{addError}</div>}
        <div className="manual-form">
          <label className="input-group">
            <span>IP 地址</span>
            <input
              className="input"
              placeholder="192.168.1.100"
              value={manualHost}
              onChange={(e) => setManualHost(e.target.value)}
            />
          </label>
          <label className="input-group narrow">
            <span>端口</span>
            <input
              className="input"
              type="number"
              value={manualPort}
              onChange={(e) => setManualPort(e.target.value)}
            />
          </label>
          <label className="input-group">
            <span>名称（可选）</span>
            <input
              className="input"
              placeholder="会议室电视"
              value={manualName}
              onChange={(e) => setManualName(e.target.value)}
            />
          </label>
          <button
            className="btn primary"
            onClick={handleAddManual}
            disabled={adding || !manualHost.trim()}
          >
            {adding ? "添加中…" : "添加设备"}
          </button>
        </div>
      </section>
    </div>
  );
}

function shortName(name: string): string {
  return name.replace(/\._airplay\._tcp\.local\.$/i, "").replace(/\._raop\._tcp\.local\.$/i, "");
}
