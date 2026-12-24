import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { StreamStats, AppState } from "../types";

interface EncoderStatus {
  ffmpeg: string;
  x264: boolean;
  nvenc: boolean;
  qsv: boolean;
  videotoolbox: boolean;
}

interface StatusBarProps {
  state: AppState;
  scanning: boolean;
  deviceCount: number;
  stats: StreamStats | null;
  deviceName: string | null;
}

/**
 * The one line that is always true: what discovery is doing, what the encoder
 * can do on this machine, and — while a session runs — the numbers it is
 * actually pushing.
 */
export default function StatusBar({
  state,
  scanning,
  deviceCount,
  stats,
  deviceName,
}: StatusBarProps) {
  const [encoder, setEncoder] = useState<EncoderStatus | null>(null);

  useEffect(() => {
    invoke<EncoderStatus>("get_encoder_status")
      .then(setEncoder)
      .catch(() => setEncoder(null));
  }, []);

  const live = state === "streaming" && stats?.running;
  const statusText =
    state === "streaming"
      ? `${stats?.audioOnly ? "正在投送声音到" : "正在镜像到"} ${shortName(deviceName)}`
      : state === "error"
        ? "上次连接没有成功"
        : scanning
          ? "就绪 · 正在监听局域网"
          : "就绪 · 设备发现已停止";

  return (
    <footer className="statusbar">
      <div className="statusbar-left">
        <span className={`status-dot ${state}`} />
        <span className="statusbar-text">{statusText}</span>
      </div>

      <div className="statusbar-right">
        {live && stats && (
          <>
            {!stats.audioOnly && (
              <span className="status-chip">{stats.fps.toFixed(1)} fps</span>
            )}
            <span className="status-chip">{stats.bitrate.toFixed(1)} Mbps</span>
            <span className="status-chip">{stats.codec}</span>
          </>
        )}
        <span className="status-chip">设备 {deviceCount}</span>
        <span className="status-chip">{encoderLabel(encoder)}</span>
      </div>
    </footer>
  );
}

/// The AirPlay service name carries the mDNS suffix; the bar has one line.
function shortName(name: string | null): string {
  if (!name) return "接收端";
  return name.replace(/\._airplay\._tcp\.local\.$/i, "").replace(/\._raop\._tcp\.local\.$/i, "");
}

function encoderLabel(encoder: EncoderStatus | null): string {
  if (!encoder) return "编码器探测中";
  if (encoder.nvenc) return "NVENC 可用";
  if (encoder.qsv) return "Quick Sync 可用";
  if (encoder.videotoolbox) return "VideoToolbox 可用";
  return encoder.x264 ? "x264 软件编码" : "编码器未知";
}
