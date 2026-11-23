// Capture console + log entries from a WebView2 CDP target for a few seconds.
//   CDP_PORT=9334 node tools/cdp-console.mjs <seconds> [url-substring]
const seconds = Number(process.argv[2] ?? 8);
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
let id = 0;
const send = (method, params = {}) => {
  id += 1;
  socket.send(JSON.stringify({ id, method, params }));
};
const text = (remote) => {
  if (!remote) return "";
  if (remote.type === "string") return remote.value ?? "";
  if (remote.subtype === "error" || remote.subtype === "assert") {
    return `${remote.description ?? remote.value ?? ""}`;
  }
  return remote.description ?? remote.value ?? remote.unserializableValue ?? JSON.stringify(remote);
};
socket.addEventListener("open", () => {
  send("Runtime.enable");
  send("Log.enable");
});
socket.addEventListener("message", (event) => {
  const message = JSON.parse(event.data);
  if (message.method === "Runtime.consoleAPICalled") {
    const parts = (message.params.args ?? []).map(text).join(" ");
    console.log(`[${message.params.type}] ${parts}`);
  } else if (message.method === "Log.entryAdded") {
    const e = message.params.entry;
    console.log(`[log ${e.level} ${e.source}] ${e.text} ${e.url ?? ""}`);
  } else if (message.method === "Runtime.exceptionThrown") {
    const d = message.params.exceptionDetails;
    console.log(`[exception] ${d.text} ${d.exception?.description ?? ""}`);
  }
});
setTimeout(() => {
  socket.close();
  process.exit(0);
}, seconds * 1000);
