// Minimal CDP caller for a WebView2 started with
// --remote-debugging-port (passed through WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS).
//   CDP_PORT=9333 node tools/cdp-eval.mjs "<expression>" [url-substring]
const expression = process.argv[2];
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
const done = new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error("CDP timeout")), 30000);
  socket.addEventListener("open", () => {
    socket.send(
      JSON.stringify({
        id: 1,
        method: "Runtime.evaluate",
        params: { expression, awaitPromise: true, returnByValue: true },
      }),
    );
  });
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.id !== 1) return;
    clearTimeout(timer);
    resolve(message.result);
    socket.close();
  });
  socket.addEventListener("error", (error) => reject(error));
});
const result = await done;
console.log(JSON.stringify(result, null, 2));
