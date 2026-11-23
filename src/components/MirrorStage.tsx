import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";

const HEADER = 24;
/** Decoder queue depth that counts as falling behind (≈170 ms at 30 fps). */
const MAX_QUEUE = 5;

export interface StageStats {
  painted: number;
  skipped: number;
  fps: number;
  size: string | null;
}

type Phase = "waiting" | "live" | "unsupported" | "error";

interface MirrorStageProps {
  /** The receiver is on: attach the frame channel and start decoding. */
  active: boolean;
  /** Which mirror channel feeds this canvas. Both send the same 24-byte
   *  frames; only the attach command and the keyframe request differ. */
  source?: "airplay" | "browser";
  /** The host's own "how do I connect" line, shown under the waiting title.
   *  A surface that says this for itself passes one so the wall never stacks
   *  two centered texts on the same spot. */
  hint?: string;
  onStats?: (stats: StageStats) => void;
}

/**
 * The receiving preview. The engine hands over Annex-B H.264 frames over a Tauri
 * channel, one message per frame with a 24-byte header; this component owns the
 * WebCodecs decoder and the canvas.
 *
 * The rules that make it usable as a live view rather than a recording:
 * - software decode first — a platform decoder pipelines ~130 ms before its
 *   first frame, which a mirror cannot spend;
 * - a delta after a dropped frame is undecodable, so it is skipped until the
 *   next IDR instead of being fed to a broken reference chain;
 * - a decoder that falls behind is rebuilt at a keyframe rather than allowed to
 *   drift;
 * - at most one decoded frame waits for the next animation frame.
 */
export default function MirrorStage({
  active,
  source = "airplay",
  hint,
  onStats,
}: MirrorStageProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [phase, setPhase] = useState<Phase>("waiting");
  const [size, setSize] = useState<string | null>(null);

  useEffect(() => {
    if (!active) {
      setPhase("waiting");
      setSize(null);
      return;
    }
    if (typeof window === "undefined" || !("VideoDecoder" in window)) {
      setPhase("unsupported");
      return;
    }
    // An attach that gets this far is capable and simply has nothing to draw
    // yet; a wall left in the previous source's failure phase would claim this
    // WebView cannot decode even after the channel it waits on is open.
    setPhase("waiting");

    // The browser sender answers a keyframe request; an AirPlay sender emits its
    // opening IDR once and cannot be asked, so the two differ here as well as in
    // which channel they attach.
    const browser = source === "browser";
    let askedAt = 0;
    const askKeyframe = () => {
      if (!browser) return;
      // Every request costs the sender a full frame, so they are rate-limited.
      const now = Date.now();
      if (now - askedAt < 700) return;
      askedAt = now;
      void invoke("browser_keyframe").catch(() => undefined);
    };

    const owner = `receiver:${crypto.randomUUID?.() ?? Math.random().toString(36).slice(2)}`;
    let disposed = false;
    let decoder: VideoDecoder | null = null;
    let codec: string | null = null;
    let needsKeyframe = true;
    let pending: VideoFrame | null = null;
    let scheduled = 0;
    let acceleration: HardwareAcceleration = "prefer-software";
    let failures = 0;
    let painted = 0;
    let dropped = 0;
    let windowPainted = 0;

    const canvasOf = () => canvasRef.current;

    const closeDecoder = () => {
      if (!decoder) return;
      try {
        if (decoder.state !== "closed") decoder.close();
      } catch {
        // Already gone; the reference is dropped below either way.
      }
      decoder = null;
      codec = null;
      needsKeyframe = true;
    };

    const paint = () => {
      scheduled = 0;
      const frame = pending;
      pending = null;
      const canvas = canvasOf();
      if (!frame || !canvas) {
        frame?.close();
        return;
      }
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
        setSize(`${frame.displayWidth}×${frame.displayHeight}`);
      }
      canvas
        .getContext("2d", { alpha: false })
        ?.drawImage(frame, 0, 0, canvas.width, canvas.height);
      frame.close();
      painted += 1;
      windowPainted += 1;
      setPhase("live");
    };

    const draw = (frame: VideoFrame) => {
      if (disposed) {
        frame.close();
        return;
      }
      if (pending) {
        // A newer frame already arrived: this one can never be seen.
        dropped += 1;
        pending.close();
      }
      pending = frame;
      if (!scheduled) scheduled = requestAnimationFrame(paint);
    };

    const recover = (error: DOMException | Error) => {
      closeDecoder();
      askKeyframe();
      failures += 1;
      if (failures === 1 && acceleration === "prefer-software") {
        // One CPU decoder that cannot drive an unusual stream is worth one try
        // on the platform decoder before the preview calls itself broken.
        acceleration = "prefer-hardware";
        setPhase("waiting");
        return;
      }
      setPhase("error");
      console.error("Receiver preview decoder failed", error);
    };

    const configure = (payload: Uint8Array): boolean => {
      const next = avcCodec(payload);
      if (!next) return false;
      if (decoder && decoder.state === "configured" && codec === next) return true;
      try {
        closeDecoder();
        const created = new VideoDecoder({ output: draw, error: recover });
        created.configure({ codec: next, optimizeForLatency: true, hardwareAcceleration: acceleration });
        decoder = created;
        codec = next;
        return true;
      } catch (error) {
        recover(error as DOMException);
        return false;
      }
    };

    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (body) => {
      if (disposed || !(body instanceof ArrayBuffer) || body.byteLength < HEADER) return;
      const view = new DataView(body);
      if (view.getUint8(0) !== 1) return;
      const flags = view.getUint8(1);
      const keyframe = (flags & 1) === 1;
      const gap = (flags & 4) === 4;
      const ptsUs = Number(view.getBigUint64(4, true));
      const declared = view.getUint32(16, true);
      const end = Math.min(body.byteLength, HEADER + declared);
      if (end <= HEADER) return;
      const payload = new Uint8Array(body, HEADER, end - HEADER);

      if (keyframe) {
        // A keyframe is a clean entry point even when the previous decoder was
        // hopelessly behind.
        if (decoder && decoder.decodeQueueSize > MAX_QUEUE) {
          closeDecoder();
          askKeyframe();
        }
        if (!configure(payload)) {
          needsKeyframe = true;
          return;
        }
        needsKeyframe = false;
      } else {
        if (needsKeyframe || gap) {
          needsKeyframe = true;
          askKeyframe();
          return;
        }
        if (!decoder || decoder.state !== "configured") {
          needsKeyframe = true;
          return;
        }
      }

      if (!decoder || decoder.state !== "configured") return;
      try {
        decoder.decode(
          new EncodedVideoChunk({
            type: keyframe ? "key" : "delta",
            timestamp: ptsUs,
            data: payload,
          }),
        );
      } catch (error) {
        recover(error as DOMException);
      }
    };

    void invoke(browser ? "browser_preview" : "receiver_preview", { owner, channel }).catch(
      (error) => {
        // A rejected attach means the transport is off, not that the decoder is
        // broken. Waiting is the honest state; it keeps the wall readable while
        // the sender is being started.
        setPhase("waiting");
        console.warn("Attaching the receiver preview failed", error);
      },
    );

    const reporter = window.setInterval(() => {
      onStats?.({
        painted,
        skipped: dropped,
        fps: windowPainted,
        size: canvasOf() ? `${canvasOf()!.width}×${canvasOf()!.height}` : null,
      });
      windowPainted = 0;
    }, 1000);

    return () => {
      disposed = true;
      window.clearInterval(reporter);
      if (scheduled) cancelAnimationFrame(scheduled);
      pending?.close();
      pending = null;
      closeDecoder();
      void invoke(browser ? "browser_preview_stop" : "receiver_preview_stop", {
        owner,
      }).catch(() => undefined);
    };
  }, [active, source, onStats]);

  return (
    <div className="stage">
      <canvas ref={canvasRef} className="stage-canvas" />
      {phase !== "live" && (
        <div className="stage-placeholder">
          <span className="stage-pulse" />
          <strong>
            {phase === "unsupported"
              ? "这个 WebView 不支持 WebCodecs"
              : phase === "error"
                ? "预览解码失败"
                : active
                  ? "等待投屏端发送画面"
                  : "接收未开启"}
          </strong>
          <span>
            {phase === "unsupported"
              ? "请在 Windows 上使用随应用安装的 WebView2 运行时。"
              : phase === "error"
                ? "接收仍在继续，只是本页不再画图；重新开关一次接收即可重试。"
                : hint ??
                  (source === "browser"
                    ? "在浏览器里装好投屏扩展，填入下方地址即可连上。"
                    : "在 iPhone、iPad 或 Mac 的控制中心里选择本机名称。")}
          </span>
        </div>
      )}
      {phase === "live" && size && <span className="stage-badge">{size}</span>}
    </div>
  );
}

/** The SPS inside an Annex-B keyframe names the profile and level. */
function avcCodec(payload: Uint8Array): string | null {
  let sps: Uint8Array | null = null;
  let at = 0;
  while (at + 3 < payload.length) {
    const start = nextStart(payload, at);
    if (start >= payload.length - 3) break;
    const header = start + (payload[start + 2] === 1 ? 3 : 4);
    const end = nextStart(payload, header);
    if (end <= header) break;
    if ((payload[header] & 0x1f) === 7) {
      sps = payload.subarray(header, end);
      break;
    }
    at = end;
  }
  if (!sps || sps.length < 4) return null;
  return `avc1.${hex(sps[1])}${hex(sps[2])}${hex(sps[3])}`;
}

function hex(value: number): string {
  return value.toString(16).padStart(2, "0");
}

function nextStart(payload: Uint8Array, from: number): number {
  for (let at = from; at + 3 <= payload.length; at += 1) {
    if (payload[at] !== 0 || payload[at + 1] !== 0) continue;
    if (payload[at + 2] === 1) return at;
    if (payload[at + 2] === 0 && at + 4 <= payload.length && payload[at + 3] === 1) {
      return at;
    }
  }
  return payload.length;
}
