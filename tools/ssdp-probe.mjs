// SSDP control-point probe: does this machine hear the renderer's advertisement?
//   node tools/ssdp-probe.mjs [seconds]
import { createSocket } from "node:dgram";

const seconds = Number(process.argv[2] ?? 3);
const socket = createSocket("udp4");
const seen = new Map();

const probe = (st) => {
  const message = [
    "M-SEARCH * HTTP/1.1",
    "HOST: 239.255.255.250:1900",
    `MAN: "ssdp:discover"`,
    "MX: 2",
    `ST: ${st}`,
    "",
    "",
  ].join("\r\n");
  socket.send(Buffer.from(message), 1900, "239.255.255.250", (error) => {
    if (error) console.error(`M-SEARCH ${st} failed: ${error.message}`);
  });
};

socket.on("message", (buf, rinfo) => {
  const text = buf.toString("latin1");
  const header = (name) => new RegExp(`^${name}:\\s*(.+)$`, "im").exec(text)?.[1]?.trim();
  const key = `${header("USN") ?? "?"}|${header("LOCATION") ?? "?"}`;
  if (seen.has(key)) return;
  seen.set(key, true);
  console.log(
    `${rinfo.address} ST=${header("ST")} CN=${header("CN")} SERVER=${header("SERVER")} LOC=${header("LOCATION")}`
  );
});

probe("ssdp:all");
probe("urn:schemas-upnp-org:device:MediaRenderer:1");
probe("urn:schemas-upnp-org:service:AVTransport:1");
setTimeout(() => {
  console.log(`responses: ${seen.size}`);
  socket.close();
}, seconds * 1000);
