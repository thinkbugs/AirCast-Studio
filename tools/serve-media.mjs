// Static file server with byte ranges, used as the DLNA media source.
//   node tools/serve-media.mjs <port> <file>
import { createServer } from "node:http";
import { statSync, readFileSync } from "node:fs";
import { extname } from "node:path";

const port = Number(process.argv[2] ?? 8300);
const file = process.argv[3];
if (!file) {
  console.error("usage: serve-media <port> <file>");
  process.exit(2);
}
const types = { ".mp4": "video/mp4", ".mkv": "video/x-matroska", ".mp3": "audio/mpeg" };
const size = statSync(file).size;

createServer((req, res) => {
  const range = /bytes=(\d*)-(\d*)/.exec(req.headers.range ?? "");
  const start = range && range[1] ? Number(range[1]) : 0;
  const end = range && range[2] ? Number(range[2]) : size - 1;
  if (start >= size || end >= size || end < start) {
    res.writeHead(416, { "Content-Range": `bytes */${size}` });
    res.end();
    return;
  }
  res.writeHead(range ? 206 : 200, {
    "Content-Type": types[extname(file)] ?? "application/octet-stream",
    "Content-Length": end - start + 1,
    "Accept-Ranges": "bytes",
    ...(range ? { "Content-Range": `bytes ${start}-${end}/${size}` } : {}),
  });
  if (req.method === "HEAD") {
    res.end();
    return;
  }
  res.end(readFileSync(file).subarray(start, end + 1));
  console.log(`${req.method} ${req.url} ${range ? `range ${start}-${end}` : "full"}`);
}).listen(port, () => console.log(`serving ${file} (${size} bytes) on http://127.0.0.1:${port}/media`));
