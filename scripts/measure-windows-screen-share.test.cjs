const { test } = require('node:test');
const assert = require('node:assert/strict');
const { sampleProgress, counterDelta, assertFixtureTransports, summary } = require('./measure-windows-screen-share.cjs');

const client = (frames, extra={}) => ({at:frames*1000/30,inbound:[{id:'inbound',ssrc:1,framesDecoded:frames,freezeCount:0,totalFreezesDuration:0}],
  video:[{id:1,presented:frames,maxGapMs:0}],transport:[{protocol:'udp',throughFixture:true}],...extra});
test('positive cumulative frame counts do not count as post-reconfigure progress',()=>{
  assert.equal(sampleProgress(client(300),client(300)).receiving,false);
  assert.equal(sampleProgress(client(300),client(330)).receiving,true);
  assert.equal(sampleProgress(client(300),client(330,{video:[{id:2,presented:330}]})).receiving,false);
});
test('summaries retain ongoing freeze gaps and tolerate SSRC counter resets',()=>{
  const first=client(30), last=client(30,{at:2000,video:[{id:1,presented:30,maxGapMs:1500}]});
  const result=summary([{clients:[first]},{clients:[last]}],0);
  assert.equal(result.decodedFpsMedian,0);assert.equal(result.presentedFpsMedian,0);assert.equal(result.maxPresentedGapMs,1500);
  last.inbound=[{id:'new',ssrc:2,framesDecoded:1,freezeCount:0}];
  assert.equal(summary([{clients:[first]},{clients:[last]}],0).freezeDelta,0);
});
test('requires every selected media transport to traverse the UDP proxy',()=>{
  assert.doesNotThrow(()=>assertFixtureTransports([client(1)],true));
  assert.throws(()=>assertFixtureTransports([client(1,{transport:[{protocol:'udp',throughFixture:false}]})]),/bypassed/);
  assert.throws(()=>assertFixtureTransports([client(1,{transport:[]})],true),/no measured/);
  assert.doesNotThrow(()=>assertFixtureTransports([client(1,{transport:[]})]));
});
test('phase counters are deltas and never become negative after a reset',()=>{
  assert.deepEqual(counterDelta({deliveredDownstreamBytes:100,overflow:3},{deliveredDownstreamBytes:300,overflow:5}),{deliveredDownstreamBytes:200,overflow:2});
  assert.deepEqual(counterDelta({dropped:2},{dropped:0}),{dropped:0});
});
