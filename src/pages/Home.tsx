import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import FirewallHelp from "../components/FirewallHelp";
import { useAppStore } from "../stores/appStore";
import type {
  AnnotationState,
  AppState,
  CaptureSource,
  Device,
  StreamSettings,
  StreamStats,
} from "../types";
import { deviceTypeLabel } from "../labels";

interface HomeProps {
  devices: Device[];
  state: AppState;
  scanning: boolean;
  selectedDevice: Device | null;
  stats: StreamStats | null;
  annotation: AnnotationState;
  onSelectDevice: (device: Device) => void;
  onRescan: () => void;
  onDisconnect: () => void;
  onToggleAnnotation: () => void;
  onToggleAnnotationLock: () => void;
  onOpenSettings: () => void;
  onOpenDevices: () => void;
}

export default function Home({
  devices,
  state,
  scanning,
  selectedDevice,
  stats,
  annotation,
  onSelectDevice,
  onRescan,
  onDisconnect,
  onToggleAnnotation,
  onToggleAnnotationLock,
  onOpenSettings,
  onOpenDevices,
}: HomeProps) {
  const { settings, settingsLoaded, loadSettings, updateSettings } = useAppStore();
  const [sources, setSources] = useState<CaptureSource[]>([]);
  const [sourcesError, setSourcesError] = useState<string | null>(null);

  useEffect(() => {
    if (!settingsLoaded) void loadSettings();
    invoke<CaptureSource[]>("list_capture_sources")
      .then((list) => {
        setSources(list);
        setSourcesError(null);
      })
      .catch((e) => setSourcesError(String(e)));
  }, [settingsLoaded]);

  const streaming = state === "streaming" && selectedDevice !== null;
  const audioOnly = stats?.audioOnly ?? selectedDevice?.type === "raop";

  // A saved virtual display disappears from the list when its driver is
  // disabled; keep it visible so the fallback to the primary screen is explicit.
  const savedSourceMissing =
    settings.source !== "primary" && !sources.some((s) => s.id === settings.source);
  const virtualDisplayAttached = sources.some((s) => s.virtualDisplay);
  const selectedSource = sources.find((s) => s.id === settings.source);
  const sourceName =
    settings.source === "primary" ? "主显示器" : (selectedSource?.label ?? "已保存的显示器");
  const sourceSize =
    settings.source === "primary"
      ? `${sources.find((s) => s.primary)?.width ?? "—"}×${sources.find((s) => s.primary)?.height ?? "—"}`
      : selectedSource
        ? `${selectedSource.width}×${selectedSource.height}`
        : "未连接";

  return (
    <div className="stack">
      {streaming && selectedDevice ? (
        <SessionCard
          device={selectedDevice}
          stats={stats}
          audioOnly={audioOnly}
          sourceName={sourceName}
          annotation={annotation}
          onDisconnect={onDisconnect}
          onToggleAnnotation={onToggleAnnotation}
          onToggleAnnotationLock={onToggleAnnotationLock}
        />
      ) : (
        <ReadyCard
          sourceName={sourceName}
          sourceSize={sourceSize}
          settingsLoaded={settingsLoaded}
          settings={settings}
          sources={sources}
          savedSourceMissing={savedSourceMissing}
          virtualDisplayAttached={virtualDisplayAttached}
          sourcesError={sourcesError}
          deviceCount={devices.length}
          scanning={scanning}
          onChangeSource={(source) => updateSettings({ source })}
          onOpenSettings={onOpenSettings}
          onOpenDevices={onOpenDevices}
        />
      )}

      <section className="section">
        <header className="section-head">
          <div>
            <h2>附近设备</h2>
            <p>
              {scanning ? "正在查找局域网设备" : "设备发现已停止"}
              {devices.length > 0 && ` · ${devices.length} 台可接收`}
            </p>
          </div>
          <button className="btn ghost sm" onClick={onOpenDevices}>
            全部设备
          </button>
        </header>

        {devices.length === 0 ? (
          <FirewallHelp
            title="还没有搜到接收端"
            desc="设备搜不到，多数是这台电脑的防火墙挡住了设备的应答，或者两边其实不在同一个网络。放行一次防火墙通常就能解决。"
            steps={[
              "确认电脑和设备连的是同一个 Wi-Fi 或同一路由器（访客网络通常不允许设备互相访问）。",
              "设备端要开着投屏接收：Apple TV / Mac 打开「AirPlay 接收器」，电视或盒子打开「投屏 / DLNA / 多屏互动」。",
              "点上面的「以管理员身份添加放行规则」，完成后点「重新扫描」。",
              "急着用可以到「设备」页按 IP 手动添加；手填的设备没有 AirPlay 2 身份，当前只能投音频。",
            ]}
            onRescan={onRescan}
          />
        ) : (
          <div className="device-grid">
            {devices.map((device) => (
              <button
                key={device.id}
                className="device-card"
                onClick={() => onSelectDevice(device)}
                disabled={streaming}
                title={streaming ? "先结束当前会话，再切换设备" : `投屏到 ${device.name}`}
              >
                <span className="device-icon">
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
                <span className="device-main">
                  <strong>{shortName(device.name)}</strong>
                  <span>
                    {device.host}:{device.port} · {deviceTypeLabel(device.type)}
                  </span>
                </span>
                <span className="device-go">
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8">
                    <path d="M5 12h14M12 5l7 7-7 7" />
                  </svg>
                </span>
              </button>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}

function ReadyCard(props: {
  sourceName: string;
  sourceSize: string;
  settingsLoaded: boolean;
  settings: StreamSettings;
  sources: CaptureSource[];
  savedSourceMissing: boolean;
  virtualDisplayAttached: boolean;
  sourcesError: string | null;
  deviceCount: number;
  scanning: boolean;
  onChangeSource: (source: string) => void;
  onOpenSettings: () => void;
  onOpenDevices: () => void;
}) {
  const {
    sourceName,
    sourceSize,
    settingsLoaded,
    settings,
    sources,
    savedSourceMissing,
    virtualDisplayAttached,
    sourcesError,
    deviceCount,
    scanning,
    onChangeSource,
    onOpenSettings,
    onOpenDevices,
  } = props;

  return (
    <section className="hero">
      <div className="hero-visual">
        <div className="hero-screen">
          <span className="hero-screen-tag">采集源</span>
          <strong>{sourceName}</strong>
          <span className="hero-screen-size">{sourceSize}</span>
          <span className="hero-screen-wave" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
        </div>
        <div className="hero-link" aria-hidden="true">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
            <path d="M5 12a7 7 0 0 1 14 0" />
            <path d="M8.5 15a3.5 3.5 0 0 1 7 0" />
            <circle cx="12" cy="18.5" r="0.9" fill="currentColor" />
          </svg>
        </div>
        <div className="hero-target">
          <span className="hero-screen-tag">接收端</span>
          <strong>{deviceCount > 0 ? `${deviceCount} 台可选` : scanning ? "搜索中…" : "未发现"}</strong>
          <span className="hero-screen-size">{deviceCount > 0 ? "在下方挑选" : "检查局域网或防火墙"}</span>
        </div>
      </div>

      <div className="hero-copy">
        <h2>{deviceCount > 0 ? "挑一台设备，开始镜像" : "等待接收端出现"}</h2>
        <p>
          画面与系统声音经 AirPlay 2 发送；在扩展屏上作画时，批注会跟着画面一起到达接收端。
        </p>

        <div className="field compact">
          <div className="field-main">
            <label htmlFor="source">投屏画面来源</label>
            <p className="field-hint">
              {settings.source === "primary"
                ? "跟随 Windows 主显示器"
                : savedSourceMissing
                  ? "这块显示器当前没有连接，投屏会回退到主屏"
                  : "编码分辨率跟随这块屏幕"}
              {!virtualDisplayAttached && !sourcesError && (
                <>
                  {" · "}
                  <button className="link" onClick={onOpenSettings}>
                    安装虚拟扩展屏
                  </button>
                </>
              )}
            </p>
          </div>
          <div className="field-control">
            <div className="select">
              <select
                aria-label="投屏画面来源"
                value={settings.source}
                disabled={!settingsLoaded}
                onChange={(e) => onChangeSource(e.target.value)}
              >
                <option value="primary">主屏（默认）</option>
                {sources.map((source) => (
                  <option key={source.id} value={source.id}>
                    {source.primary
                      ? `${source.label} — 主屏 ${source.width}×${source.height}`
                      : `${source.label} — ${source.virtualDisplay ? "虚拟扩展屏" : "扩展屏"} ${source.width}×${source.height}`}
                  </option>
                ))}
                {savedSourceMissing && (
                  <option value={settings.source}>已保存的显示器（当前未连接）</option>
                )}
              </select>
            </div>
          </div>
        </div>

        {sourcesError && <p className="field-hint warn">显示器枚举失败：{sourcesError}</p>}

        <div className="hero-chips">
          <span className="chip">AirPlay 2</span>
          <span className="chip">H.264 · AAC</span>
          <span className="chip">批注随画面下行</span>
        </div>

        {deviceCount === 0 && (
          <button className="btn soft" onClick={onOpenDevices}>
            手动添加设备
          </button>
        )}
      </div>
    </section>
  );
}

function SessionCard(props: {
  device: Device;
  stats: StreamStats | null;
  audioOnly: boolean;
  sourceName: string;
  annotation: AnnotationState;
  onDisconnect: () => void;
  onToggleAnnotation: () => void;
  onToggleAnnotationLock: () => void;
}) {
  const { device, stats, audioOnly, sourceName, annotation } = props;

  return (
    <section className="session">
      <header className="session-head">
        <span className="live-dot" />
        <h2>{audioOnly ? "正在投送声音" : "正在镜像"}</h2>
        <span className="session-target">{shortName(device.name)}</span>
        <span className="session-host">
          {device.host}:{device.port}
        </span>
        <span className="session-timer">{formatDuration(stats?.duration ?? 0)}</span>
      </header>

      {stats?.captureBlank && !audioOnly && (
        <div className="banner warn inline">
          采集源「{sourceName}」当前返回全黑画面：显示器已连接，但桌面内容没有画到它上面（常见于未启用的虚拟扩展屏）。
        </div>
      )}

      <div className="session-body">
        <div className="session-visual">
          <span className="hero-screen-tag">采集源</span>
          <strong>{sourceName}</strong>
          <span className="hero-screen-size">{stats?.resolution ?? "—"}</span>
          <span className="session-flow">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
              <path d="M4 12h13M13 7l5 5-5 5" />
            </svg>
            {audioOnly ? "AirPlay 2 · 仅音频" : `AirPlay 2 · ${stats?.codec ?? "H.264"}`}
          </span>
        </div>

        <div className="metric-grid">
          {!audioOnly && (
            <>
              <Metric label="帧率" value={stats ? stats.fps.toFixed(1) : "—"} unit="fps" />
              <Metric label="延迟" value={stats ? stats.latency.toFixed(0) : "—"} unit="ms" />
            </>
          )}
          <Metric label="码率" value={stats ? stats.bitrate.toFixed(1) : "—"} unit="Mbps" />
          <Metric label="已发送" value={stats ? (stats.bytesSent / 1_000_000).toFixed(1) : "—"} unit="MB" />
          {!audioOnly && (
            <Metric label="已采集帧" value={stats ? stats.framesCaptured.toLocaleString() : "—"} />
          )}
          <Metric
            label={audioOnly ? "音频帧" : "丢帧"}
            value={stats ? (audioOnly ? stats.audioFramesSent : stats.framesDropped).toLocaleString() : "—"}
          />
        </div>
      </div>

      <footer className="session-actions">
        <button className={`btn soft ${annotation.open ? "active" : ""}`} onClick={props.onToggleAnnotation}>
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
            <path d="M12 19l7-7 3 3-7 7-3-3z" />
            <path d="M18 13l-1.5-7.5L2 2l3.5 14.5L13 18l5-5z" />
          </svg>
          {annotation.open ? "关闭批注层" : "屏幕批注"}
        </button>
        {annotation.open && (
          <button className="btn soft" onClick={props.onToggleAnnotationLock}>
            {annotation.passthrough ? "恢复绘制" : "锁定鼠标"}
          </button>
        )}
        <span className="grow" />
        <button className="btn danger" onClick={props.onDisconnect}>
          结束投屏
        </button>
      </footer>
    </section>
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

function shortName(name: string): string {
  return name.replace(/\._airplay\._tcp\.local\.$/i, "").replace(/\._raop\._tcp\.local\.$/i, "");
}

function formatDuration(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  const pad = (n: number) => n.toString().padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}
