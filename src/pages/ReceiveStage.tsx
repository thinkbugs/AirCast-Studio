import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import MirrorStage, { type StageStats } from "../components/MirrorStage";
import type { BrowserStatus, ReceiverStatus } from "../types";

/**
 * The audience's view: one black document that owns the decoder while the main
 * window stays usable elsewhere. Closing it ends nothing — the receiver keeps
 * running and the main window can open the stage again.
 *
 * Two transports can feed it and only one decoder may run here, so the wall
 * follows whichever one is actually sending: AirPlay wins while it mirrors,
 * otherwise the browser channel takes the screen.
 */
export default function ReceiveStage() {
  const [status, setStatus] = useState<ReceiverStatus | null>(null);
  const [browser, setBrowser] = useState<BrowserStatus | null>(null);
  const [stage, setStage] = useState<StageStats | null>(null);
  const [bar, setBar] = useState(true);
  const hideAt = useRef<number>(0);
  /** The sender was live in this window; a hang-up then leaves the stage. */
  const wasLive = useRef(false);

  useEffect(() => {
    const tick = async () => {
      try {
        const [airplay, cast] = await Promise.all([
          invoke<ReceiverStatus | null>("receiver_status"),
          invoke<BrowserStatus | null>("browser_status"),
        ]);
        setStatus(airplay);
        setBrowser(cast);
      } catch {
        // The next tick retries.
      }
    };
    void tick();
    const id = setInterval(() => void tick(), 1500);
    return () => clearInterval(id);
  }, []);

  const mirroring = status?.mirroring ?? false;
  const casting = browser?.connected ?? false;
  const airplayOn = status !== null;
  const browserOn = browser?.listening ?? false;
  // AirPlay owns the wall while it mirrors; otherwise whichever channel is
  // open feeds it, so a stage opened before a sender connects is already
  // attached to the decoder and takes the first frame without a poll.
  const source: "airplay" | "browser" = mirroring
    ? "airplay"
    : browserOn
      ? "browser"
      : "airplay";
  const armed = source === "browser" ? browserOn : airplayOn;
  const hint =
    source === "browser"
      ? `在浏览器扩展里填入 ws://${browser?.address ?? ""}/stream?token=${browser?.code ?? ""}`
      : `在手机的「屏幕镜像」里选择「${status?.name ?? browser?.name ?? "AirCast Studio"}」`;

  // A sender that hangs up leaves a dead frame on the wall; leave the stage
  // instead of freezing there. A stage opened before casting stays put.
  useEffect(() => {
    if (mirroring || casting) {
      wasLive.current = true;
      return;
    }
    if (wasLive.current) void invoke("receiver_stage_close").catch(() => undefined);
  }, [mirroring, casting]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") void invoke("receiver_stage_close").catch(() => undefined);
      if (event.key === "F11") {
        // Same shortcut the main window uses: give the desktop back without
        // ending the session, and take the screen again with another press.
        event.preventDefault();
        void invoke<boolean>("plugin:window|is_fullscreen", { label: "receive-stage" })
          .then((fullscreen) => invoke("receiver_stage_fullscreen", { on: !fullscreen }))
          .catch(() => undefined);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // The bar fades three seconds after the pointer stops; any movement brings it
  // back, because a cursor left on the screen should not be part of the picture.
  useEffect(() => {
    const onMove = () => {
      setBar(true);
      window.clearTimeout(hideAt.current);
      hideAt.current = window.setTimeout(() => setBar(false), 3000);
    };
    onMove();
    window.addEventListener("mousemove", onMove);
    return () => {
      window.clearTimeout(hideAt.current);
      window.removeEventListener("mousemove", onMove);
    };
  }, []);

  const size =
    stage?.size ??
    (source === "browser"
      ? browser?.width && `${browser.width}×${browser.height}`
      : status?.mirrorWidth && `${status.mirrorWidth}×${status.mirrorHeight}`) ??
    null;

  return (
    <div className="stage-window">
      <MirrorStage active={armed} source={source} hint={hint} onStats={setStage} />

      <div className={`stage-window-bar ${bar ? "visible" : ""}`}>
        <span className="live-dot" />
        <span>{status?.name ?? "AirCast Studio"}</span>
        {size && <span className="stage-window-size">{size}</span>}
        <button className="stage-window-close" onClick={() => void invoke("receiver_stage_close")}>
          关闭 (Esc)
        </button>
      </div>
    </div>
  );
}
