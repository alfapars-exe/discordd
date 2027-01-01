package main

import (
	"github.com/argeinfina/hichat/pkg"
	"github.com/argeinfina/hichat/services"
)

// streamingDisconnectGrace delays clearing a streamer's is_streaming flag
// after their last WebSocket closes.
//
// The screen share is published over LiveKit, a separate connection that
// usually survives a WS blip (wifi handoff, proxy reset, a failed session
// check on ping). Clearing the flag at once broadcast is_streaming=false to
// every viewer, whose client then closed the watch view; when the sharer's
// WS came back ~1.5s later the flag returned to true, but each viewer had to
// click "watch" again. Reusing the presence grace keeps a reconnect inside
// the window invisible to viewers, while a sharer who really went away
// still has their flag cleared (and the 35s voice orphan sweep still owns
// removing their voice state).
const streamingDisconnectGrace = presenceOfflineGrace

// scheduleStreamingClear arranges for userID's is_streaming flag to be
// cleared after streamingDisconnectGrace unless they reconnect first (the
// first-connect callback cancels the same debouncer). The flag is checked
// both now and at fire time, so a share that stopped meanwhile is a no-op.
func scheduleStreamingClear(debouncer *presenceOfflineDebouncer, voiceService services.VoiceService, userID string) {
	if vState := voiceService.GetUserVoiceState(userID); vState == nil || !vState.IsStreaming {
		return
	}
	debouncer.schedule(userID, func(gen uint64) {
		if !debouncer.current(userID, gen) {
			return
		}
		if vState := voiceService.GetUserVoiceState(userID); vState == nil || !vState.IsStreaming {
			return
		}
		falseVal := false
		if err := voiceService.UpdateState(userID, nil, nil, &falseVal); err != nil {
			hubLogger.Error("failed to clear streaming after disconnect grace", "area", "voice", "user_id", userID, "err", pkg.ErrText(err))
		}
	})
}
