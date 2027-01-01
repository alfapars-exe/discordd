'use strict';
const dgram = require('node:dgram');
const { performance } = require('node:perf_hooks');
const { networkInterfaces } = require('node:os');

/** Host-local SRTP/ICE packet impairment. No media payloads are inspected or logged. */
async function createMediaLink(targetPort, bindAddress = '127.0.0.1') {
  if (!Number.isInteger(targetPort) || targetPort < 1024 || targetPort > 65535) throw Error('Invalid fixture UDP port');
  if (bindAddress !== '127.0.0.1' && !Object.values(networkInterfaces()).flat().some(item => item?.family === 'IPv4' && item.address === bindAddress)) throw Error('Proxy must bind this host');
  const front = dgram.createSocket('udp4');
  const peers = new Map();
  const timers = new Map();
  const counters = { upstream: 0, downstream: 0, upstreamBytes: 0, downstreamBytes: 0,
    deliveredUpstream: 0, deliveredDownstream: 0, deliveredUpstreamBytes: 0, deliveredDownstreamBytes: 0,
    dropped: 0, droppedBytes: 0, overflow: 0, overflowBytes: 0, cancelled: 0, cancelledBytes: 0, sendErrors: 0 };
  let closed = false, policy = {}, nextSend = 0, sequence = 0, generation = 0;
  for (const socket of [front]) {
    await new Promise((resolve, reject) => { socket.once('error', reject); socket.bind(0, bindAddress, resolve); });
    socket.on('error', () => {});
  }
  function send(socket, packet, port, upstream, address = '127.0.0.1') {
    if (closed) return;
    const now = performance.now();
    const ticket = generation;
    const loss = policy.loss || 0;
    if (policy.outage || (loss && (++sequence * 0.618033988749895) % 1 < loss)) { counters.dropped++; counters.droppedBytes += packet.length; return; }
    let at = now + (policy.rttMs || 0) / 2;
    if (!upstream && policy.kbps) {
      at = Math.max(at, nextSend);
      nextSend = at + packet.length * 8 / policy.kbps;
      // Finite queue: congestion drops packets instead of accumulating seconds of delay.
      if (nextSend - now > 250) { nextSend = at; counters.overflow++; counters.overflowBytes += packet.length; return; }
    }
    const deliver = () => {
      if (!closed && ticket === generation) socket.send(packet, port, address, error => {
        if (error) { counters.sendErrors++; return; }
        const key = upstream ? 'deliveredUpstream' : 'deliveredDownstream';
        counters[key]++; counters[`${key}Bytes`] += packet.length;
      });
    };
    if (at <= now) deliver();
    else { const timer = setTimeout(() => { timers.delete(timer); deliver(); }, at - now); timers.set(timer, packet.length); }
  }
  front.on('message', (packet, remote) => {
    if (remote.address !== bindAddress && remote.address !== '127.0.0.1') return;
    // Listener is loopback-bound. Chromium may still bind its local socket to
    // an interface address; replies must use the observed source, not 127.0.0.1.
    const peer = remote.port, peerKey = `${remote.address}:${peer}`;
    let back = peers.get(peerKey);
    if (!back) {
      if (peers.size >= 32) return;
      back = dgram.createSocket('udp4'); back.on('error', () => {});
      back.on('message', (reply, source) => {
        if (source.address !== '127.0.0.1' || source.port !== targetPort) return;
        counters.downstream++; counters.downstreamBytes += reply.length; send(front, reply, peer, false, remote.address);
      });
      peers.set(peerKey, back);
    }
    counters.upstream++; counters.upstreamBytes += packet.length;
    send(back, packet, targetPort, true);
  });
  return {
    address: bindAddress,
    port: front.address().port,
    setPolicy(next = {}) {
      if ((next.loss !== undefined && (!Number.isFinite(next.loss) || next.loss < 0 || next.loss > 1)) ||
          (next.kbps !== undefined && (!Number.isFinite(next.kbps) || next.kbps <= 0)) ||
          (next.rttMs !== undefined && (!Number.isFinite(next.rttMs) || next.rttMs < 0))) throw Error('Invalid impairment');
      policy = { ...next }; generation++; nextSend = 0;
      for (const [timer, bytes] of timers) { clearTimeout(timer); counters.cancelled++; counters.cancelledBytes += bytes; } timers.clear();
    },
    counters() { return { ...counters }; },
    close() { if (closed) return; closed = true; for (const timer of timers.keys()) clearTimeout(timer); timers.clear(); front.close(); for (const socket of peers.values()) { try { socket.close(); } catch {} } peers.clear(); },
  };
}
module.exports = { createMediaLink };
