import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import Sidebar, { type Page } from "./components/Sidebar";
import TitleBar from "./components/TitleBar";
import StatusBar from "./components/StatusBar";
import PairingDialog from "./components/PairingDialog";
import Home from "./pages/Home";
import Media from "./pages/Media";
import Receiver from "./pages/Receiver";
import Files from "./pages/Files";
import Devices from "./pages/Devices";
import Settings from "./pages/Settings";
import type {
  AnnotationState,
  BrowserStatus,
  Device,
  StreamStats,
  AppState,
  ReceiverStatus,
} from "./types";

interface AnnotationStateInfo {
  open: boolean;
  passthrough: boolean;
}

const PAGE_META: Record<Page, { title: string; subtitle: string }> = {
  cast: { title: "投屏", subtitle: "把这块屏幕与它的声音，送到场内的任何一块屏上" },
  receiver: { title: "接收", subtitle: "让本机像一块屏幕一样，接住别人的投屏" },
  media: { title: "媒体", subtitle: "本机供流，电视自己拉取并按自己的时钟播放" },
  files: { title: "文件", subtitle: "手机扫码就能把文件传到这台机器" },
  devices: { title: "设备", subtitle: "局域网里可以接收投屏的设备" },
  settings: { title: "设置", subtitle: "采集源、编码与虚拟扩展屏" },
};

export default function App() {
  const [state, setState] = useState<AppState>("idle");
  const [devices, setDevices] = useState<Device[]>([]);
  const [selectedDevice, setSelectedDevice] = useState<Device | null>(null);
  const [streamStats, setStreamStats] = useState<StreamStats | null>(null);
  const [scanning, setScanning] = useState(false);
  /** A rescan is a short stop/start; `scanning` describes the always-on listener. */
  const [rescanning, setRescanning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [page, setPage] = useState<Page>("cast");
  const [annotation, setAnnotation] = useState<AnnotationStateInfo>({
    open: false,
    passthrough: false,
  });
  /// The device whose receiver asked for a code; non-null opens the dialog.
  const [pairingDevice, setPairingDevice] = useState<Device | null>(null);

  useEffect(() => {
    invoke("start_discovery")
      .then(() => setScanning(true))
      .catch((e) => setError(`设备发现失败：${e}`));
    return () => {
      invoke("stop_discovery").catch(() => undefined);
    };
  }, []);

  // The overlay is a desktop window of its own: its toolbar can lock the pointer
  // and the window can be closed outside this one. While it is open the shell
  // reads the truth from the backend instead of trusting its last click.
  useEffect(() => {
    let cancelled = false;
    const tick = async () => {
      try {
        const next = await invoke<AnnotationState>("get_annotation_state");
        if (!cancelled) setAnnotation(next);
      } catch {
        // One failed read; the next tick retries.
      }
    };
    void tick();
    if (!annotation.open) {
      return () => {
        cancelled = true;
      };
    }
    const id = setInterval(tick, 1500);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [annotation.open]);

  useEffect(() => {
    if (!scanning) return;
    let cancelled = false;
    const tick = async () => {
      try {
        const result = await invoke<Device[]>("get_devices");
        if (!cancelled) setDevices(result);
      } catch {
        // A transient read failure just means the next tick retries.
      }
    };
    tick();
    const id = setInterval(tick, 2000);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [scanning]);

  // Stats only matter while a session is live; the backend reports the end of
  // the session through `running`, which stops the loop and surfaces any error.
  useEffect(() => {
    if (state !== "streaming") return;
    let cancelled = false;
    const tick = async () => {
      try {
        const stats = await invoke<StreamStats>("get_stream_stats");
        if (cancelled) return;
        setStreamStats(stats);
        if (!stats.running) {
          setState("error");
          const failure = stats.error ?? "投屏会话已结束。";
          // The backend marks a refusal that a code can fix. Everything after
          // the marker is the sentence to show; the dialog is the action.
          const marker = failure.indexOf("NEEDS_PAIRING");
          if (marker >= 0) {
            // The outer context ("AirPlay 2 handshake with …") comes before
            // the marker; the sentence to show comes after it.
            const detail = failure.slice(marker + "NEEDS_PAIRING".length).trim();
            setError(detail || null);
            if (selectedDevice) setPairingDevice(selectedDevice);
          } else {
            setError(failure);
          }
        }
      } catch {
        // Ignore one failed read; the next tick retries.
      }
    };
    tick();
    const id = setInterval(tick, 1000);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [state, selectedDevice]);

  async function rescan() {
    setRescanning(true);
    setScanning(false);
    await invoke("stop_discovery").catch(() => undefined);
    await invoke("start_discovery").catch(() => undefined);
    setScanning(true);
    setRescanning(false);
  }

  async function connectToDevice(device: Device) {
    try {
      setError(null);
      setPage("cast");
      await invoke("stream_start", { deviceId: device.id });
      setSelectedDevice(device);
      setState("streaming");
    } catch (e) {
      setError(`连接失败：${e}`);
      setState("error");
    }
  }

  async function pairingFinished() {
    const device = pairingDevice;
    setPairingDevice(null);
    setError(null);
    if (device) await connectToDevice(device);
  }

  async function disconnect() {
    try {
      await invoke("stream_stop");
      setState("idle");
      setSelectedDevice(null);
      setStreamStats(null);
    } catch (e) {
      setError(`断开连接失败：${e}`);
    }
  }

  async function toggleAnnotation() {
    try {
      const next = annotation.open
        ? await invoke<AnnotationState>("stop_annotation")
        : await invoke<AnnotationState>("start_annotation");
      setAnnotation(next);
    } catch (e) {
      setError(`启动批注失败：${e}`);
    }
  }

  async function toggleAnnotationLock() {
    try {
      const next = await invoke<AnnotationState>("set_annotation_passthrough", {
        enabled: !annotation.passthrough,
      });
      setAnnotation(next);
    } catch (e) {
      setError(`切换鼠标穿透失败：${e}`);
    }
  }

  // The stage belongs to the app, not to the receiving page: a cast must take
  // its screen even when the operator is looking at another page. Both mirror
  // channels count as a cast — whichever one is live is the one to fill the wall.
  useEffect(() => {
    let dismissed = false;
    let wasOpen = false;
    let cancelled = false;
    const tick = async () => {
      try {
        const [receiver, browser] = await Promise.all([
          invoke<ReceiverStatus | null>("receiver_status"),
          invoke<BrowserStatus | null>("browser_status"),
        ]);
        if (cancelled) return;
        if (!receiver?.mirroring && !browser?.connected) {
          dismissed = false;
          wasOpen = false;
          return;
        }
        const open = await invoke<boolean>("receiver_stage_state");
        if (cancelled) return;
        if (wasOpen && !open) dismissed = true;
        wasOpen = open;
        if (!open && !dismissed) {
          await invoke("receiver_stage_open", { monitor: null });
          wasOpen = true;
        }
      } catch {
        // The next tick retries.
      }
    };
    void tick();
    const id = setInterval(() => void tick(), 2000);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, []);

  const meta = PAGE_META[page];

  return (
    <div className="shell">
      <Sidebar
        page={page}
        onNavigate={setPage}
        devices={devices}
        state={state}
        scanning={scanning}
      />

      <div className="workspace">
        <TitleBar title={meta.title} subtitle={meta.subtitle}>
          {page === "cast" && state === "streaming" && (
            <span className="titlebar-live">
              <span className="live-dot" />
              正在镜像
            </span>
          )}
          {(page === "cast" || page === "devices") && (
            <button className="btn ghost sm" onClick={() => void rescan()} disabled={rescanning}>
              {rescanning ? "扫描中…" : "重新扫描"}
            </button>
          )}
        </TitleBar>

        <main className="page">
          {error && (
            <div className="banner danger">
              <span>{error}</span>
              <button className="banner-close" onClick={() => setError(null)} aria-label="关闭提示">
                ×
              </button>
            </div>
          )}

          {page === "cast" && (
            <Home
              devices={devices}
              state={state}
              scanning={scanning}
              selectedDevice={selectedDevice}
              stats={streamStats}
              annotation={annotation}
              onSelectDevice={connectToDevice}
              onRescan={rescan}
              onDisconnect={disconnect}
              onToggleAnnotation={toggleAnnotation}
              onToggleAnnotationLock={toggleAnnotationLock}
              onOpenSettings={() => setPage("settings")}
              onOpenDevices={() => setPage("devices")}
            />
          )}
          {page === "receiver" && <Receiver />}
          {page === "media" && <Media onError={setError} />}
          {page === "files" && <Files />}
          {page === "devices" && (
            <Devices
              devices={devices}
              state={state}
              scanning={scanning}
              rescanning={rescanning}
              onSelectDevice={connectToDevice}
              onRescan={rescan}
            />
          )}
          {page === "settings" && <Settings />}
        </main>

        <StatusBar
          state={state}
          scanning={scanning}
          deviceCount={devices.length}
          stats={streamStats}
          deviceName={selectedDevice?.name ?? null}
        />
      </div>

      {pairingDevice && (
        <PairingDialog
          device={pairingDevice}
          onClose={() => setPairingDevice(null)}
          onPaired={() => void pairingFinished()}
        />
      )}
    </div>
  );
}
