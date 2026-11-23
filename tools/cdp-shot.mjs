// Capture one WebView2 window through CDP.
//   CDP_PORT=9333 node tools/cdp-shot.mjs out.png [url-substring]
import { writeFileSync } from "node:fs";

const output = process.argv[2] ?? "shot.png";
const match = process.argv[3];
const port = process.env.CDP_PORT ?? "9333";
const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
const pages = targets.filter((target) => target.type === "page");
const page = match ? pages.find((target) => target.url.includes(match)) : pages[0];
if (!page) {
  console.error(`no page target for ${match ?? "any"}; have: ${pages.map((p) => p.url).join(", ")}`);
  process.exit(1);
}
const socket = new WebSocket(page.webSocketDebuggerUrl);
const capture = new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error("CDP timeout")), 15000);
  socket.addEventListener("open", () => {
    socket.send(JSON.stringify({ id: 1, method: "Page.captureScreenshot", params: { format: "png" } }));
  });
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.id !== 1) return;
    clearTimeout(timer);
    resolve(message.result?.data ?? "");
    socket.close();
  });
  socket.addEventListener("error", reject);
});
const data = await capture;
if (!data) {
  console.error("empty screenshot");
  process.exit(1);
}
writeFileSync(output, Buffer.from(data, "base64"));
console.log(`${page.url} -> ${output} ${Buffer.from(data, "base64").length} bytes`);
