import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Device } from "../types";

interface Props {
  device: Device;
  onClose: () => void;
  /** The pairing was stored; the caller retries the session. */
  onPaired: () => void;
}

type Step = "starting" | "code" | "finishing";

/**
 * The code-entry dialog for a receiver that asks for a password.
 *
 * The code only exists while a pairing session does, so the session starts when
 * this opens: the receiver puts four digits on its screen and the dialog asks
 * for them. Closing cancels the session, because the receiver allows only one
 * pairing at a time and a stray one blocks the next attempt.
 */
export default function PairingDialog({ device, onClose, onPaired }: Props) {
  const [step, setStep] = useState<Step>("starting");
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pairedAs, setPairedAs] = useState<string | null>(null);
  /// Seconds the receiver has asked us to wait before trying again. A receiver
  /// counts pairing attempts and answers a burst with a back-off, so another
  /// click before it expires only makes the wait longer.
  const [cooldown, setCooldown] = useState(0);
  const mounted = useRef(false);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (cooldown <= 0) return;
    const id = setTimeout(() => setCooldown(cooldown - 1), 1000);
    return () => clearTimeout(id);
  }, [cooldown]);

  const noteCooldown = useCallback((message: string) => {
    const wait = /请等待\s*(\d+)\s*秒/.exec(message);
    if (wait) setCooldown(Number(wait[1]));
  }, []);

  const begin = useCallback(async () => {
    setError(null);
    setStep("starting");
    setCode("");
    try {
      await invoke("pair_begin", { deviceId: device.id });
      setStep("code");
      // Give the field focus once it exists.
      setTimeout(() => input.current?.focus(), 0);
    } catch (e) {
      setError(`${e}`);
      noteCooldown(`${e}`);
    }
  }, [device.id, noteCooldown]);

  useEffect(() => {
    // StrictMode mounts twice in development; the receiver would answer the
    // second M1 with Busy, so only the first mount starts a session.
    if (mounted.current) return;
    mounted.current = true;
    void invoke<string | null>("pairing_status", { deviceId: device.id })
      .then((name) => setPairedAs(name))
      .catch(() => undefined);
    void begin();
  }, [begin, device.id]);

  async function submit() {
    if (step !== "code" || code.length !== 4) return;
    setStep("finishing");
    setError(null);
    try {
      await invoke("pair_submit", { deviceId: device.id, code });
      onPaired();
    } catch (e) {
      setError(`${e}`);
      noteCooldown(`${e}`);
      setStep("code");
      setCode("");
      input.current?.focus();
    }
  }

  async function forgetAndRetry() {
    try {
      await invoke("pair_forget", { deviceId: device.id });
      setPairedAs(null);
      await begin();
    } catch (e) {
      setError(`${e}`);
    }
  }

  function cancel() {
    // Best effort: the connection is dropped with the dialog either way.
    void invoke("pair_cancel", { deviceId: device.id }).catch(() => undefined);
    onClose();
  }

  // `name` is the mDNS service fullname (`iMacX._airplay._tcp.local.`); the
  // receiver's own name is what comes before it.
  const receiverName = device.name.replace(/\._airplay\._tcp\.local\.$/i, "") || device.name;
  const couldNotStart = step === "starting" && error !== null;

  return (
    <div className="pair-overlay" role="dialog" aria-modal="true" aria-labelledby="pair-title">
      <div className="pair-sheet">
        <h2 id="pair-title">与 {receiverName} 配对</h2>
        <p className="pair-hint">
          {cooldown > 0
            ? `接收端要求等待 ${cooldown} 秒再试。`
            : couldNotStart
            ? "没能开始配对。"
            : step === "starting"
              ? "正在请求接收端显示配对码…"
              : step === "finishing"
                ? "正在完成配对…"
                : "接收端屏幕上现在显示一个四位配对码，请在这里输入。"}
        </p>

        <input
          ref={input}
          className="pair-code"
          value={code}
          onChange={(event) => {
            setCode(event.target.value.replace(/\D/g, "").slice(0, 4));
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") void submit();
            if (event.key === "Escape") cancel();
          }}
          inputMode="numeric"
          autoComplete="one-time-code"
          maxLength={4}
          placeholder="••••"
          disabled={step !== "code"}
          aria-label="四位配对码"
        />

        {error && <p className="pair-error">{error}</p>}

        {pairedAs && (
          <p className="pair-previous">
            这台设备上次以「{pairedAs}」配对过。若接收端已经移除了它，请先
            <button className="pair-link" onClick={() => void forgetAndRetry()}>
              忘记配对
            </button>
            再重新配对。
          </p>
        )}

        <div className="pair-actions">
          <button className="btn ghost" onClick={cancel}>
            取消
          </button>
          {couldNotStart ? (
            <button className="btn primary" onClick={() => void begin()}>
              重试
            </button>
          ) : (
            <button
              className="btn primary"
              onClick={() => void submit()}
              disabled={step !== "code" || code.length !== 4}
            >
              完成配对
            </button>
          )}
        </div>

        <p className="pair-note">
          配对只在本机保存一个身份文件；之后投屏不再需要输入配对码。若接收端没有出现配对码，
          请检查 Mac 的「系统设置 → 通用 → 隔空投送与接力 → AirPlay 接收器」是否允许这台设备。
        </p>
      </div>
    </div>
  );
}
