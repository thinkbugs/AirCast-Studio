// Drive the DLNA leg: announce the renderer, cast a URL, poll the transport.
//   CDP_PORT=9334 node tools/verify-dlna.mjs [--media http://ip:port/file] [--hold 20]
import { writeFileSync } from "node:fs";

const port = process.env.CDP_PORT ?? "9333";
const flag = (name, fallback) => {
  const at = process.argv.indexOf(`--${name}`);
  return at >= 0 ? process.argv[at + 1] : fallback;
};
const media = flag("media", "");
const hold = Number(flag("hold", 18));
const log = (...rest) => console.log(new Date().toISOString().slice(11, 19), ...rest);

const pages = async () =>
  (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).filter((t) => t.type === "page");

const target = (await pages()).find((t) => !t.title.includes("投屏"));
if (!target) {
  log("no main window over CDP");
  process.exit(1);
}
const socket = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  socket.addEventListener("open", resolve);
  socket.addEventListener("error", () => reject(new Error("socket error")));
  setTimeout(() => reject(new Error("open timeout")), 5000);
});
let next = 1;
const waiting = new Map();
socket.addEventListener("message", (event) => {
  const message = JSON.parse(event.data);
  const settle = message.id === undefined ? undefined : waiting.get(message.id);
  if (settle) {
    waiting.delete(message.id);
    settle(message);
  }
});
const send = (method, params = {}, timeout = 10000) =>
  new Promise((resolve) => {
    const id = next++;
    waiting.set(id, resolve);
    socket.send(JSON.stringify({ id, method, params }));
    setTimeout(() => resolve({ __timeout: method }), timeout);
  });
const evaluate = async (expression, timeout = 10000) => {
  const reply = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, timeout);
  if (reply.__timeout) return `TIMEOUT ${reply.__timeout}`;
  if (reply.error) return `CDP ERROR ${reply.error.message}`;
  if (reply.result?.exceptionDetails) return `EXCEPTION ${reply.result.exceptionDetails.exception?.description ?? reply.result.exceptionDetails.text}`;
  return reply.result?.result?.value;
};
const call = (command, args = "{}") =>
  `(async () => JSON.stringify(await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${args})))()`;
await send("Runtime.enable");
await send("Page.enable");

const cardText = `(() => {
  const card = [...document.querySelectorAll(".source-card")].find((n) => (n.textContent || "").includes("DLNA"));
  return card ? (card.textContent || "").replace(/\\s+/g, " ").slice(0, 300) : "no dlna card";
})()`;

log(
  "nav:",
  await evaluate(`(() => {
    const item = [...document.querySelectorAll("a,button,[role=button]")].find((n) => (n.textContent || "").includes("接收"));
    if (!item) return "no receiver nav";
    item.click();
    return "clicked";
  })()`),
);
await new Promise((r) => setTimeout(r, 700));
log("dlna_start:", await evaluate(call("dlna_start")));
log("card:", await evaluate(cardText));

/** One request, one connection: node:http instead of undici, which opens a
 *  second idle socket the single-threaded accept loop has already timed out. */
const http = await import("node:http");
const request = (url, init = {}) =>
  new Promise((resolve, reject) => {
    const at = new URL(url);
    const req = http.request(
      {
        hostname: at.hostname,
        port: at.port,
        path: `${at.pathname}${at.search}`,
        method: init.method ?? "GET",
        headers: init.headers ?? {},
      },
      (res) => {
        let body = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => (body += chunk));
        res.on("end", () => resolve({ status: res.statusCode, body }));
      },
    );
    req.on("error", reject);
    req.end(init.body ?? "");
  });

if (media) {
  const location = JSON.parse(await evaluate(call("dlna_status"))).location;
  log("location:", location);
  const xml = (await request(location)).body;
  const control = (type) => {
    const block = [...xml.matchAll(/<service>([\s\S]*?)<\/service>/g)]
      .find((m) => m[1].includes(type))?.[1];
    const path = /<controlURL>([^<]*)<\/controlURL>/.exec(block ?? "")?.[1] ?? "";
    return new URL(path.startsWith("/") ? path : `/${path}`, new URL(location)).href;
  };
  const av = control("urn:schemas-upnp-org:service:AVTransport:1");
  const action = async (name, args) => {
    const body = Object.entries(args)
      .map(([k, v]) => `<${k}>${v}</${k}>`)
      .join("");
    const reply = await request(av, {
      method: "POST",
      headers: {
        "Content-Type": 'text/xml; charset="utf-8"',
        SOAPAction: `"urn:schemas-upnp-org:service:AVTransport:1#${name}"`,
      },
      body:
        `<?xml version="1.0" encoding="utf-8"?>` +
        `<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"` +
        ` xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><s:Body>` +
        `<u:${name}>${body}</u:${name}></s:Body></s:Envelope>`,
    });
    const picked = ["CurrentTransportState", "CurrentSpeed", "RelTime", "TrackDuration"]
      .map((tag) => {
        const v = new RegExp(`<${tag}>([^<]*)</${tag}>`).exec(reply.body)?.[1];
        return v === undefined ? "" : ` ${tag}=${v}`;
      })
      .join("");
    log(`  ${name} -> HTTP ${reply.status}${picked}`);
    return reply;
  };
  log("controlURL:", av);
  await action("SetAVTransportURI", { InstanceID: 0, CurrentURI: media, CurrentURIMetaData: "" });
  await action("Play", { InstanceID: 0, Speed: "1" });
  for (let at = 0; at < hold; at++) {
    await new Promise((r) => setTimeout(r, 1000));
    log(`  ${at + 1}s`, await evaluate(call("dlna_status")));
    if (at === 3 || at === 7) await action("GetPositionInfo", { InstanceID: 0 });
    if (at === 5) {
      const shot = await send("Page.captureScreenshot", { format: "png" }, 15000);
      if (shot.result?.data) {
        writeFileSync(".verify/dlna-page.png", Buffer.from(shot.result.data, "base64"));
        log("  wrote .verify/dlna-page.png");
      }
      log("  card:", await evaluate(cardText));
    }
  }
}
process.exit(0);
