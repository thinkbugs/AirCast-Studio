import { useEffect, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { useAppStore } from "../stores/appStore";
import type {
  CaptureSource,
  DisplayMode,
  EncoderChoice,
  Resolution,
  VirtualDisplayStatus,
} from "../types";

interface EncoderStatus {
  ffmpeg: string;
  x264: boolean;
  nvenc: boolean;
  qsv: boolean;
  videotoolbox: boolean;
}

interface UpdateInfo {
  current: string;
  latest: string;
  hasUpdate: boolean;
  pageUrl: string;
  notes: string;
  installer: { name: string; size: number; downloadUrl: string } | null;
}

interface UpdateProgress {
  downloaded: number;
  total: number;
  done: boolean;
}

type Section = "capture" | "audio" | "extended" | "encoder" | "about";

const SECTIONS: { id: Section; label: string }[] = [
  { id: "capture", label: "投屏与协议" },
  { id: "audio", label: "音频" },
  { id: "extended", label: "扩展屏" },
  { id: "encoder", label: "编码能力" },
  { id: "about", label: "关于" },
];

const FPS_OPTIONS = [24, 30, 60];
const BITRATE_OPTIONS = [2_000_000, 4_000_000, 6_000_000, 8_000_000, 12_000_000];
const RESOLUTION_OPTIONS: { value: Resolution; label: string }[] = [
  { value: "native", label: "原生（跟随屏幕）" },
  { value: "1080p", label: "1080p" },
  { value: "720p", label: "720p" },
  { value: "480p", label: "480p" },
];

export default function Settings() {
  const { settings, settingsLoaded, settingsError, loadSettings, updateSettings } =
    useAppStore();
  const [section, setSection] = useState<Section>("capture");
  const [encoderStatus, setEncoderStatus] = useState<EncoderStatus | null>(null);
  const [encoderError, setEncoderError] = useState<string | null>(null);
  const [sources, setSources] = useState<CaptureSource[]>([]);
  const [sourcesError, setSourcesError] = useState<string | null>(null);
  const [vdd, setVdd] = useState<VirtualDisplayStatus | null>(null);
  const [vddModes, setVddModes] = useState<DisplayMode[]>([]);
  const [vddError, setVddError] = useState<string | null>(null);
  const [vddNotice, setVddNotice] = useState<string | null>(null);
  const [vddBusy, setVddBusy] = useState<string | null>(null);
  const [vddConfirm, setVddConfirm] = useState(false);
  const [vddConfirmUninstall, setVddConfirmUninstall] = useState(false);
  const [version, setVersion] = useState("");
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const isMac = /Mac/i.test(navigator.platform || navigator.userAgent);
  const [updateBusy, setUpdateBusy] = useState<string | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [progress, setProgress] = useState<UpdateProgress | null>(null);

  async function checkForUpdate() {
    setUpdateBusy("正在检查更新…");
    setUpdateError(null);
    try {
      setUpdate(await invoke<UpdateInfo>("check_update"));
    } catch (e) {
      setUpdate(null);
      setUpdateError(String(e));
    } finally {
      setUpdateBusy(null);
    }
  }

  /**
   * Download and run the installer the check advertised. Installing closes the
   * app on purpose: the files the installer replaces are the ones we hold open.
   */
  async function downloadUpdate() {
    if (!update?.installer) return;
    setUpdateBusy("正在下载安装包…");
    setUpdateError(null);
    setProgress({ downloaded: 0, total: update.installer.size, done: false });
    const channel = new Channel<UpdateProgress>();
    channel.onmessage = setProgress;
    try {
      const path = await invoke<string>("download_update", { channel });
      setProgress((current) => (current ? { ...current, done: true } : current));
      setUpdateBusy("正在启动安装程序…");
      await invoke("install_update", { path });
    } catch (e) {
      setProgress(null);
      setUpdateBusy(null);
      setUpdateError(String(e));
    }
  }

  async function refreshSources() {
    try {
      setSources(await invoke<CaptureSource[]>("list_capture_sources"));
      setSourcesError(null);
    } catch (e) {
      setSourcesError(String(e));
    }
  }

  /** The screen's own mode list; an unattached output has nothing to offer. */
  async function refreshVddModes(status: VirtualDisplayStatus) {
    if (!status.attached) {
      setVddModes([]);
      return;
    }
    try {
      setVddModes(await invoke<DisplayMode[]>("virtual_display_modes"));
    } catch {
      setVddModes([]);
    }
  }

  async function refreshVdd() {
    try {
      const next = await invoke<VirtualDisplayStatus>("virtual_display_status");
      setVdd(next);
      setVddError(null);
      await refreshVddModes(next);
    } catch (e) {
      setVddError(`检测扩展屏驱动失败：${e}`);
    }
  }

  useEffect(() => {
    loadSettings();
    invoke<EncoderStatus>("get_encoder_status")
      .then(setEncoderStatus)
      .catch((e) => setEncoderError(String(e)));
    invoke<string>("app_version")
      .then(setVersion)
      .catch(() => setVersion(""));
    void refreshSources();
    void refreshVdd();
  }, []);

  /**
   * Every driver operation is explicit: the command runs only from this
   * handler, and its one UAC prompt is raised inside the backend.
   */
  async function vddOperation(
    busyLabel: string,
    doneLabel: string,
    action: () => Promise<VirtualDisplayStatus>,
    pollForDisplay = false
  ) {
    setVddBusy(busyLabel);
    setVddError(null);
    setVddNotice(null);
    try {
      let next = await action();
      // The virtual output is attached asynchronously by the driver host.
      for (let i = 0; pollForDisplay && next.installed && !next.attached && i < 6; i++) {
        await new Promise((resolve) => setTimeout(resolve, 1500));
        next = await invoke<VirtualDisplayStatus>("virtual_display_status");
      }
      setVdd(next);
      setVddNotice(doneLabel);
      setVddConfirm(false);
      setVddConfirmUninstall(false);
      await refreshVddModes(next);
      await refreshSources();
    } catch (e) {
      setVddError(String(e));
    } finally {
      setVddBusy(null);
    }
  }

  function installVdd(packagePath: string | null) {
    return vddOperation(
      packagePath ? "正在安装本地驱动包…" : "正在下载并安装…",
      "扩展屏驱动已安装",
      () => invoke<VirtualDisplayStatus>("virtual_display_install", { package: packagePath }),
      true
    );
  }

  async function pickVddPackage() {
    try {
      const path = await invoke<string | null>("pick_virtual_display_package");
      if (path) await installVdd(path);
    } catch (e) {
      setVddError(String(e));
    }
  }

  function setVddEnabled(enabled: boolean) {
    return vddOperation(
      enabled ? "正在启用扩展屏…" : "正在停用扩展屏…",
      enabled ? "扩展屏已启用" : "扩展屏已停用",
      () => invoke<VirtualDisplayStatus>("virtual_display_set_enabled", { enabled }),
      enabled
    );
  }

  function uninstallVdd() {
    return vddOperation(
      "正在卸载扩展屏驱动…",
      "扩展屏驱动已卸载",
      () => invoke<VirtualDisplayStatus>("virtual_display_uninstall")
    );
  }

  /** Resize the extended screen; the backend refuses this mid-cast. */
  async function setVddResolution(value: string) {
    const [width, height] = value.split("x").map(Number);
    setVddBusy("正在调整扩展屏分辨率…");
    setVddError(null);
    setVddNotice(null);
    try {
      const next = await invoke<VirtualDisplayStatus>("virtual_display_set_resolution", {
        width,
        height,
      });
      setVdd(next);
      setVddNotice(`扩展屏已调整为 ${width}×${height}`);
      await refreshVddModes(next);
      await refreshSources();
    } catch (e) {
      setVddError(String(e));
      await refreshVdd();
    } finally {
      setVddBusy(null);
    }
  }

  // A saved source that is no longer attached still has to show up, or the
  // select would silently read "主屏" while the backend falls back.
  const savedSourceMissing =
    settings.source !== "primary" && !sources.some((s) => s.id === settings.source);

  const encoders: { value: EncoderChoice; label: string; available: boolean }[] = [
    {
      value: "auto",
      label: encoderStatus?.videotoolbox
        ? "自动（VideoToolbox 硬件编码）"
        : "自动（软件编码，延迟最低）",
      available: true,
    },
    { value: "x264", label: "x264（软件）", available: encoderStatus?.x264 ?? true },
    { value: "nvenc", label: "NVIDIA NVENC", available: encoderStatus?.nvenc ?? false },
    { value: "qsv", label: "Intel Quick Sync", available: encoderStatus?.qsv ?? false },
  ];

  const probeRows: { key: string; label: string; on: boolean; note: string }[] = [
    {
      key: "x264",
      label: "x264（软件编码）",
      on: encoderStatus?.x264 ?? false,
      note: encoderStatus?.videotoolbox
        ? "软件编码，兼容性最好。"
        : "所有机器都有；「自动」用的就是它。",
    },
    {
      key: "videotoolbox",
      label: "VideoToolbox（硬件编码）",
      on: encoderStatus?.videotoolbox ?? false,
      note: "macOS 硬件编码，占用 CPU 最低。",
    },
    {
      key: "nvenc",
      label: "NVIDIA NVENC",
      on: encoderStatus?.nvenc ?? false,
      note: "N 卡硬件编码，占用 CPU 最低。",
    },
    {
      key: "qsv",
      label: "Intel Quick Sync",
      on: encoderStatus?.qsv ?? false,
      note: "核显硬件编码，Intel 平台可用。",
    },
  ];

  return (
    <div className="settings-layout">
      <nav className="settings-nav">
        {SECTIONS.map((item) => (
          <button
            key={item.id}
            className={`settings-nav-item ${section === item.id ? "active" : ""}`}
            onClick={() => setSection(item.id)}
          >
            {item.label}
            {item.id === "extended" && vdd && (
              <span className={`dot-tone ${vddState(vdd).tone}`} />
            )}
          </button>
        ))}
      </nav>

      <div className="settings-body">
        {(settingsError || encoderError || sourcesError || vddError) && (
          <div className="banner danger">
            {settingsError ?? encoderError ?? sourcesError ?? vddError}
          </div>
        )}

        {section === "capture" && (
          <section className="card settings-card">
            <header className="card-head">
              <h2>投屏与协议</h2>
              <p>修改在下次连接时生效，并保存到磁盘，下次启动继续使用。</p>
            </header>

            <div className="field">
              <div className="field-main">
                <label htmlFor="source">投屏画面来源</label>
                <p className="field-hint">
                  {sources.length === 0
                    ? "没有枚举到可采集的显示器。虚拟扩展屏驱动装好但未启用时不会出现在这里，投屏会回退到主屏。"
                    : "只列出当前已连接的显示器。选扩展屏时，编码分辨率跟随那块屏。"}
                </p>
              </div>
              <div className="field-control">
                <div className="select">
                  <select
                    id="source"
                    disabled={!settingsLoaded}
                    value={settings.source}
                    onChange={(e) => updateSettings({ source: e.target.value })}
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

            <div className="field">
              <div className="field-main">
                <label htmlFor="resolution">编码分辨率</label>
                <p className="field-hint">「原生」沿用采集屏的尺寸；收窄后由编码器缩放。</p>
              </div>
              <div className="field-control">
                <div className="select">
                  <select
                    id="resolution"
                    disabled={!settingsLoaded}
                    value={settings.resolution}
                    onChange={(e) => updateSettings({ resolution: e.target.value as Resolution })}
                  >
                    {RESOLUTION_OPTIONS.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </div>

            <div className="field">
              <div className="field-main">
                <label htmlFor="fps">帧率</label>
                <p className="field-hint">演示文稿 24–30 fps 足够；动作画面用 60 fps。</p>
              </div>
              <div className="field-control">
                <div className="select">
                  <select
                    id="fps"
                    disabled={!settingsLoaded}
                    value={settings.fps}
                    onChange={(e) => updateSettings({ fps: Number(e.target.value) })}
                  >
                    {FPS_OPTIONS.map((fps) => (
                      <option key={fps} value={fps}>
                        {fps} fps
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </div>

            <div className="field">
              <div className="field-main">
                <label htmlFor="bitrate">码率上限</label>
                <p className="field-hint">无线环境建议 4–8 Mbps；有线千兆可以到 12 Mbps。</p>
              </div>
              <div className="field-control">
                <div className="select">
                  <select
                    id="bitrate"
                    disabled={!settingsLoaded}
                    value={settings.bitrate}
                    onChange={(e) => updateSettings({ bitrate: Number(e.target.value) })}
                  >
                    {BITRATE_OPTIONS.map((bps) => (
                      <option key={bps} value={bps}>
                        {bps / 1_000_000} Mbps
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </div>

            <div className="field">
              <div className="field-main">
                <label htmlFor="encoder">编码器</label>
                <p className="field-hint">
                  探测没能打开的编码器会标成「不可用」并禁止选择；「自动」优先使用可用的硬件编码，否则回退软件编码。
                </p>
              </div>
              <div className="field-control">
                <div className="select">
                  <select
                    id="encoder"
                    disabled={!settingsLoaded}
                    value={settings.encoder}
                    onChange={(e) => updateSettings({ encoder: e.target.value as EncoderChoice })}
                  >
                    {encoders.map((option) => (
                      <option
                        key={option.value}
                        value={option.value}
                        disabled={!!encoderStatus && !option.available}
                      >
                        {option.available || !encoderStatus ? option.label : `${option.label} — 不可用`}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </div>
          </section>
        )}

        {section === "audio" && (
          <section className="card settings-card">
            <header className="card-head">
              <h2>音频</h2>
              <p>系统声音由 WASAPI 回环采集，不依赖播放器自己的输出设置。</p>
            </header>

            <div className="field">
              <div className="field-main">
                <label htmlFor="audio">投送系统声音</label>
                <p className="field-hint">
                  RAOP 通道以 L16 44.1 kHz 立体声发送，镜像通道以 AAC-LC 发送。
                </p>
              </div>
              <div className="field-control">
                <label className="switch">
                  <input
                    id="audio"
                    type="checkbox"
                    disabled={!settingsLoaded}
                    checked={settings.audio}
                    onChange={(e) => updateSettings({ audio: e.target.checked })}
                  />
                  <span className="switch-track" />
                </label>
              </div>
            </div>
          </section>
        )}

        {section === "extended" && (
          <section className="card settings-card">
            <header className="card-head">
              <div className="card-head-row">
                <h2>扩展屏</h2>
                {vdd && (
                  <span
                    className={`badge ${vddState(vdd).tone === "ok" ? "ok" : vddState(vdd).tone === "warn" ? "warn" : "off"}`}
                  >
                    {vddState(vdd).label}
                  </span>
                )}
              </div>
              <p>
                「扩展屏投屏」把桌面延伸到一块虚拟显示器，再把这块屏投出去，主屏可以继续操作。
                {vdd?.installDir === ""
                  ? "macOS 版启用时直接由系统 CoreGraphics 创建一块虚拟显示器，不需要安装驱动；停用即移除。"
                  : "驱动只有在你确认后才会安装；安装会弹出一次管理员授权，之后可以随时停用或卸载。"}
              </p>
            </header>

            {vddNotice && <p className="notice">{vddNotice}</p>}

            {!vdd ? (
              <p className="field-hint">正在检测扩展屏驱动…</p>
            ) : vdd.deviceStatus === "unsupported" ? (
              <p className="field-hint">
                扩展屏（虚拟显示器驱动）仅支持 Windows。macOS 版直接投系统里已连接的显示器，不需要这一项。
              </p>
            ) : !vdd.installed ? (
              vddConfirm ? (
                <div className="callout">
                  <p>
                    将安装 Virtual Display Driver {vdd.driverVersion}：从 GitHub 官方发布下载驱动包，
                    校验 SHA-256 后复制到 {vdd.installDir}，并创建一块虚拟显示器。
                  </p>
                  <p>
                    安装期间会弹出一次管理员授权；签名无效的驱动包会被拒绝。安装完成后可以随时停用或卸载。
                  </p>
                  <div className="actions">
                    <button className="btn primary" disabled={!!vddBusy} onClick={() => void installVdd(null)}>
                      {vddBusy ?? "确认安装"}
                    </button>
                    <button className="btn soft" disabled={!!vddBusy} onClick={() => void pickVddPackage()}>
                      选择本地驱动包…
                    </button>
                    <button className="btn ghost" disabled={!!vddBusy} onClick={() => setVddConfirm(false)}>
                      取消
                    </button>
                  </div>
                </div>
              ) : (
                <div className="actions">
                  <button className="btn primary" onClick={() => setVddConfirm(true)}>
                    安装扩展屏驱动…
                  </button>
                  <button className="btn soft" onClick={() => void pickVddPackage()}>
                    使用本地驱动包…
                  </button>
                  <button className="btn ghost" onClick={() => void refreshVdd()}>
                    重新检测
                  </button>
                </div>
              )
            ) : (
              <>
                <div className="status-grid">
                  <div>
                    <span>驱动</span>
                    <strong>
                      {vdd.driverVersion
                        ? `已安装 v${vdd.driverVersion}`
                        : "内置（CoreGraphics 虚拟显示器）"}
                    </strong>
                  </div>
                  <div>
                    <span>设备状态</span>
                    <strong>
                      {vdd.enabled
                        ? "正常运行"
                        : `未运行 · ${vdd.deviceStatus}${vdd.problemCode ? ` (${vdd.problemCode})` : ""}`}
                    </strong>
                  </div>
                  <div>
                    <span>显示输出</span>
                    <strong>
                      {vdd.display
                        ? `${vdd.display.label} · ${vdd.display.width}×${vdd.display.height}`
                        : "还没有接入桌面"}
                    </strong>
                  </div>
                </div>

                {vdd.display && (
                  <div className="field">
                    <div className="field-main">
                      <label htmlFor="vdd-resolution">扩展屏分辨率</label>
                      <p className="field-hint">
                        只列出虚拟显卡驱动自己支持的分辨率。投屏建议 1920×1080：越大越吃编码和带宽；
                        正在投屏时需要先停止，才能改这块屏的分辨率。
                      </p>
                    </div>
                    <div className="field-control">
                      <div className="select">
                        <select
                          id="vdd-resolution"
                          value={`${vdd.display.width}x${vdd.display.height}`}
                          disabled={!!vddBusy}
                          onChange={(e) => void setVddResolution(e.target.value)}
                        >
                          {vddResolutionItems(vdd.display, vddModes).map((item) => (
                            <option key={item.value} value={item.value}>
                              {item.label}
                            </option>
                          ))}
                        </select>
                      </div>
                    </div>
                  </div>
                )}

                {vdd.needsRestart && (
                  <div className="banner warn inline">
                    Windows 要求重启后扩展屏才会出现；重启后回到本页即可看到显示输出。
                  </div>
                )}

                <div className="actions">
                  <button
                    className={vdd.enabled ? "btn soft" : "btn primary"}
                    disabled={!!vddBusy || vdd.needsRestart}
                    onClick={() => void setVddEnabled(!vdd.enabled)}
                  >
                    {vddBusy ?? (vdd.enabled ? "停用扩展屏" : "启用扩展屏")}
                  </button>
                  <button className="btn soft" disabled={!!vddBusy} onClick={() => void refreshVdd()}>
                    重新检测
                  </button>
                  {!vddConfirmUninstall && !!vdd.installDir && (
                    <button
                      className="btn ghost danger-text"
                      disabled={!!vddBusy}
                      onClick={() => setVddConfirmUninstall(true)}
                    >
                      卸载驱动…
                    </button>
                  )}
                </div>

                {vdd.enabled && !vdd.attached && !vdd.needsRestart && (
                  <p className="field-hint">
                    设备已经启用，但桌面还没有挂上这块屏。驱动通常几秒内完成接入；若一直不出现，重启系统后再试。
                  </p>
                )}
                {vdd.enabled && vdd.attached && (
                  <p className="field-hint">
                    投屏时在「投屏」页选择 {vdd.display?.label}，画面就会来自这块扩展屏。
                  </p>
                )}

                {vddConfirmUninstall && (
                  <div className="callout danger">
                    <p>
                      卸载会移除扩展屏设备与驱动包，配置文件保留在 {vdd.installDir}。
                      正在使用它的投屏会立即结束。
                    </p>
                    <div className="actions">
                      <button className="btn danger" disabled={!!vddBusy} onClick={() => void uninstallVdd()}>
                        确认卸载
                      </button>
                      <button className="btn ghost" disabled={!!vddBusy} onClick={() => setVddConfirmUninstall(false)}>
                        取消
                      </button>
                    </div>
                  </div>
                )}
              </>
            )}
          </section>
        )}

        {section === "encoder" && (
          <section className="card settings-card">
            <header className="card-head">
              <h2>本机编码能力</h2>
              <p>向本机的 ffmpeg 问过一次的真实结果；「编码器」下拉框按它来禁用选项。</p>
            </header>
            <div className="probe-row">
              <span className="probe-name">ffmpeg</span>
              <span className="probe-value" title={encoderStatus?.ffmpeg ?? ""}>
                {encoderStatus ? shortPath(encoderStatus.ffmpeg) : "探测中…"}
              </span>
            </div>
            {probeRows.map((row) => (
              <div className="probe-row" key={row.key}>
                <span className="probe-name">{row.label}</span>
                <span className={`badge ${encoderStatus ? (row.on ? "ok" : "off") : ""}`}>
                  {encoderStatus ? (row.on ? "可用" : "缺失") : "未知"}
                </span>
                <span className="probe-note">{row.note}</span>
              </div>
            ))}
            {encoderError && <p className="field-hint warn">探测失败：{encoderError}</p>}
          </section>
        )}

        {section === "about" && (
          <section className="card settings-card">
            <header className="card-head">
              <h2>关于 AirCast Studio</h2>
              <p>面向 Windows 的 AirPlay 2 投屏工具：镜像、扩展屏、批注与媒体投放。</p>
            </header>
            <div className="about-rows">
              <div>
                <span>版本</span>
                <strong>{version ? `v${version}` : "读取中…"}</strong>
              </div>
              <div>
                <span>内核</span>
                <strong>Tauri 2 · React · Rust</strong>
              </div>
              <div>
                <span>协议</span>
                <strong>AirPlay 2（镜像 / 音频）· DLNA / UPnP</strong>
              </div>
              <div>
                <span>本地文件投屏</span>
                <strong>电视直接从这台电脑播放，不需要先上传</strong>
              </div>
            </div>

            <div className="update-box">
              <header className="update-head">
                <div>
                  <h3>更新</h3>
                  <p>检查 AirCast Studio 的发布页，有新版本时在这里下载安装。</p>
                </div>
                {update && (
                  <span className={`badge ${update.hasUpdate ? "warn" : "ok"}`}>
                    {update.hasUpdate ? `可更新到 v${update.latest}` : "已是最新版本"}
                  </span>
                )}
              </header>

              {update?.hasUpdate && update.installer && (
                <div className="update-line">
                  <span>当前版本</span>
                  <strong>v{update.current}</strong>
                </div>
              )}
              {update?.hasUpdate && update.notes && (
                <pre className="update-notes">{update.notes}</pre>
              )}
              {update?.hasUpdate && !update.installer && (
                <p className="field-hint">
                  {isMac
                    ? "请到发布页下载 macOS 版 DMG，挂载后把 AirCast Studio 拖进「应用程序」完成更新。"
                    : "这个版本还没有 Windows 安装包，请到发布页获取。"}
                </p>
              )}

              {progress && !progress.done && (
                <div className="update-progress">
                  <span style={{ width: downloadPercent(progress) }} />
                </div>
              )}

              <div className="update-actions">
                {update?.hasUpdate && update.installer ? (
                  <button
                    className="btn primary"
                    onClick={() => void downloadUpdate()}
                    disabled={progress !== null}
                  >
                    {progress
                      ? `下载中 ${Math.round((progress.downloaded / 1024 / 1024) * 10) / 10} MB`
                      : `下载并安装 v${update.latest}`}
                  </button>
                ) : update?.hasUpdate ? (
                  <button
                    className="btn primary"
                    onClick={() => void invoke("open_releases")}
                  >
                    打开发布页下载
                  </button>
                ) : (
                  <button
                    className="btn primary"
                    onClick={() => void checkForUpdate()}
                    disabled={updateBusy !== null}
                  >
                    {updateBusy ? "检查中…" : "检查更新"}
                  </button>
                )}
                <button
                  className="btn soft"
                  onClick={() => void checkForUpdate()}
                  disabled={updateBusy !== null || progress !== null}
                >
                  重新检查
                </button>
                <button
                  className="btn ghost sm"
                  onClick={() => void invoke("open_releases")}
                >
                  查看发布页
                </button>
              </div>

              {progress && (
                <p className="field-hint">
                  {progress.done
                    ? "下载完成，正在启动安装程序，本程序会退出。"
                    : progress.total > 0
                      ? `安装包 ${downloadMegabytes(progress.downloaded)} / ${downloadMegabytes(progress.total)}`
                      : `安装包 ${downloadMegabytes(progress.downloaded)}`}
                </p>
              )}
              {updateError && <p className="field-hint warn">检查更新失败：{updateError}</p>}
            </div>
          </section>
        )}
      </div>
    </div>
  );
}

/// Just the last two segments of a path: the full string belongs in the tooltip.
function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join("/")}` : path;
}

/** Width of the download bar; a server without Content-Length leaves it at 0. */
function downloadPercent(progress: UpdateProgress): string {
  if (progress.total <= 0) return "0%";
  return `${Math.min(100, (progress.downloaded / progress.total) * 100).toFixed(1)}%`;
}

function downloadMegabytes(bytes: number): string {
  return `${Math.round((bytes / 1024 / 1024) * 10) / 10} MB`;
}

/// One line for the section badge. "Enabled" alone is not enough: a driver that
/// is running but has not attached an output cannot be cast to yet.
function vddState(vdd: VirtualDisplayStatus): {
  label: string;
  tone: "ok" | "warn" | "off";
} {
  if (vdd.deviceStatus === "unsupported") return { label: "不支持", tone: "off" };
  if (!vdd.installed) return { label: "未安装", tone: "off" };
  if (vdd.needsRestart) return { label: "需要重启", tone: "warn" };
  if (!vdd.enabled) return { label: "已停用", tone: "warn" };
  if (!vdd.attached) return { label: "已启用 · 等待显示", tone: "warn" };
  return { label: "已启用", tone: "ok" };
}

/// The driver lists a mode per refresh rate; the picker asks for a size, so
/// collapse to the mode nearest 60 fps of each — what casting actually wants.
/// The current size is always offered, or the select would render empty when the
/// screen is in a mode the driver stopped advertising.
function vddResolutionItems(
  display: CaptureSource,
  modes: DisplayMode[]
): { value: string; label: string }[] {
  const current = `${display.width}x${display.height}`;
  const rank = (hz: number) => (hz ? Math.abs(hz - 60) : Number.MAX_SAFE_INTEGER);
  const bySize = new Map<string, DisplayMode>();
  for (const mode of modes) {
    const key = `${mode.width}x${mode.height}`;
    const best = bySize.get(key);
    if (!best || rank(mode.refreshHz) < rank(best.refreshHz)) bySize.set(key, mode);
  }
  const items = [...bySize.entries()].map(([value, mode]) => ({
    value,
    label: mode.refreshHz ? `${mode.width}×${mode.height} · ${mode.refreshHz} fps` : `${mode.width}×${mode.height}`,
  }));
  if (!bySize.has(current)) {
    items.unshift({ value: current, label: `${display.width}×${display.height}（当前）` });
  }
  return items;
}
