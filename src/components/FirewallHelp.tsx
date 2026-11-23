import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

interface FirewallHelpProps {
  /** The question this panel answers, e.g. 搜不到接收端？ */
  title: string;
  desc: string;
  /** What to check besides the firewall, in order. */
  steps: string[];
  onRescan: () => void;
}

/**
 * The panel shown when a scan comes back empty.
 *
 * Both discovery paths fail the same way on a second machine: the probe
 * leaves and the answer never gets in. mDNS (UDP 5353) and SSDP (UDP 1900)
 * answers are multicast, and Windows does not count multicast as a reply to
 * the query that went out, so an un-allowed program drops every one of them.
 * The rule is per-program, so the single button covers both pages.
 */
export default function FirewallHelp({ title, desc, steps, onRescan }: FirewallHelpProps) {
  /** null until the check answers: a missing rule and an un-checked one look different. */
  const [allowed, setAllowed] = useState<boolean | null>(null);
  const [opening, setOpening] = useState(false);
  const [notice, setNotice] = useState("");

  useEffect(() => {
    invoke<boolean>("firewall_status")
      .then(setAllowed)
      .catch(() => setAllowed(null));
  }, []);

  async function handleOpenFirewall() {
    setOpening(true);
    setNotice("");
    try {
      const ok = await invoke<boolean>("allow_lan_discovery");
      setAllowed(ok);
      setNotice(ok ? "已放行，重新扫描试试。" : "授权完成但规则没生效，请重新扫描后再看。");
      if (ok) onRescan();
    } catch (e) {
      setNotice(String(e));
    }
    setOpening(false);
  }

  return (
    <div className="discover-help">
      <h2>
        {title}
        {allowed !== null && (
          <span className={`badge ${allowed ? "ok" : "off"}`}>
            {allowed ? "防火墙已放行" : "防火墙未放行"}
          </span>
        )}
      </h2>
      <p>{desc}</p>
      <div className="discover-help-actions">
        {allowed !== true && (
          <button className="btn primary" onClick={handleOpenFirewall} disabled={opening}>
            {opening ? "等待管理员授权…" : "以管理员身份添加放行规则"}
          </button>
        )}
        <button className="btn soft" onClick={onRescan}>
          重新扫描
        </button>
        {notice && <span className="discover-help-notice">{notice}</span>}
      </div>
      <ul className="discover-help-steps">
        {steps.map((step) => (
          <li key={step}>{step}</li>
        ))}
      </ul>
    </div>
  );
}
