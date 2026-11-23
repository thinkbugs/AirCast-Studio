import { useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Device, AppState } from "../types";

export type Page = "cast" | "receiver" | "media" | "files" | "devices" | "settings";

interface SidebarProps {
  page: Page;
  onNavigate: (page: Page) => void;
  devices: Device[];
  state: AppState;
  scanning: boolean;
}

const NAV: { page: Page; label: string; icon: ReactNode }[] = [
  {
    page: "cast",
    label: "投屏",
    icon: (
      <>
        <rect x="2" y="4" width="20" height="13" rx="2.5" />
        <path d="M8 21h8M12 17v4" />
      </>
    ),
  },
  {
    page: "receiver",
    label: "接收",
    icon: (
      <>
        <rect x="2" y="4" width="20" height="13" rx="2.5" />
        <path d="M12 7v6M9.5 10.5L12 13l2.5-2.5" />
        <path d="M8 21h8M12 17v4" />
      </>
    ),
  },
  {
    page: "media",
    label: "媒体",
    icon: (
      <>
        <rect x="2.5" y="5" width="19" height="14" rx="2.5" />
        <path d="M10 9.5l5 2.5-5 2.5z" />
      </>
    ),
  },
  {
    page: "files",
    label: "文件",
    icon: (
      <>
        <path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z" />
        <path d="M14 3v6h6" />
      </>
    ),
  },
  {
    page: "devices",
    label: "设备",
    icon: (
      <>
        <rect x="2" y="3.5" width="13" height="10" rx="2" />
        <rect x="16" y="10" width="6" height="10" rx="1.8" />
        <path d="M5 20h7" />
      </>
    ),
  },
  {
    page: "settings",
    label: "设置",
    icon: (
      <>
        <circle cx="12" cy="12" r="3" />
        <path d="M19.4 15a1.7 1.7 0 0 0 .34 1.87l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.7 1.7 0 0 0-1.87-.34 1.7 1.7 0 0 0-1 1.55V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.11-1.55 1.7 1.7 0 0 0-1.87.34l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.7 1.7 0 0 0 4.6 15a1.7 1.7 0 0 0-1.55-1H3a2 2 0 1 1 0-4h.1A1.7 1.7 0 0 0 4.6 8.9a1.7 1.7 0 0 0-.34-1.87l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.7 1.7 0 0 0 1.87.34H9a1.7 1.7 0 0 0 1-1.55V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.55 1.7 1.7 0 0 0 1.87-.34l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.7 1.7 0 0 0-.34 1.87V9a1.7 1.7 0 0 0 1.55 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z" />
      </>
    ),
  },
];

export default function Sidebar({ page, onNavigate, devices, state, scanning }: SidebarProps) {
  const streaming = state === "streaming";
  const [version, setVersion] = useState<string | null>(null);

  useEffect(() => {
    invoke<string>("app_version")
      .then(setVersion)
      .catch(() => undefined);
  }, []);

  return (
    <aside className="rail">
      <div className="rail-brand">
        <span className="rail-mark" aria-hidden="true">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
            <path d="M12 3L3 7.5l9 4.5 9-4.5L12 3z" />
            <path d="M3 16.5L12 21l9-4.5" />
            <path d="M3 12l9 4.5 9-4.5" />
          </svg>
        </span>
        <span className="rail-wordmark">
          <strong>AirCast</strong>
          <span>Studio</span>
        </span>
      </div>

      <nav className="rail-nav">
        {NAV.map((item) => (
          <button
            key={item.page}
            className={`rail-item ${page === item.page ? "active" : ""}`}
            onClick={() => onNavigate(item.page)}
          >
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
              {item.icon}
            </svg>
            <span>{item.label}</span>
            {item.page === "devices" && devices.length > 0 && (
              <span className="rail-count">{devices.length}</span>
            )}
            {item.page === "cast" && streaming && <span className="rail-live-dot" />}
          </button>
        ))}
      </nav>

      <div className="rail-card">
        <span className="rail-card-kicker">本机状态</span>
        <div className="rail-card-line">
          <span className={`status-dot ${state}`} />
          <span>
            {streaming ? "镜像进行中" : state === "error" ? "有连接问题" : "可以开始投屏"}
          </span>
        </div>
        <div className="rail-card-grid">
          <div>
            <strong>{devices.length}</strong>
            <span>台接收端</span>
          </div>
          <div>
            <strong>mDNS</strong>
            <span>{scanning ? "监听中" : "已停止"}</span>
          </div>
        </div>
      </div>

      <div className="rail-foot">
        {version && <span className="rail-version">v{version}</span>}
        <span className="rail-protocol">AirPlay 2</span>
      </div>
    </aside>
  );
}
