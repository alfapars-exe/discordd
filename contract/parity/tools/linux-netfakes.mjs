// Network fakes for linux-texts.mjs, run inside the servers' network
// namespace (a node container started with --network container:<pg>):
//   udp 127.0.0.1:53     a resolver that answers every query NXDOMAIN
//                        (the namespace's resolv.conf names 127.0.0.1)
//   tcp 127.0.0.1:<rst>  reads the first bytes of a request, then resets
//                        the connection (RST, no answer)
// Usage: node linux-netfakes.mjs <rst-port>
import dgram from "node:dgram";
import net from "node:net";

const rstPort = Number(process.argv[2]);
const dns = dgram.createSocket("udp4");
dns.on("message", (msg, rinfo) => {
  if (msg.length < 12) return;
  // Header: same id, QR=1, opcode 0, RD copied, RA=1, RCODE=3; one question
  // (copied), no answers.
  let end = 12;
  while (end < msg.length && msg[end] !== 0) end += msg[end] + 1;
  end += 5;
  const out = Buffer.alloc(end);
  msg.copy(out, 0, 0, end);
  out[2] = 0x80 | (msg[2] & 0x01);
  out[3] = 0x83;
  out.writeUInt16BE(1, 4);
  out.writeUInt16BE(0, 6);
  out.writeUInt16BE(0, 8);
  out.writeUInt16BE(0, 10);
  dns.send(out, rinfo.port, rinfo.address);
});
dns.bind(53, "127.0.0.1", () => console.log("dns ready"));

net.createServer((sock) => {
  sock.once("data", () => sock.resetAndDestroy());
  sock.on("error", () => {});
}).listen(rstPort, "127.0.0.1", () => console.log("rst ready"));
