package main

import (
	"sync"
	"testing"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/services"
)

// streamingVoiceStub records is_streaming clears and lets a test flip the
// streamer's live flag, standing in for the real voice service.
type streamingVoiceStub struct {
	services.VoiceService
	mu        sync.Mutex
	streaming bool
	clears    int
	cleared   chan struct{}
}

func newStreamingVoiceStub(streaming bool) *streamingVoiceStub {
	return &streamingVoiceStub{streaming: streaming, cleared: make(chan struct{}, 1)}
}

func (s *streamingVoiceStub) GetUserVoiceState(string) *models.VoiceState {
	s.mu.Lock()
	defer s.mu.Unlock()
	return &models.VoiceState{IsStreaming: s.streaming}
}

func (s *streamingVoiceStub) UpdateState(_ string, _, _ *bool, isStreaming *bool) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if isStreaming != nil && !*isStreaming {
		s.streaming = false
		s.clears++
		select {
		case s.cleared <- struct{}{}:
		default:
		}
	}
	return nil
}

func (s *streamingVoiceStub) clearCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.clears
}

func TestScheduleStreamingClear_DoesNotClearImmediately(t *testing.T) {
	voice := newStreamingVoiceStub(true)
	debouncer := newPresenceOfflineDebouncer(time.Hour)
	defer debouncer.stopAll()

	scheduleStreamingClear(debouncer, voice, "streamer")

	if voice.clearCount() != 0 {
		t.Fatalf("is_streaming cleared on disconnect without waiting for the grace")
	}
	if !debouncer.pending("streamer") {
		t.Fatalf("expected a pending streaming clear")
	}
}

func TestScheduleStreamingClear_ReconnectWithinGraceKeepsStreaming(t *testing.T) {
	voice := newStreamingVoiceStub(true)
	debouncer := newPresenceOfflineDebouncer(20 * time.Millisecond)
	defer debouncer.stopAll()

	scheduleStreamingClear(debouncer, voice, "streamer")
	if !debouncer.cancel("streamer") {
		t.Fatalf("reconnect found no pending clear to cancel")
	}
	time.Sleep(60 * time.Millisecond)

	if voice.clearCount() != 0 {
		t.Fatalf("is_streaming cleared even though the streamer reconnected within the grace")
	}
}

func TestScheduleStreamingClear_ClearsAfterGraceWithoutReconnect(t *testing.T) {
	voice := newStreamingVoiceStub(true)
	debouncer := newPresenceOfflineDebouncer(10 * time.Millisecond)
	defer debouncer.stopAll()

	scheduleStreamingClear(debouncer, voice, "streamer")

	select {
	case <-voice.cleared:
	case <-time.After(2 * time.Second):
		t.Fatalf("is_streaming was never cleared after the grace")
	}
	if voice.clearCount() != 1 {
		t.Fatalf("clears=%d, want 1", voice.clearCount())
	}
}

func TestScheduleStreamingClear_SkipsUsersNotStreaming(t *testing.T) {
	voice := newStreamingVoiceStub(false)
	debouncer := newPresenceOfflineDebouncer(time.Hour)
	defer debouncer.stopAll()

	scheduleStreamingClear(debouncer, voice, "viewer")

	if debouncer.pending("viewer") {
		t.Fatalf("scheduled a streaming clear for a user who is not streaming")
	}
}
