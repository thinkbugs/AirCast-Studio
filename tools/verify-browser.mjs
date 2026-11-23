// Drive the browser-mirror leg end to end and report what the stage window did.
//   CDP_PORT=9334 node tools/verify-browser.mjs [--seconds 20] [--fps 15] [--file .verify/test.h264]
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";

const port = process.env.CDP_PORT ?? "9333";
const flag = (name, fallback) => {
  const at = process.argv.indexOf(`--${name}`);
  return at >= 0 ? process.argv[at + 1] : fallback;
};
const seconds = Number(flag("seconds", 20));
const fps = Number(flag("fps", 15));
const file = flag("file", ".verify/test.h264");
const log = (...rest) => console.log(new Date().toISOString().slice(11, 19), ...rest);

const pages = async () =>
  (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).filter((t) => t.type === "page");

/** CDP session with per-call timeouts; keeps collecting console output while open. */
async function attach(match) {
  const target = (await pages()).find(match);
  if (!target) return null;
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve);
    socket.addEventListener("error", () => reject(new Error("socket error")));
    setTimeout(() => reject(new Error("open timeout")), 5000);
  });
  const events = [];
  let next = 1;
  const waiting = new Map();
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.id !== undefined) {
      const settle = waiting.get(message.id);
      if (settle) {
        waiting.delete(message.id);
        settle(message);
      }
      return;
    }
    if (message.method === "Runtime.consoleAPICalled") {
      events.push(
        `[console ${message.params.type}] ${message.params.args
          .map((a) => a.description ?? a.value ?? a.type)
          .join(" ")}`,
      );
    } else if (message.method === "Log.entryAdded") {
      events.push(`[log ${message.params.entry.level}] ${message.params.entry.text}`);
    } else if (message.method === "Runtime.exceptionThrown") {
      events.push(
        `[exception] ${message.params.exceptionDetails.text} ${
          message.params.exceptionDetails.exception?.description ?? ""
        }`,
      );
    }
  });
  const send = (method, params = {}, timeout = 8000) =>
    new Promise((resolve) => {
      const id = next++;
      waiting.set(id, resolve);
      socket.send(JSON.stringify({ id, method, params }));
      setTimeout(() => {
        if (waiting.delete(id)) resolve({ __timeout: method });
      }, timeout);
    });
  const evaluate = async (expression, timeout = 8000) => {
    const reply = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, timeout);
    if (reply.__timeout) return `TIMEOUT ${reply.__timeout}`;
    if (reply.error) return `CDP ERROR ${reply.error.message}`;
    if (reply.result?.exceptionDetails) {
      return `EXCEPTION ${reply.result.exceptionDetails.exception?.description ?? reply.result.exceptionDetails.text}`;
    }
    return reply.result?.result?.value;
  };
  await send("Runtime.enable");
  await send("Log.enable");
  await send("Page.enable");
  return { socket, evaluate, send, events, label: target.title };
}

/** CDP screenshot of one webview, saved next to the other evidence. */
async function shot(session, path) {
  const reply = await session.send("Page.captureScreenshot", { format: "png" }, 15000);
  const data = reply.result?.data;
  if (!data) {
    log(`screenshot ${path} failed:`, JSON.stringify(reply).slice(0, 160));
    return;
  }
  writeFileSync(path, Buffer.from(data, "base64"));
  log(`wrote ${path} (${Buffer.from(data, "base64").length} bytes)`);
}

const invoke = (command, args = "{}") =>
  `window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${args})`;
const call = (command, args = "{}") =>
  `(async () => JSON.stringify(await ${invoke(command, args)}))()`;

const stageProbe = `(() => {
  const canvas = document.querySelector("canvas");
  const holder = canvas ? canvas.parentElement : null;
  let bright = 0;
  if (canvas && canvas.width) {
    const c = document.createElement("canvas");
    c.width = 32;
    c.height = 18;
    const g = c.getContext("2d");
    g.drawImage(canvas, 0, 0, 32, 18);
    const px = g.getImageData(0, 0, 32, 18).data;
    let sum = 0;
    for (let i = 0; i < px.length; i += 4) sum += px[i] + px[i + 1] + px[i + 2];
    bright = Math.round(sum / (px.length / 4) / 3);
  }
  return JSON.stringify({
    size: canvas ? canvas.width + "x" + canvas.height : null,
    text: holder ? (holder.textContent || "").replace(/\\s+/g, " ").slice(0, 160) : null,
    bright,
  });
})()`;

const main = await attach((t) => !t.title.includes("投屏"));
if (!main) {
  log("the main window is not reachable over CDP");
  process.exit(1);
}
log("targets:", (await pages()).map((t) => t.title).join(" | "));

const raw0 = await main.evaluate(call("browser_status"));
log("browser_status:", raw0);
let browser = null;
try {
  browser = JSON.parse(raw0);
} catch {
  log("browser_status did not answer:", raw0);
}
if (!browser) browser = JSON.parse(await main.evaluate(call("browser_start"), 15000));
else if (!browser.listening) log("browser_start:", await main.evaluate(call("browser_start"), 15000));

// With --auto the product owns the wall: the app's own watcher must open the
// stage window when the cast starts, so nothing here touches it first.
const auto = process.argv.includes("--auto");
if (!auto) {
  log("receiver_stage_close:", await main.evaluate(call("receiver_stage_close"), 15000));
  await new Promise((r) => setTimeout(r, 500));
  log("receiver_stage_open:", await main.evaluate(call("receiver_stage_open", '{"monitor":null}'), 15000));
}

const sender = spawn(
  process.execPath,
  ["tools/browser-sender.mjs", browser.url, file, "--fps", String(fps), "--seconds", String(seconds)],
  { stdio: ["ignore", "pipe", "pipe"] },
);
sender.stdout.on("data", (chunk) => log("  sender:", String(chunk).trim()));
sender.stderr.on("data", (chunk) => log("  sender!:", String(chunk).trim()));
const finished = new Promise((resolve) => sender.on("close", resolve));

let stage = null;
for (let at = 0; at < (auto ? 40 : 25) && !stage; at++) {
  stage = await attach((t) => t.title.includes("投屏"));
  if (!stage) await new Promise((r) => setTimeout(r, 400));
}
if (!stage) {
  log("no stage target; titles:", (await pages()).map((t) => t.title).join(", "));
  process.exit(1);
}
log(`attached to stage "${stage.label}"`, "before cast:", await stage.evaluate(stageProbe));

// The evidence page: the receiver tab, so the metric panel is visible.
log(
  "nav:",
  await main.evaluate(`(() => {
    const item = [...document.querySelectorAll("a,button,[role=button]")].find((n) => (n.textContent || "").includes("接收"));
    if (!item) return "no receiver nav";
    item.click();
    return "clicked";
  })()`),
);

for (let at = 0; at < seconds + 2; at++) {
  await new Promise((r) => setTimeout(r, 1000));
  log(`  ${at + 1}s`, await stage.evaluate(stageProbe, 4000), "|", await main.evaluate(call("browser_status")));
  if (at === 3) {
    await shot(stage, ".verify/browser-stage.png");
    await shot(main, ".verify/browser-page.png");
    log(
      "  receiver UI:",
      await main.evaluate(`(() => {
        const block = document.querySelector(".source-switch")?.closest("section") || document.body;
        return (block.textContent || "").replace(/\\s+/g, " ").slice(0, 420);
      })()`),
    );
  }
}
await finished;
log("stage console:\n" + (stage.events.length ? stage.events.slice(0, 40).join("\n") : "  (none)"));
process.exit(0);
