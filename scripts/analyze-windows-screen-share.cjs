'use strict';

/** Analyze captured evidence, not the harness's `completed` flag.
 * Full acceptance defaults to a 15-minute healthy run, recovery and consent
 * evidence. --healthy-only narrows acceptance explicitly; short smoke runs need
 * --min-healthy-seconds. Output contains metrics, never raw RTC IDs or addresses.
 */
const DEFAULTS = Object.freeze({ minHealthySeconds: 900, fpsRatio: 0.9, maxFreezeMs: 500,
  maxImpairmentFreezeMs: 3000,
  recoveryDeadlineMs: 15_000, recoveryWindowMs: 2_000, dimensionTolerance: 0.02,
  requireRecovery: true, requireLifecycle: true, policy: 'auto' });
const SIZE = { '720p': [1280, 720], '1080p': [1920, 1080], '1440p': [2560, 1440] };
const CODECS = new Set(['video/H264', 'video/VP9', 'video/VP8', 'video/AV1']);
const finite = value => typeof value === 'number' && Number.isFinite(value);
const positive = value => finite(value) && value > 0;
const list = value => Array.isArray(value) ? value : [];
const result = (status, reasons = [], metrics = {}) => ({ status, reasons: [...new Set(reasons)], metrics });
const combine = values => values.some(value => value.status === 'rejected') ? 'rejected'
  : !values.length || values.some(value => value.status !== 'accepted') ? 'inconclusive' : 'accepted';
const percentile = (values, fraction) => values.length ? [...values].sort((a,b)=>a-b)[Math.min(values.length-1, Math.floor(values.length*fraction))] : null;
const safeName = value => typeof value === 'string' && /^[\w.-]{1,100}$/.test(value) ? value : null;
function resolvedOptions(options) {
  const config = Object.fromEntries(Object.keys(DEFAULTS).map(key=>[key,Object.hasOwn(options,key)?options[key]:DEFAULTS[key]]));
  if (!positive(config.minHealthySeconds) || !['auto', 'baseline', 'candidate'].includes(config.policy)
    || !positive(config.fpsRatio)||config.fpsRatio>1||!finite(config.maxFreezeMs)||config.maxFreezeMs<0
    || !positive(config.maxImpairmentFreezeMs)||!positive(config.recoveryDeadlineMs)||!positive(config.recoveryWindowMs)||!finite(config.dimensionTolerance)||config.dimensionTolerance<0||config.dimensionTolerance>=1
    || typeof config.requireRecovery!=='boolean'||typeof config.requireLifecycle!=='boolean') throw Error('Invalid analysis options');
  return config;
}
function policyFor(report, config) {
  if (config.policy !== 'auto') return config.policy;
  if (/^baseline(?:-|$)/.test(report.label || '')) return 'baseline';
  if (/^candidate(?:-|$)/.test(report.label || '')) return 'candidate';
  return 'unknown';
}
function coherentSamples(phase) {
  const samples = list(phase?.samples);
  if (samples.length < 2) return false;
  return samples.every((sample,index)=>finite(sample.elapsedMs) && (!index || sample.elapsedMs > samples[index-1].elapsedMs));
}
function sourceInterval(before, after, requested, size, config) {
  const a=before?.source, b=after?.source;
  if (!a || !b || !positive(b.at-a.at) || !finite(a.frames) || !finite(b.frames) || b.frames<a.frames) return null;
  const fps=(b.frames-a.frames)*1000/(b.at-a.at);
  const dimensionsOk=!!size && [a,b].every(value=>positive(value.width)&&positive(value.height)
    && value.width>=size[0]*(1-config.dimensionTolerance) && value.height>=size[1]*(1-config.dimensionTolerance));
  return { fps, durationMs:b.at-a.at, dimensionsOk,
    available: dimensionsOk && fps>=requested*config.fpsRatio && (b.ongoingGapMs ?? Infinity)<=config.maxFreezeMs };
}
function sourceEvidence(phase, report, config) {
  if (!coherentSamples(phase)) return result('inconclusive',['missing_source_baseline']);
  const intervals=[], reasons=[], samples=phase.samples, size=SIZE[report.quality];
  for(let index=1;index<samples.length;index++) {
    const interval=sourceInterval(samples[index-1],samples[index],report.fps,size,config);
    if(!interval) {reasons.push('missing_or_reset_source_counters');continue;}
    intervals.push(interval);
    if(!interval.dimensionsOk) reasons.push('source_resolution_below_request');
    if(interval.fps<report.fps*config.fpsRatio) reasons.push('source_fps_bottleneck');
    if(samples[index].elapsedMs-samples[index-1].elapsedMs>3000) reasons.push('sampling_gap');
  }
  const sourceGaps=samples.map(sample=>Math.max(sample.source?.maxGap ?? Infinity,sample.source?.ongoingGapMs ?? Infinity));
  if(Math.max(...sourceGaps)>config.maxFreezeMs) reasons.push('source_stall');
  if(samples.some(sample=>!list(sample.clients?.[0]?.captures).some(capture=>capture.readyState==='live'
    && capture.width>=size?.[0]*(1-config.dimensionTolerance) && capture.height>=size?.[1]*(1-config.dimensionTolerance)))) reasons.push('capture_resolution_unverified');
  if(!positive(report.fps) || !size) reasons.push('missing_requested_profile');
  const duration=intervals.reduce((sum,value)=>sum+value.durationMs,0);
  return result(reasons.length?'inconclusive':'accepted',reasons,{ samples:samples.length,
    fps:duration?intervals.reduce((sum,value)=>sum+value.fps*value.durationMs,0)/duration:null,
    fpsP10:percentile(intervals.map(value=>value.fps),0.1), maxGapMs:Number.isFinite(Math.max(...sourceGaps))?Math.max(...sourceGaps):null,
    dimensions:samples.at(-1).source?[samples.at(-1).source.width,samples.at(-1).source.height]:null });
}
function increment(before, after, field) {
  if(!finite(before?.[field]) || !finite(after?.[field]) || after[field]<before[field]) return null;
  return after[field]-before[field];
}
function viewerInterval(before,after,index) {
  const a=before?.clients?.[index],b=after?.clients?.[index];
  if(!a || !b || !positive(b.at-a.at)) return null;
  const dt=b.at-a.at;
  const decoded=list(b.inbound).map(row=>{
    const previous=list(a.inbound).find(old=>old.id===row.id && old.ssrc===row.ssrc);
    return increment(previous,row,'framesDecoded');
  }).filter(value=>value!==null);
  const presented=list(b.video).map(row=>increment(list(a.video).find(old=>old.id===row.id),row,'presented')).filter(value=>value!==null);
  return { durationMs:dt, decodedFps:decoded.length?Math.max(...decoded)*1000/dt:null,
    presentedFps:presented.length?Math.max(...presented)*1000/dt:null };
}
function presentingVideo(sample,index) {
  return list(sample?.clients?.[index]?.video).filter(video=>video.visible===true && !video.paused && positive(video.domWidth)&&positive(video.domHeight))
    .sort((a,b)=>b.domWidth*b.domHeight-a.domWidth*a.domHeight)[0];
}
function requiredDimensions(sample,index) {
  const client=sample?.clients?.[index],source=sample?.source;
  const view=presentingVideo(sample,index);
  const dpr=client?.viewport?.devicePixelRatio;
  if(!view || !positive(dpr) || !positive(source?.width) || !positive(source?.height)) return null;
  const scale=Math.min(1,view.domWidth*dpr/source.width,view.domHeight*dpr/source.height);
  return { width:source.width*scale,height:source.height*scale,domWidth:view.domWidth,domHeight:view.domHeight,dpr };
}
function resolutionAdequate(sample,index,config) {
  const demand=requiredDimensions(sample,index);
  if(!demand) return null;
  // Old inbound SSRCs can retain high dimensions after a layer change. Judge
  // the visible element's actual video dimensions, not any historical RTP row.
  const video=presentingVideo(sample,index);
  if(!positive(video?.width)||!positive(video?.height)) return null;
  return video.width>=demand.width*(1-config.dimensionTolerance)
    && video.height>=demand.height*(1-config.dimensionTolerance);
}
function configuredLayers(report,policy,wireCodec) {
  const size=SIZE[report.quality];
  if(!size || !positive(report.fps)) return [];
  if(wireCodec==='video/H264' && report.codec==='vp9') return [{width:size[0],height:size[1],fps:Math.min(report.fps,30),kind:'compatibility-codec'}];
  // Final candidate VP9 motion uses explicit L1T3 RID simulcast on a supported
  // SFU, with the same bounded lower layers as H264. This describes requested
  // policy; acceptance still uses actual presentation dimensions and FPS.
  if(wireCodec!=='video/H264' && !(wireCodec==='video/VP9' && policy==='candidate')) return [{width:size[0],height:size[1],fps:report.fps,kind:'primary'}];
  const lower=report.quality==='720p'?[[640,360,30]]
    : report.quality==='1440p' && policy==='baseline'?[[1280,720,15],[1920,1080,30]]:[[640,360,30],[1280,720,30]];
  return [...lower.map(([width,height,fps])=>({width,height,fps:Math.min(fps,report.fps),kind:'lower'})),
    {width:size[0],height:size[1],fps:report.fps,kind:'primary'}];
}
function layerEvidence(phase,index,report,policy,config) {
  const last=list(phase?.samples).at(-1), demand=requiredDimensions(last,index);
  const rows=list(last?.clients?.[index]?.inbound);
  const codecs=[...new Set(rows.map(row=>row.codec).filter(codec=>CODECS.has(codec)))];
  const wireCodec=codecs.length===1?codecs[0]:null;
  const layers=policy==='unknown'?[]:configuredLayers(report,policy,wireCodec);
  const expected=demand?layers.find(layer=>layer.width>=demand.width*(1-config.dimensionTolerance)&&layer.height>=demand.height*(1-config.dimensionTolerance)):undefined;
  return { policy, requestedCodec:report.codec==='vp9'?'video/VP9':report.codec==='h264'?'video/H264':null,
    observedCodecs:codecs, compatibilityCodec:report.codec==='vp9'&&wireCodec==='video/H264',
    viewport:demand, expectedLayer:expected??null,
    observedDimensions:rows.filter(row=>positive(row.frameWidth)&&positive(row.frameHeight)).map(row=>[row.frameWidth,row.frameHeight]),
    configuredFpsBelowRequest:expected?expected.fps<report.fps:null };
}
function transportEvidence(phase,index) {
  const snapshots=list(phase?.samples).map(sample=>list(sample.clients?.[index]?.transport));
  if(!snapshots.length || snapshots.some(rows=>!rows.length)) return result('inconclusive',['missing_media_transport']);
  if(snapshots.some(rows=>rows.some(row=>row.protocol!=='udp'||row.throughFixture!==true))) return result('inconclusive',['media_fixture_bypassed']);
  return result('accepted');
}
function healthyViewer(phase,index,report,config,source,policy) {
  const layer=layerEvidence(phase,index,report,policy,config), samples=list(phase?.samples), reasons=[];
  if(!coherentSamples(phase)) return result('inconclusive',['missing_viewer_baseline'],{layer});
  const transport=transportEvidence(phase,index);
  const intervals=samples.slice(1).map((sample,i)=>viewerInterval(samples[i],sample,index));
  const known=intervals.filter(interval=>interval && interval.decodedFps!==null && interval.presentedFps!==null);
  const fps=known.map(interval=>interval.decodedFps),presented=known.map(interval=>interval.presentedFps);
  const total=known.reduce((sum,value)=>sum+value.durationMs,0);
  const decodedFps=total?known.reduce((sum,value)=>sum+value.decodedFps*value.durationMs,0)/total:null;
  const presentedFps=total?known.reduce((sum,value)=>sum+value.presentedFps*value.durationMs,0)/total:null;
  const gaps=samples.flatMap(sample=>list(sample.clients?.[index]?.video).map(video=>Math.max(video.maxGapMs??NaN,video.ongoingGapMs??NaN)));
  const maxGapMs=gaps.length&&gaps.every(finite)?Math.max(...gaps):null;
  const metrics={ decodedFps,decodedFpsP10:percentile(fps,0.1),presentedFps,presentedFpsP10:percentile(presented,0.1),maxGapMs,layer,
    observedSeconds:(samples.at(-1).elapsedMs-samples[0].elapsedMs)/1000,validIntervals:known.length,totalIntervals:intervals.length };
  if(source.status!=='accepted') return result('inconclusive',['invalid_source_evidence'],metrics);
  if(transport.status!=='accepted') return result('inconclusive',transport.reasons,metrics);
  if(known.length!==intervals.length || !known.length || maxGapMs===null) return result('inconclusive',['missing_or_reset_frame_baseline'],metrics);
  if(samples.some(sample=>sample.clients?.[index]?.documentVisible!=='visible' || !list(sample.clients?.[index]?.video).some(video=>video.visible===true&&!video.paused))) return result('inconclusive',['viewer_not_continuously_visible'],metrics);
  const resolutions=samples.map(sample=>resolutionAdequate(sample,index,config));
  if(resolutions.some(value=>value===null)) return result('inconclusive',['unverified_viewport_or_resolution'],metrics);
  if(metrics.observedSeconds<config.minHealthySeconds*0.98) return result('inconclusive',['healthy_observation_too_short'],metrics);
  if(resolutions.some(value=>value===false)) reasons.push('healthy_resolution_below_viewport');
  if(decodedFps<report.fps*config.fpsRatio || metrics.decodedFpsP10<report.fps*config.fpsRatio) reasons.push('decoded_fps_below_requested_floor');
  if(presentedFps<report.fps*config.fpsRatio || metrics.presentedFpsP10<report.fps*config.fpsRatio) reasons.push('presented_fps_below_requested_floor');
  if(maxGapMs>config.maxFreezeMs) reasons.push('healthy_presentation_freeze_over_limit');
  if(reasons.some(reason=>reason.includes('fps')) && layer.configuredFpsBelowRequest) reasons.push(layer.compatibilityCodec?'compatibility_codec_fps_cap':'configured_lower_layer_fps_cap');
  return result(reasons.length?'rejected':'accepted',reasons,metrics);
}
function recoveryViewer(phase,index,report,config) {
  if(!coherentSamples(phase)) return result('inconclusive',['missing_recovery_baseline']);
  const samples=phase.samples,intervals=[];
  for(let i=1;i<samples.length;i++) {
    const source=sourceInterval(samples[i-1],samples[i],report.fps,SIZE[report.quality],config);
    const viewer=viewerInterval(samples[i-1],samples[i],index);
    const client=samples[i].clients?.[index],video=list(client?.video);
    const transport=list(client?.transport);
    intervals.push({start:samples[i-1].elapsedMs,end:samples[i].elapsedMs,source,viewer,
      visible:client?.documentVisible==='visible'&&video.some(row=>row.visible===true&&!row.paused),
      noOngoingFreeze:video.length>0&&video.every(row=>finite(row.ongoingGapMs)&&row.ongoingGapMs<=config.maxFreezeMs),
      resolution:resolutionAdequate(samples[i],index,config),
      transport:transport.length>0&&transport.every(row=>row.protocol==='udp'&&row.throughFixture===true) });
  }
  let recoveredAt=null,confirmedAt=null;
  for(let end=0;end<intervals.length;end++) {
    let start=end;
    while(start>0&&intervals[end].end-intervals[start].start<config.recoveryWindowMs) start--;
    const window=intervals.slice(start,end+1),duration=intervals[end].end-intervals[start].start;
    if(duration<config.recoveryWindowMs || window.some(item=>!item.source?.available||!item.viewer||item.viewer.decodedFps===null||item.viewer.presentedFps===null
      ||!item.visible||!item.noOngoingFreeze||item.resolution!==true||!item.transport)) continue;
    const elapsed=window.reduce((sum,item)=>sum+item.viewer.durationMs,0);
    const decoded=window.reduce((sum,item)=>sum+item.viewer.decodedFps*item.viewer.durationMs,0)/elapsed;
    const presented=window.reduce((sum,item)=>sum+item.viewer.presentedFps*item.viewer.durationMs,0)/elapsed;
    if(decoded>=report.fps*config.fpsRatio&&presented>=report.fps*config.fpsRatio) {recoveredAt=window[0].end;confirmedAt=window.at(-1).end;break;}
  }
  const metrics={recoveryObservedByMs:recoveredAt,sustainedThroughMs:confirmedAt,deadlineMs:config.recoveryDeadlineMs,observationMs:samples.at(-1).elapsedMs};
  if(recoveredAt!==null) return result(recoveredAt<=config.recoveryDeadlineMs?'accepted':'rejected',recoveredAt<=config.recoveryDeadlineMs?[]:['recovery_exceeded_deadline'],metrics);
  if(samples.at(-1).elapsedMs<config.recoveryDeadlineMs+config.recoveryWindowMs) return result('inconclusive',['recovery_observation_too_short'],metrics);
  if(intervals.some(item=>item.end<=config.recoveryDeadlineMs && (!item.source?.available||!item.viewer||item.viewer.decodedFps===null||item.viewer.presentedFps===null||!item.visible||!item.transport)))
    return result('inconclusive',['recovery_source_or_measurement_unavailable'],metrics);
  return result('rejected',['did_not_recover_by_deadline'],metrics);
}
function challengeEvidence(phase,report) {
  const phases=list(report.phases),position=phases.indexOf(phase),earlier=phases.slice(0,position);
  if(phase.name==='after-cpu-pressure') return earlier.some(value=>value.name==='cpu-pressure')&&positive(report.cpuPressure?.online)
    ?result('accepted'):result('inconclusive',['missing_cpu_pressure_evidence']);
  const challenge=[...earlier].reverse().find(value=>phase.name==='after-2s-outage'?value.policy?.outage:value.policy?.loss||value.policy?.kbps);
  const packets=challenge?.packetCounterDeltas?.[2];
  if(!challenge || !packets || !positive(packets.downstreamBytes)||!positive(packets.dropped+packets.overflow)) return result('inconclusive',['unverified_actual_media_impairment']);
  if(phase.name==='after-2s-outage' && packets.deliveredDownstreamBytes!==0) return result('inconclusive',['outage_delivered_media_unexpectedly']);
  return result('accepted');
}
function transitionSourceAvailable(report,name,config) {
  const phase=list(report.phases).find(value=>value.name===name);
  if(!coherentSamples(phase)) return false;
  const tail=phase.samples.slice(-3);
  return tail.slice(1).every((sample,index)=>sourceInterval(tail[index],sample,report.fps,SIZE[report.quality],config)?.available);
}
function lifecycleEvidence(report,config) {
  const lifecycle=report.lifecycle || {},checks={};
  const reconfigure=lifecycle.reconfigure;
  checks.reconfigure=!reconfigure?result('inconclusive',['missing_reconfigure_evidence']):
    reconfigure.sessionPreserved===false?result('rejected',['reconfigure_lost_session']):
    !transitionSourceAvailable(report,'reconfigure',config)?result('inconclusive',['reconfigure_source_or_samples_unavailable']):
    reconfigure.receiving===false?result('rejected',['reconfigure_lost_progress']):
    reconfigure.receiving===true&&positive(reconfigure.decoded)&&positive(reconfigure.presented)&&reconfigure.publicationChanged===true&&reconfigure.sessionPreserved===true
      ?result('accepted'):result('inconclusive',['unverified_reconfigure_identity_or_progress']);
  const next=lifecycle.newBroadcast;
  const nextPublication=list(next?.publications).find(value=>value.source==='screen_share');
  checks.newBroadcast=!next?result('inconclusive',['missing_new_broadcast_evidence']):
    !nextPublication?result('inconclusive',['missing_new_broadcast_publication']):
    nextPublication.subscribed===true||next.freshWatchRequired===false||next.receiving===true||next.newSession===false?result('rejected',['new_broadcast_reused_consent']):
    nextPublication.subscribed===false&&next.freshWatchRequired===true&&next.receiving===false&&next.newSession===true?result('accepted'):
      result('inconclusive',['unverified_new_broadcast_consent']);
  const resume=lifecycle.resume;
  checks.resume=!resume?result('inconclusive',['missing_resume_evidence']):
    lifecycle.minimizedWindow?.minimized===false||lifecycle.restoredWindow?.minimized===true||lifecycle.restoredWindow?.visible===false
      ?result('rejected',['native_minimize_or_restore_failed']):
    lifecycle.minimizedWindow?.minimized!==true||lifecycle.restoredWindow?.minimized!==false||lifecycle.restoredWindow?.visible!==true
      ?result('inconclusive',['missing_native_minimize_restore_evidence']):
    !transitionSourceAvailable(report,'viewer-resumed',config)?result('inconclusive',['resume_source_or_samples_unavailable']):
    resume.receiving===false?result('rejected',['resume_without_frame_progress']):
    resume.receiving===true&&positive(resume.decoded)&&positive(resume.presented)?result('accepted'):result('inconclusive',['unverified_resume_progress']);
  return {...result(combine(Object.values(checks))),checks};
}
function staticEvidence(phase) {
  const viewers=[1,2].map(index=>{
    // This phase intentionally stops source animation; a low frame rate is
    // expected. The last five seconds exclude the moving-to-static boundary.
    const recent=list(phase.productDiagnostics?.[index]).filter(sample=>sample.direction==='receiver'&&finite(sample.ageMs)&&sample.ageMs>=0&&sample.ageMs<=5000);
    const grades=recent.filter(sample=>['good','fair','poor'].includes(sample.grade));
    const lowTraffic=grades.some(sample=>finite(sample.fps)&&sample.fps<=5);
    if(grades.length<2||!lowTraffic) return {viewer:index,...result('inconclusive',['missing_static_low_fps_diagnostics'],{samples:grades.length})};
    return {viewer:index,...result(grades.some(sample=>sample.grade==='poor')?'rejected':'accepted',
      grades.some(sample=>sample.grade==='poor')?['static_screen_false_poor_grade']:[],
      {samples:grades.length,grades:[...new Set(grades.map(sample=>sample.grade))],minFps:Math.min(...grades.filter(sample=>finite(sample.fps)).map(sample=>sample.fps))})};
  });
  return {name:'static-screen',status:combine(viewers),viewers};
}
function impairmentEvidence(phase,report,config,policy) {
  const source=sourceEvidence(phase,report,config);
  // The unaffected viewer must remain healthy, otherwise a shared source/host
  // bottleneck cannot establish a failure caused by the constrained media path.
  const control=healthyViewer(phase,1,report,{...config,minHealthySeconds:0},source,policy);
  const samples=list(phase.samples),intervals=samples.slice(1).map((sample,index)=>viewerInterval(samples[index],sample,2));
  const known=intervals.filter(value=>value&&value.decodedFps!==null&&value.presentedFps!==null);
  const videos=samples.map(sample=>presentingVideo(sample,2));
  const gaps=videos.map(video=>Math.max(video?.maxGapMs??NaN,video?.ongoingGapMs??NaN));
  let stagnantMs=0,maxStagnantMs=0;
  for(const interval of known) {
    stagnantMs=interval.presentedFps===0?stagnantMs+interval.durationMs:0;
    maxStagnantMs=Math.max(maxStagnantMs,stagnantMs);
  }
  const metrics={maxGapMs:gaps.length&&gaps.every(finite)?Math.max(...gaps):null,maxObservedNoFrameMs:maxStagnantMs,
    allowedGapMs:config.maxImpairmentFreezeMs,observedSeconds:coherentSamples(phase)?(samples.at(-1).elapsedMs-samples[0].elapsedMs)/1000:null,
    decodedFpsMedian:percentile(known.map(value=>value.decodedFps),0.5),presentedFpsMedian:percentile(known.map(value=>value.presentedFps),0.5),
    lowerLayerFpsTarget:Math.min(30,report.fps)};
  let viewer;
  const transport=transportEvidence(phase,2);
  if(source.status!=='accepted') viewer=result('inconclusive',['impairment_source_unavailable'],metrics);
  else if(control.status!=='accepted') viewer=result('inconclusive',['impairment_control_viewer_unhealthy'],metrics);
  else if(!coherentSamples(phase)||!known.length||known.length!==intervals.length||metrics.maxGapMs===null)
    viewer=result('inconclusive',['missing_impairment_frame_baseline'],metrics);
  else if(transport.status!=='accepted') viewer=result('inconclusive',transport.reasons,metrics);
  else if(samples.some((sample,index)=>sample.clients?.[2]?.documentVisible!=='visible'||!videos[index]
    ||!positive(videos[index].width)||!positive(videos[index].height))) viewer=result('inconclusive',['impairment_viewer_not_continuously_visible'],metrics);
  else if(metrics.observedSeconds*1000<=config.maxImpairmentFreezeMs) viewer=result('inconclusive',['impairment_observation_too_short'],metrics);
  else viewer=result(metrics.maxGapMs>config.maxImpairmentFreezeMs||maxStagnantMs>config.maxImpairmentFreezeMs?'rejected':'accepted',
    metrics.maxGapMs>config.maxImpairmentFreezeMs||maxStagnantMs>config.maxImpairmentFreezeMs?['impairment_presentation_freeze_over_limit']:[],metrics);
  return {name:safeName(phase.name),status:viewer.status,source,control,viewer:{viewer:2,...viewer}};
}
function analyzeReport(report, options={}) {
  if(!report||typeof report!=='object'||Array.isArray(report)) report={};
  const config=resolvedOptions(options),policy=policyFor(report,config),phases=list(report?.phases),healthyPhases=phases.filter(phase=>phase.name==='healthy');
  const healthy=healthyPhases.map(phase=>{
    const source=sourceEvidence(phase,report,config),viewers=[1,2].map(index=>({viewer:index,...healthyViewer(phase,index,report,config,source,policy)}));
    return {name:'healthy',source,viewers,status:combine([source,...viewers])};
  });
  if(!healthy.length) healthy.push({name:'healthy',status:'inconclusive',reasons:['missing_healthy_phase'],viewers:[]});
  const recovery=phases.filter(phase=>['recovery','after-2s-outage','after-cpu-pressure'].includes(phase.name))
    .map(phase=>{
      const challenge=challengeEvidence(phase,report);
      return {name:phase.name,challenge,viewers:[1,2].map(index=>({viewer:index,...(challenge.status==='accepted'
        ?recoveryViewer(phase,index,report,config):result('inconclusive',challenge.reasons))}))};
    });
  const recoveryChecks=recovery.flatMap(phase=>phase.viewers);
  if(config.requireRecovery && !recovery.some(phase=>phase.name==='recovery')) recoveryChecks.push(result('inconclusive',['missing_network_recovery']));
  if(config.requireRecovery && !recovery.some(phase=>phase.name==='after-2s-outage')) recoveryChecks.push(result('inconclusive',['missing_outage_recovery']));
  const lifecycle=lifecycleEvidence(report,config);
  const staticScreens=phases.filter(phase=>phase.name==='static-screen').map(staticEvidence);
  const completeness=report?.completed===true&&list(report.failures).length===0?result('accepted'):result('inconclusive',['harness_incomplete_or_failed']);
  // The intentional complete outage is assessed by its recovery deadline, not
  // the continuity policy for ordinary bandwidth/loss adaptation.
  const impairedPhases=phases.filter(phase=>!phase.policy?.outage&&(phase.policy?.kbps||phase.policy?.loss));
  const continuityPhases=impairedPhases.map(phase=>impairmentEvidence(phase,report,config,policy));
  const continuityChecks=[...continuityPhases];
  if(config.requireRecovery&&!continuityPhases.length) continuityChecks.push(result('inconclusive',['missing_impairment_continuity_phase']));
  const checks=[...healthy,completeness,...staticScreens,...continuityChecks,...(config.requireRecovery?recoveryChecks:[]),...(config.requireLifecycle?[lifecycle]:[])];
  const impaired=impairedPhases.map(phase=>{
    const rows=phase.samples?.slice(1).map((sample,i)=>viewerInterval(phase.samples[i],sample,2)).filter(value=>value&&value.decodedFps!==null&&value.presentedFps!==null) || [];
    return {name:safeName(phase.name),assessment:'fps_observation_with_continuity_check',lowerLayerFpsTarget:Math.min(30,report.fps),
      decodedFpsMedian:percentile(rows.map(row=>row.decodedFps),0.5),presentedFpsMedian:percentile(rows.map(row=>row.presentedFps),0.5),
      layer:layerEvidence(phase,2,report,policy,config)};
  });
  return {schemaVersion:1,label:safeName(report.label),status:combine(checks),criteria:{...config,policy},
    requestedProfile:{quality:SIZE[report.quality]?report.quality:null,fps:finite(report.fps)?report.fps:null,codec:['vp9','h264'].includes(report.codec)?report.codec:null},
    healthy,recovery:{status:combine(recoveryChecks),phases:recovery,missingEvidence:recoveryChecks.flatMap(check=>check.reasons).filter(reason=>reason.startsWith('missing_'))},
    impairmentContinuity:{status:combine(continuityChecks),phases:continuityPhases,
      missingEvidence:continuityChecks.flatMap(value=>value.reasons||[]).filter(reason=>reason.startsWith('missing_'))},
    impairmentObservations:impaired,staticScreens,lifecycle,completeness,
    interpretation:'Acceptance applies only to measured source, wire codec, viewport and duration. Source-limited or missing evidence is inconclusive; completed alone is never acceptance.'};
}
module.exports={analyzeReport,DEFAULTS};

if(require.main===module) {
  const fs=require('node:fs'),path=require('node:path'),argv=process.argv.slice(2),input=argv.shift();
  if(!input || input.startsWith('--')) throw Error('Usage: node analyze-windows-screen-share.cjs report.json [--out analysis.json] [--healthy-only] [--min-healthy-seconds 900] [--policy auto|baseline|candidate]');
  const options={},flags={};
  for(let i=0;i<argv.length;i++) {
    if(argv[i]==='--healthy-only') {options.requireRecovery=false;options.requireLifecycle=false;}
    else if(['--out','--min-healthy-seconds','--policy'].includes(argv[i])&&argv[i+1]) flags[argv[i]]=argv[++i];
    else throw Error('Unknown or incomplete analysis option');
  }
  if(flags['--min-healthy-seconds']) options.minHealthySeconds=Number(flags['--min-healthy-seconds']);
  if(flags['--policy']) options.policy=flags['--policy'];
  const output=flags['--out'] || input.replace(/\.json$/i,'')+'.analysis.json';
  if(path.resolve(input)===path.resolve(output)) throw Error('Analysis output must not replace the source report');
  const analysis=analyzeReport(JSON.parse(fs.readFileSync(input,'utf8')),options);
  fs.writeFileSync(output,JSON.stringify(analysis,null,2)+'\n');
  console.log(JSON.stringify({status:analysis.status,output,healthy:analysis.healthy.map(phase=>phase.status),recovery:analysis.recovery.status,lifecycle:analysis.lifecycle.status}));
}
