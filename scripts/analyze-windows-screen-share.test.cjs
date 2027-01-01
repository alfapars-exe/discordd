const {test}=require('node:test');
const assert=require('node:assert/strict');
const {analyzeReport}=require('./analyze-windows-screen-share.cjs');

function phase(name='healthy',seconds=20,{sourceFps=60,decodedFps=60,presentedFps=decodedFps,quality='1080p',wireCodec='video/H264',recoveryAt=0}={}) {
  const size=quality==='1440p'?[2560,1440]:[1920,1080];
  return {name,duration:seconds,samples:Array.from({length:seconds+1},(_,time)=>({elapsedMs:time*1000,boundary:time===0,
    source:{at:time*1000,frames:time*sourceFps,width:size[0],height:size[1],maxGap:20,ongoingGapMs:10},
    clients:[{captures:[{readyState:'live',width:size[0],height:size[1]}]},...[1,2].map(()=>({at:time*1000,documentVisible:'visible',
      transport:[{protocol:'udp',throughFixture:true}],viewport:{devicePixelRatio:1,width:2000,height:1250},
      inbound:[{id:'private-rtc-id',ssrc:123,framesDecoded:Math.max(0,time-recoveryAt)*decodedFps,frameWidth:1920,frameHeight:1080,codec:wireCodec}],
      video:[{id:1,presented:Math.max(0,time-recoveryAt)*presentedFps,width:1920,height:1080,domWidth:1390,domHeight:904,visible:true,paused:false,maxGapMs:20,ongoingGapMs:10}],
    }))] }))};
}
function report(phases=[phase()],extra={}) {return {label:'candidate-h264',quality:'1080p',fps:60,codec:'h264',requestedSeconds:20,completed:true,failures:[],phases,lifecycle:{},...extra};}
function challenges(phases) {
  return phases.flatMap(value=>['recovery','after-2s-outage'].includes(value.name)?[
    {...phase(value.name==='recovery'?'loss3-rtt100':'outage-2s',5),policy:value.name==='recovery'?{loss:0.03}:{outage:true},
      packetCounterDeltas:[{},{},{downstreamBytes:10000,dropped:10,overflow:0,deliveredDownstreamBytes:value.name==='recovery'?9000:0}]},value]:[value]);
}
const healthyOnly={minHealthySeconds:20,requireRecovery:false,requireLifecycle:false};

test('healthy acceptance requires real source, decoded and presented progress, resolution and duration',()=>{
  const analysis=analyzeReport(report(),healthyOnly);
  assert.equal(analysis.status,'accepted');
  assert.equal(analysis.healthy[0].viewers[0].metrics.decodedFps,60);
  assert.equal(analyzeReport(report()).status,'inconclusive');
  assert.ok(analyzeReport(report()).healthy[0].viewers[0].reasons.includes('healthy_observation_too_short'));
});
test('a source bottleneck or insufficient source resolution invalidates performance evidence',()=>{
  const slow=analyzeReport(report([phase('healthy',20,{sourceFps:30,decodedFps:30})]),healthyOnly);
  assert.equal(slow.status,'inconclusive');
  assert.ok(slow.healthy[0].source.reasons.includes('source_fps_bottleneck'));
  const clipped=report([phase('healthy',20,{quality:'1440p'})],{quality:'1440p'});
  for(const sample of clipped.phases[0].samples) {sample.source.width=2544;sample.source.height=1353;}
  assert.equal(analyzeReport(clipped,healthyOnly).status,'inconclusive');
  const stalled=report();stalled.phases[0].samples[10].source.maxGap=600;
  assert.equal(analyzeReport(stalled,healthyOnly).status,'inconclusive');
});
test('a visible healthy presentation freeze over500ms rejects even if total FPS recovers',()=>{
  const input=report();input.phases[0].samples[10].clients[1].video[0].maxGapMs=501;
  const analysis=analyzeReport(input,healthyOnly);
  assert.equal(analysis.status,'rejected');
  assert.ok(analysis.healthy[0].viewers[0].reasons.includes('healthy_presentation_freeze_over_limit'));
});
test('missing phase/baseline and missing stats never become vacuous success',()=>{
  assert.equal(analyzeReport(report([]),healthyOnly).status,'inconclusive');
  const single=phase();single.samples=single.samples.slice(0,1);
  assert.equal(analyzeReport(report([single]),healthyOnly).status,'inconclusive');
  const missing=report();for(const sample of missing.phases[0].samples)sample.clients[1].inbound=[];
  assert.equal(analyzeReport(missing,healthyOnly).status,'inconclusive');
  const noProgress=analyzeReport(report([phase('healthy',20,{decodedFps:0,presentedFps:0})]),healthyOnly);
  assert.equal(noProgress.status,'rejected');
});
test('does not confuse viewport-appropriate old30FPS layer with unexplained decoder failure',()=>{
  const old=analyzeReport(report([phase('healthy',20,{quality:'1440p',decodedFps:30})],{label:'baseline-h264',quality:'1440p'}),healthyOnly);
  assert.equal(old.status,'rejected');
  const viewer=old.healthy[0].viewers[0];
  assert.deepEqual(viewer.metrics.layer.expectedLayer,{width:1920,height:1080,fps:30,kind:'lower'});
  assert.ok(viewer.reasons.includes('configured_lower_layer_fps_cap'));
  assert.ok(!viewer.reasons.includes('healthy_resolution_below_viewport'));
  const next=report([phase('healthy',20,{quality:'1440p'})],{quality:'1440p'});
  for(const sample of next.phases[0].samples)for(const client of sample.clients.slice(1)) {client.inbound[0].frameWidth=2560;client.inbound[0].frameHeight=1440;}
  const upgraded=analyzeReport(next,healthyOnly);
  assert.equal(upgraded.status,'accepted');
  assert.equal(upgraded.healthy[0].viewers[0].metrics.layer.expectedLayer.height,1440);
});
test('wire backup codec is recorded without relabeling it VP9 or granting60FPS acceptance',()=>{
  const input=report([phase('healthy',20,{decodedFps:30,wireCodec:'video/H264'})],{codec:'vp9'});
  const analysis=analyzeReport(input,healthyOnly),viewer=analysis.healthy[0].viewers[0];
  assert.equal(analysis.status,'rejected');
  assert.equal(viewer.metrics.layer.compatibilityCodec,true);
  assert.ok(viewer.reasons.includes('compatibility_codec_fps_cap'));
});
test('candidateVP9 models the bounded RID ladder without relaxing actual viewport or FPS acceptance',()=>{
  for(const [domWidth,expectedHeight] of [[600,360],[1000,720],[1390,1440]]) {
    const input=report([phase('healthy',20,{quality:'1440p',wireCodec:'video/VP9'})],{quality:'1440p',codec:'vp9'});
    for(const sample of input.phases[0].samples)for(const client of sample.clients.slice(1))client.video[0].domWidth=domWidth;
    const analysis=analyzeReport(input,healthyOnly);
    assert.equal(analysis.healthy[0].viewers[0].metrics.layer.expectedLayer.height,expectedHeight);
    assert.equal(analysis.status,'accepted');
    for(const sample of input.phases[0].samples)for(const client of sample.clients.slice(1)) {
      client.video[0].width=320;client.video[0].height=180;
    }
    assert.equal(analyzeReport(input,healthyOnly).status,'rejected');
  }
  const slow=report([phase('healthy',20,{quality:'1440p',wireCodec:'video/VP9',decodedFps:30})],{quality:'1440p',codec:'vp9'});
  assert.equal(analyzeReport(slow,healthyOnly).status,'rejected');
});
test('stale high-resolution RTP rows cannot accept a presenting low-resolution layer',()=>{
  const input=report();
  for(const sample of input.phases[0].samples)for(const client of sample.clients.slice(1)) {
    client.inbound.push({...client.inbound[0],id:'stale-high-ssrc',ssrc:456,framesDecoded:100});
    client.inbound[0].frameWidth=640;client.inbound[0].frameHeight=360;
    client.video[0].width=640;client.video[0].height=360;
  }
  const analysis=analyzeReport(input,healthyOnly);
  assert.equal(analysis.status,'rejected');
  assert.ok(analysis.healthy[0].viewers[0].reasons.includes('healthy_resolution_below_viewport'));
  for(const sample of input.phases[0].samples)delete sample.clients[1].video[0].width;
  assert.equal(analyzeReport(input,healthyOnly).healthy[0].viewers[0].status,'inconclusive');
});
test('recovery requires sustained actual frame progress within15seconds',()=>{
  const phases=[phase(),phase('recovery',30,{recoveryAt:8}),phase('after-2s-outage',30,{recoveryAt:10})];
  const recovered=analyzeReport(report(challenges(phases)),{...healthyOnly,requireRecovery:true});
  assert.equal(recovered.status,'accepted');
  assert.equal(recovered.recovery.phases[0].viewers[0].metrics.recoveryObservedByMs,9000);
  const late=analyzeReport(report(challenges([phase(),phase('recovery',30,{recoveryAt:20}),phase('after-2s-outage',30,{recoveryAt:30})])),{...healthyOnly,requireRecovery:true});
  assert.equal(late.status,'rejected');
  assert.ok(late.recovery.phases[0].viewers[0].reasons.includes('recovery_exceeded_deadline'));
  assert.ok(late.recovery.phases[1].viewers[0].reasons.includes('did_not_recover_by_deadline'));
});
test('short or source-limited recovery is inconclusive, not a product failure claim',()=>{
  const short=analyzeReport(report(challenges([phase(),phase('recovery',10,{recoveryAt:30})])),{...healthyOnly,requireRecovery:true});
  assert.equal(short.status,'inconclusive');
  const unavailable=analyzeReport(report(challenges([phase(),phase('recovery',30,{sourceFps:10,decodedFps:10})])),{...healthyOnly,requireRecovery:true});
  assert.equal(unavailable.recovery.phases[0].viewers[0].status,'inconclusive');
});
test('a long bandwidth presentation freeze rejects despite healthy baseline and successful recovery',()=>{
  const bandwidth=phase('bandwidth-2mbps-loss1-rtt100',30);
  bandwidth.policy={kbps:2000,loss:0.01};
  for(const sample of bandwidth.samples) {
    const viewer=sample.clients[2];
    viewer.inbound[0].framesDecoded=0;viewer.video[0].presented=0;
    viewer.video[0].ongoingGapMs=sample.elapsedMs;viewer.video[0].maxGapMs=sample.elapsedMs;
  }
  const input=report(challenges([phase(),bandwidth,phase('recovery',30),phase('after-2s-outage',30)]));
  const analysis=analyzeReport(input,{...healthyOnly,requireRecovery:true});
  assert.equal(analysis.healthy[0].status,'accepted');
  assert.equal(analysis.recovery.status,'accepted');
  assert.equal(analysis.status,'rejected');
  assert.ok(analysis.impairmentContinuity.phases[0].viewer.reasons.includes('impairment_presentation_freeze_over_limit'));
});
test('adaptive720p30 and loss-reduced22FPS pass continuity without a strict27FPS floor',()=>{
  for(const fps of [30,22]) {
    const bandwidth=phase('bandwidth-2mbps-loss1-rtt100',30);
    bandwidth.policy=fps===30?{kbps:2000,loss:0.01}:{loss:0.03};
    for(const sample of bandwidth.samples) {
      const viewer=sample.clients[2],time=sample.elapsedMs/1000;
      viewer.inbound[0].framesDecoded=time*fps;viewer.video[0].presented=time*fps;
      viewer.inbound[0].frameWidth=1280;viewer.inbound[0].frameHeight=720;
      viewer.video[0].width=1280;viewer.video[0].height=720;viewer.video[0].maxGapMs=404;
    }
    const analysis=analyzeReport(report([phase(),bandwidth]),healthyOnly);
    assert.equal(analysis.status,'accepted');
    assert.equal(analysis.impairmentContinuity.phases[0].viewer.metrics.presentedFpsMedian,fps);
    assert.equal(analysis.impairmentContinuity.phases[0].viewer.metrics.lowerLayerFpsTarget,30);
  }
});
test('impairment continuity needs a valid source, healthy control and observed target baselines',()=>{
  const bandwidth=phase('bandwidth-2mbps-loss1-rtt100',30);
  bandwidth.policy={kbps:2000};
  const input=report([phase(),bandwidth]);
  for(const sample of bandwidth.samples)sample.clients[1].video[0].maxGapMs=900;
  assert.equal(analyzeReport(input,healthyOnly).impairmentContinuity.status,'inconclusive');
  for(const sample of bandwidth.samples)sample.clients[1].video[0].maxGapMs=20;
  delete bandwidth.samples[10].clients[2].video[0].presented;
  assert.equal(analyzeReport(input,healthyOnly).impairmentContinuity.status,'inconclusive');
  bandwidth.samples[10].clients[2].video[0].presented=600;
  bandwidth.samples[10].source.maxGap=900;
  assert.equal(analyzeReport(input,healthyOnly).impairmentContinuity.status,'inconclusive');
});
test('consent accepts exact-session resume and rejects silently watched new broadcasts',()=>{
  const input=report([phase(),phase('reconfigure',5),phase('viewer-resumed',5)]);input.lifecycle={reconfigure:{receiving:true,decoded:60,presented:60,publicationChanged:true,sessionPreserved:true},
    newBroadcast:{publications:[{source:'screen_share',subscribed:false}],receiving:false,freshWatchRequired:true,newSession:true},resume:{receiving:true,decoded:60,presented:60},
    minimizedWindow:{minimized:true},restoredWindow:{minimized:false,visible:true}};
  assert.equal(analyzeReport(input,{...healthyOnly,requireLifecycle:true}).status,'accepted');
  input.lifecycle.newBroadcast.receiving=true;
  assert.equal(analyzeReport(input,{...healthyOnly,requireLifecycle:true}).status,'rejected');
});
test('resume progress requires observed native minimize and visible restoration',()=>{
  const input=report([phase(),phase('viewer-resumed',5)]);
  input.lifecycle={resume:{receiving:true,decoded:60,presented:60}};
  const check=()=>analyzeReport(input,healthyOnly).lifecycle.checks.resume;
  assert.equal(check().status,'inconclusive');
  assert.ok(check().reasons.includes('missing_native_minimize_restore_evidence'));
  input.lifecycle.minimizedWindow={minimized:false};
  input.lifecycle.restoredWindow={minimized:false,visible:true};
  assert.equal(check().status,'rejected');
  input.lifecycle.minimizedWindow.minimized=true;
  input.lifecycle.restoredWindow.minimized=true;
  assert.equal(check().status,'rejected');
  input.lifecycle.restoredWindow.minimized=false;
  input.lifecycle.restoredWindow.visible=false;
  assert.equal(check().status,'rejected');
  input.lifecycle.restoredWindow.visible=true;
  assert.equal(check().status,'accepted');
});
test('a recovery label without evidence of actual packet impairment is inconclusive',()=>{
  const analysis=analyzeReport(report([phase(),phase('recovery',30)]),{...healthyOnly,requireRecovery:true});
  assert.equal(analysis.recovery.phases[0].viewers[0].status,'inconclusive');
  assert.ok(analysis.recovery.phases[0].viewers[0].reasons.includes('unverified_actual_media_impairment'));
});
test('intentional static content ignores zero source FPS but requires recent non-poor diagnostic grades',()=>{
  const stationary=phase('static-screen',10,{sourceFps:0,decodedFps:0});
  const recent=[{direction:'receiver',ageMs:6000,grade:'poor',fps:0},{direction:'receiver',ageMs:4000,grade:'good',fps:0},{direction:'receiver',ageMs:1000,grade:'good',fps:1}];
  stationary.productDiagnostics=[[],structuredClone(recent),structuredClone(recent)];
  const input=report([phase(),stationary]);
  assert.equal(analyzeReport(input,healthyOnly).status,'accepted');
  stationary.productDiagnostics[2][2].grade='poor';
  assert.equal(analyzeReport(input,healthyOnly).status,'rejected');
  delete stationary.productDiagnostics;
  assert.equal(analyzeReport(input,healthyOnly).status,'inconclusive');
});
test('absent or source-limited lifecycle samples cannot establish a playback regression',()=>{
  const input=report([phase(),phase('reconfigure',5,{sourceFps:0,decodedFps:0})]);
  input.lifecycle={reconfigure:{receiving:false,decoded:0,presented:0,sessionPreserved:true}};
  assert.equal(analyzeReport(input,{...healthyOnly,requireLifecycle:true}).lifecycle.checks.reconfigure.status,'inconclusive');
});
test('analyzed output excludes raw identifiers, addresses, credentials and failure text',()=>{
  const input=report();input.secret='private-token';input.failures=[{message:'private-token'}];
  for(const sample of input.phases[0].samples)sample.clients[1].transport[0].address='192.0.2.123';
  const text=JSON.stringify(analyzeReport(input,{...healthyOnly,unusedSecret:'private-token'}));
  for(const value of ['private-token','private-rtc-id','192.0.2.123','"ssrc"'])assert.ok(!text.includes(value));
  assert.equal(JSON.parse(text).status,'inconclusive');
});
