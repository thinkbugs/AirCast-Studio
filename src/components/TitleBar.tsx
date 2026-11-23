import type { ReactNode } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

interface TitleBarProps {
  title: string;
  subtitle: string;
  children?: ReactNode;
}

/**
 * The window has no system decorations: this bar *is* the title bar. Everything
 * marked with `data-tauri-drag-region` moves the window, and the three buttons
 * on the right are the window controls the system would have drawn.
 */
export default function TitleBar({ title, subtitle, children }: TitleBarProps) {
  const window = safeWindow();

  return (
    <header
      className="titlebar"
      data-tauri-drag-region
      onDoubleClick={() => void window?.toggleMaximize()}
    >
      <div className="titlebar-text" data-tauri-drag-region>
        <h1 data-tauri-drag-region>{title}</h1>
        <p data-tauri-drag-region>{subtitle}</p>
      </div>

      <div className="titlebar-actions">{children}</div>

      <div className="win-controls">
        <button
          className="win-btn"
          title="最小化"
          aria-label="最小化"
          onClick={() => void window?.minimize()}
        >
          <svg width="10" height="10" viewBox="0 0 10 10">
            <path d="M2 5h6" stroke="currentColor" strokeWidth="1.2" />
          </svg>
        </button>
        <button
          className="win-btn"
          title="最大化"
          aria-label="最大化"
          onClick={() => void window?.toggleMaximize()}
        >
          <svg width="10" height="10" viewBox="0 0 10 10">
            <rect x="2" y="2" width="6" height="6" fill="none" stroke="currentColor" strokeWidth="1.2" />
          </svg>
        </button>
        <button
          className="win-btn close"
          title="关闭"
          aria-label="关闭"
          onClick={() => void window?.close()}
        >
          <svg width="10" height="10" viewBox="0 0 10 10">
            <path d="M2.5 2.5l5 5M7.5 2.5l-5 5" stroke="currentColor" strokeWidth="1.2" />
          </svg>
        </button>
      </div>
    </header>
  );
}

/// `getCurrentWindow` throws when the page is opened outside Tauri (vite dev in
/// a plain browser). The title bar still renders; only its buttons do nothing.
function safeWindow() {
  try {
    return getCurrentWindow();
  } catch {
    return null;
  }
}
