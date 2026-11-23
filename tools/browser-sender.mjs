// Browser mirror sender: replays an Annex-B H.264 file over the WebSocket
// channel the extension uses, so the receiver can be driven without a browser.
//   node tools/browser-sender.mjs ws://127.0.0.1:9407/stream?token=123456 out.h264 [--fps 15] [--seconds 20]
import { readFileSync } from "node:fs";

const [url, file, ...flags] = process.argv.slice(2);
if (!url || !file) {
  console.error("usage: browser-sender <ws-url> <annexb-h264> [--fps N] [--seconds N]");
  process.exit(2);
}
const flag = (name, fallback) => {
  const at = flags.indexOf(`--${name}`);
  return at >= 0 ? Number(flags[at + 1]) : fallback;
};
const fps = Math.max(1, flag("fps", 15));
const seconds = flag("seconds", 20);

/** Split Annex-B into access units: everything up to the next VCL NAL (1 or 5). */
function accessUnits(buf) {
  // A NAL ends where the next start code *begins*, so both offsets are needed:
  // cutting at the body of the next NAL would append its start code to this one.
  const marks = [];
  let at = 0;
  while (at + 3 <= buf.length) {
    if (buf[at] !== 0 || buf[at + 1] !== 0) {
      at += 1;
      continue;
    }
    if (buf[at + 2] === 1) {
      marks.push({ code: at, body: at + 3 });
      at += 3;
    } else if (buf[at + 2] === 0 && at + 4 <= buf.length && buf[at + 3] === 1) {
      marks.push({ code: at, body: at + 4 });
      at += 4;
    } else {
      at += 1;
    }
  }
  const nals = [];
  for (let n = 0; n < marks.length; n++) {
    const from = marks[n].body;
    const to = n + 1 < marks.length ? marks[n + 1].code : buf.length;
    if (to > from) nals.push(buf.subarray(from, to));
  }
  const units = [];
  let current = [];
  for (const nal of nals) {
    const type = nal[0] & 0x1f;
    current.push(nal);
    if (type === 1 || type === 5) {
      units.push({ keyframe: type === 5, list: current });
      current = [];
    }
  }
  return units
    .filter((unit) => unit.list.length > 0)
    .map((unit) => ({
      keyframe: unit.keyframe,
      payload: Buffer.concat(
        unit.list.flatMap((nal) => [Buffer.from([0, 0, 0, 1]), nal])
      ),
    }));
}

function header(kind, flagsByte, ptsUs, width, height, length) {
  const h = Buffer.alloc(24);
  h.writeUInt8(kind, 0);
  h.writeUInt8(flagsByte, 1);
  h.writeUInt16LE(0, 2);
  h.writeBigUInt64LE(BigInt(ptsUs), 4);
  h.writeUInt16LE(width, 12);
  h.writeUInt16LE(height, 14);
  h.writeUInt32LE(length, 16);
  return h;
}

const units = accessUnits(readFileSync(file));
console.log(`loaded ${units.length} access units, ${units[0].payload.length} byte first`);
if (process.env.SENDER_PROBE) {
  for (const u of units.slice(0, 3)) {
    const nalTypes = [];
    let at = 0;
    while (at + 4 < u.payload.length) {
      if (u.payload[at] === 0 && u.payload[at + 1] === 0 && u.payload[at + 2] === 0 && u.payload[at + 3] === 1) {
        nalTypes.push(u.payload[at + 4] & 0x1f);
        let end = at + 4;
        while (end + 3 < u.payload.length) {
          if (u.payload[end] === 0 && u.payload[end + 1] === 0 && (u.payload[end + 2] === 1 || (u.payload[end + 2] === 0 && u.payload[end + 3] === 1))) break;
          end += 1;
        }
        at = end;
      } else at += 1;
    }
    console.log(
      `probe key=${u.keyframe} nalTypes=${nalTypes.join(",")} head=${u.payload.subarray(0, 12).toString("hex")} tail=${u.payload.subarray(-8).toString("hex")}`,
    );
  }
  process.exit(0);
}

const socket = new WebSocket(url);
const opened = new Promise((resolve, reject) => {
  setTimeout(() => reject(new Error("open timeout")), 8000);
  socket.addEventListener("open", resolve);
  socket.addEventListener("error", reject);
});
socket.addEventListener("message", (event) => {
  if (typeof event.data === "string") console.log(`< ${event.data.slice(0, 200)}`);
});
socket.addEventListener("close", (event) => console.log(`closed code=${event.code} reason=${event.reason}`));

await opened;
socket.send(JSON.stringify({ type: "hello", width: 1280, height: 720, fps }));
console.log(`connected to ${url}, sending ${fps} fps for ${seconds}s`);

let at = 0;
let sent = 0;
const started = Date.now();
const pump = setInterval(() => {
  if (socket.readyState !== 1) {
    clearInterval(pump);
    return;
  }
  if ((Date.now() - started) / 1000 >= seconds) {
    clearInterval(pump);
    socket.close();
    console.log(`sent ${sent} frames`);
    return;
  }
  const unit = units[at % units.length];
  at++;
  // A wall clock in microseconds: looping the file must never send the
  // decoder a timestamp that runs backwards.
  const ptsUs = Date.now() * 1000;
  const payload = Buffer.concat([
    header(1, (unit.keyframe ? 1 : 0) | 2, ptsUs, 1280, 720, unit.payload.length),
    unit.payload,
  ]);
  socket.send(payload);
  sent++;
}, Math.round(1000 / fps));
