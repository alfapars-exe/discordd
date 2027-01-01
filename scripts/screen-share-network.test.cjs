const { test } = require('node:test');
const assert = require('node:assert/strict');
const dgram = require('node:dgram');
const { createMediaLink } = require('./screen-share-network.cjs');
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(predicate) {
  const deadline = Date.now() + 3000;
  while (!predicate()) { if (Date.now() > deadline) throw Error('UDP test timed out'); await wait(10); }
}

test('impairment affects only its own loopback media link and clears queued packets on recovery', async () => {
  const echo = dgram.createSocket('udp4');
  await new Promise(resolve => echo.bind(0, '127.0.0.1', resolve));
  echo.on('message', (packet, peer) => echo.send(packet, peer.port, peer.address));
  const links = await Promise.all([createMediaLink(echo.address().port), createMediaLink(echo.address().port)]);
  const clients = [dgram.createSocket('udp4'), dgram.createSocket('udp4')];
  const received = [[], []];
  clients.forEach((client, index) => client.on('message', data => received[index].push(data.toString())));
  try {
    links[0].setPolicy({ outage: true });
    clients.forEach((client, index) => client.send('hello', links[index].port, '127.0.0.1'));
    await until(()=>received[1].length===1 && links[0].counters().dropped===1);
    assert.deepEqual(received, [[], ['hello']]);
    links[0].setPolicy({ rttMs: 400 });
    clients[0].send('stale', links[0].port, '127.0.0.1');
    await until(()=>links[0].counters().upstream===2);
    links[0].setPolicy();
    clients[0].send('recovered', links[0].port, '127.0.0.1');
    await until(()=>received[0].includes('recovered'));
    await wait(220);
    assert.deepEqual(received[0], ['recovered']);
    assert.equal(links[0].counters().dropped, 1);
    assert.equal(links[0].counters().droppedBytes, Buffer.byteLength('hello'));
    assert.equal(links[0].counters().cancelled, 1);
    assert.equal(links[0].counters().cancelledBytes, Buffer.byteLength('stale'));
    assert.equal(links[0].counters().deliveredDownstreamBytes, Buffer.byteLength('recovered'));
    assert.equal(links[1].counters().deliveredUpstreamBytes, Buffer.byteLength('hello'));
  } finally { links.forEach(link => link.close()); clients.forEach(client => client.close()); echo.close(); }
});

test('bandwidth shaping bounds actual delivered downstream bytes and records queue drops', async () => {
  const echo = dgram.createSocket('udp4');
  await new Promise(resolve=>echo.bind(0,'127.0.0.1',resolve));
  echo.on('message',(packet,peer)=>echo.send(packet,peer.port,peer.address));
  const link=await createMediaLink(echo.address().port), client=dgram.createSocket('udp4');
  let bytes=0; client.on('message',packet=>{bytes+=packet.length;});
  try {
    link.setPolicy({kbps:200});
    for(let index=0;index<50;index++) client.send(Buffer.alloc(1000),link.port,'127.0.0.1');
    await until(()=>link.counters().downstream>=40);
    await wait(400);
    const counters=link.counters();
    assert.ok(counters.overflow>0);
    assert.equal(counters.overflowBytes,counters.overflow*1000);
    assert.equal(counters.deliveredDownstreamBytes,bytes);
    assert.ok(bytes>0 && bytes<=8000, `finite250ms queue delivered ${bytes} bytes`);
    assert.equal(counters.sendErrors,0);
  } finally {link.close();client.close();echo.close();}
});
