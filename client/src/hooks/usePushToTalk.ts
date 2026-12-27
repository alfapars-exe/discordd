/**
 * usePushToTalk — Push-to-talk key listener.
 *
 * Two modes depending on runtime:
 *
 * Electron: Registers a global shortcut via uIOhook (native keyboard hook)
 * so PTT works even when the app window is not focused (e.g. in a game).
 * Uses an exact source lease; the bridge respects focused text inputs
 * without releasing a valid hold merely because the app loses focus.
 *
 * Browser: Document-level keydown/keyup listeners (only works when focused).
 *
 * Guards (browser path):
 * - Focus guard: disabled when typing in input/textarea/contentEditable
 * - Repeat filter: ignores e.repeat (browser auto-repeat on key hold)
 * - Mode guard: no-op if inputMode !== "push_to_talk"
 * - Connection guard: no-op if not in a voice channel
 * - Blur guard: releases mic on window blur (alt-tab)
 */

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {getAuthSessionSnapshot}from "../api/authSessionEvents";
import type {LocalParticipant}from "livekit-client";
import {bindNativePTT}from "../audio/nativePTT";
import {captureAdmissionCurrent,subscribeCaptureAdmission}from "../audio/microphoneAdmission";
import { useVoiceStore } from "../stores/voiceStore";
import { isDesktopShell } from "../utils/constants";
import { useShortcutCaptureStore } from "../stores/shortcutCaptureStore";

type UsePushToTalkParams = {
  setMicEnabled: (enabled: boolean) => void;
  participant?:LocalParticipant;
};

export function usePushToTalk({ setMicEnabled,participant }: UsePushToTalkParams) {
  const inputMode = useVoiceStore((s) => s.inputMode);
  const pttKey = useVoiceStore((s) => s.pttKey);
  const currentVoiceChannelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const capturing = useShortcutCaptureStore((state) => state.active);

  const [nativeFailure,setNativeFailure]=useState<{source:string;channel:string;auth:string}|null>(null);
  const [nativeRetry,setNativeRetry]=useState(0);
  const binding=useRef<{source:string;channel:string;auth:string}|null>(null);
  const retryNative=()=>{
    const current=binding.current;
    if(!nativeFailure||current?.source!==nativeFailure.source||current.channel!==useVoiceStore.getState().currentVoiceChannelId||current.auth!==JSON.stringify(getAuthSessionSnapshot())||useShortcutCaptureStore.getState().active||participant&&!captureAdmissionCurrent(participant))return;
    setNativeFailure(null);setNativeRetry(value=>value+1);
  };

  // Ref — no re-render needed, side-effect only
  const isPressedRef = useRef(false);

  // Exact native source lease; cleanup cannot erase another call's listeners.
  useLayoutEffect(() => {
    if(!isDesktopShell()||inputMode!=="push_to_talk"||!currentVoiceChannelId||capturing)return;
    const source=crypto.randomUUID(),channel=currentVoiceChannelId,auth=JSON.stringify(getAuthSessionSnapshot());
    const scope={source,channel,auth};binding.current=scope;
    const current=()=>binding.current===scope&&JSON.stringify(getAuthSessionSnapshot())===auth&&useVoiceStore.getState().currentVoiceChannelId===channel&&(!participant||captureAdmissionCurrent(participant));
    const stop=bindNativePTT({kind:"guild",source,keyCode:pttKey,current,onUnavailable:()=>{if(current())setNativeFailure(scope);},onReady:()=>{if(current())setNativeFailure(null);},onPressed:pressed=>{
      const state=useVoiceStore.getState();const enabled=pressed&&current()&&!state.isMuted&&!state.isServerMuted&&!state.isDeafened;
      isPressedRef.current=enabled;setMicEnabled(enabled);
    }});
    const admission=participant?subscribeCaptureAdmission(participant,stop):()=>{};
    return()=>{if(binding.current===scope)binding.current=null;stop();admission();if(isPressedRef.current){isPressedRef.current=false;setMicEnabled(false);}};
  },[inputMode,pttKey,currentVoiceChannelId,setMicEnabled,capturing,participant,nativeRetry]);

  // ─── Browser: document-level keydown/keyup (focus required) ───
  useEffect(() => {
    // Skip in Electron — global hook handles everything
    if (isDesktopShell()) return;
    if (inputMode !== "push_to_talk" || !currentVoiceChannelId || capturing) return;

    function isTextInput(el: Element | null): boolean {
      if (!el) return false;
      const tag = el.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA") return true;
      if ((el as HTMLElement).isContentEditable) return true;
      return false;
    }

    function handleKeyDown(e: KeyboardEvent) {
      if (e.repeat || e.defaultPrevented || e.isComposing || useShortcutCaptureStore.getState().active) return;
      if (e.code !== pttKey) return;
      if (isTextInput(document.activeElement)) return;
      if (isPressedRef.current) return;
      const { isMuted, isServerMuted } = useVoiceStore.getState();
      if (isMuted || isServerMuted) return;

      isPressedRef.current = true;
      setMicEnabled(true);
    }

    function handleKeyUp(e: KeyboardEvent) {
      if (e.code !== pttKey) return;
      if (!isPressedRef.current) return;

      isPressedRef.current = false;
      setMicEnabled(false);
    }

    // Release mic on window blur (e.g. alt-tab)
    function handleBlur() {
      if (isPressedRef.current) {
        isPressedRef.current = false;
        setMicEnabled(false);
      }
    }

    document.addEventListener("keydown", handleKeyDown);
    document.addEventListener("keyup", handleKeyUp);
    window.addEventListener("blur", handleBlur);

    return () => {
      document.removeEventListener("keydown", handleKeyDown);
      document.removeEventListener("keyup", handleKeyUp);
      window.removeEventListener("blur", handleBlur);

      // Ensure mic is off when exiting PTT mode
      if (isPressedRef.current) {
        isPressedRef.current = false;
        setMicEnabled(false);
      }
    };
  }, [inputMode, pttKey, currentVoiceChannelId, setMicEnabled, capturing]);
  return {nativeUnavailable:!!nativeFailure&&nativeFailure.channel===currentVoiceChannelId&&nativeFailure.auth===JSON.stringify(getAuthSessionSnapshot())&&inputMode==="push_to_talk",retryNative};
}
