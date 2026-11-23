// Raw HTTP probe of the DMR control plane: one fresh socket per attempt so a
// failure can be matched against the receiver's own trace lines.
//   node tools/dlna-http-probe.mjs [host] [port] [path] [count]
import { connect } from "node:net";

const host = process.argv[2] ?? "127.0.0.1";
const port = Number(process.argv[3] ?? 8290);
const path = process.argv[4] ?? "/dd.xml";
const count = Number(process.argv[5] ?? 10);

function attempt(index) {
  return new Promise((resolve) => {
    const started = Date.now();
    const socket = connect({ host, port });
    let body = "";
    let settled = false;
    const finish = (outcome, detail = "") => {
      if (settled) return;
      settled = true;
      resolve({ index, ms: Date.now() - started, outcome, detail });
      socket.destroy();
    };
    socket.setTimeout(3000, () => finish("timeout"));
    socket.on("error", (e) => finish("error", e.code ?? e.message));
    socket.on("data", (chunk) => {
      body += chunk.toString("latin1");
      const status = /HTTP\/1\.\d (\d\d\d)/.exec(body)?.[1];
      if (status && /\r\n\r\n/.test(body)) {
        const length = Number(/CONTENT-LENGTH: (\d+)/i.exec(body)?.[1] ?? 0);
        const have = body.length - (body.indexOf("\r\n\r\n") + 4);
        if (have >= length) finish(status, `${have}/${length} bytes`);
      }
    });
    socket.on("close", () => finish("closed", `${body.length} bytes read`));
    socket.on("connect", () =>
      socket.write(`GET ${path} HTTP/1.1\r\nHost: ${host}:${port}\r\nConnection: close\r\n\r\n`)
    );
  });
}

let failures = 0;
for (let i = 0; i < count; i++) {
  const r = await attempt(i);
  if (r.outcome !== "200") failures++;
  console.log(`${String(Date.now()).slice(-8)} #${r.index} ${r.outcome} ${r.detail} (${r.ms}ms)`);
}
console.log(`${count - failures}/${count} got a full 200 reply`);
