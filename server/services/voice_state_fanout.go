package services

import (
	"context"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/pkg/logx"
	"github.com/argeinfina/hichat/repository"
	"github.com/argeinfina/hichat/ws"
)

const (
	voiceStateFanoutQueueLimit = 256
	voiceStateFanoutMaxOnline  = 4096
	voiceStateFanoutMaxMembers = 100_000
	voiceStateFanoutIdle       = time.Second
)

type VoiceFanoutMembership interface {
	ListMemberIDs(ctx context.Context, serverID string) ([]string, error)
}

type VoiceFanoutOnlineUsers interface {
	GetOnlineUserIDsForServer(string) []string
}

// VoiceFanoutDependencies selects audience inputs explicitly. Missing inputs
// keep event delivery disabled rather than discovering other service methods.
type VoiceFanoutDependencies struct {
	Online  VoiceFanoutOnlineUsers
	Members VoiceFanoutMembership
}

type voiceStateFanoutEvent struct {
	queuedAt  time.Time
	serverID  string
	channelID string
	event     ws.Event
}

// voiceStateFanout owns a single on-demand worker: accepted events are
// processed FIFO, while the bounded queue makes overload fail closed instead
// of blocking a voice-state mutation or spawning work per event.
type voiceStateFanout struct {
	mu        sync.Mutex
	queue     chan voiceStateFanoutEvent
	worker    bool
	workerID  uint64
	stopping  bool
	stop      chan struct{}
	workerWG  sync.WaitGroup
	dropCount atomic.Uint64
	service   *voiceService
	ctx       context.Context
	cancel    context.CancelFunc
}

func newVoiceStateFanout(service *voiceService) *voiceStateFanout {
	ctx, cancel := context.WithCancel(context.Background())
	return &voiceStateFanout{
		queue:   make(chan voiceStateFanoutEvent, voiceStateFanoutQueueLimit),
		stop:    make(chan struct{}),
		service: service,
		ctx:     ctx,
		cancel:  cancel,
	}
}

func snapshotVoiceEvent(event ws.Event) (string, ws.Event, bool) {
	switch data := event.Data.(type) {
	case ws.VoiceStateUpdateBroadcast:
		return data.ChannelID, event, true
	case *ws.VoiceStateUpdateBroadcast:
		if data != nil {
			event.Data = *data
			return data.ChannelID, event, true
		}
	case ws.ScreenShareViewerUpdateData:
		data.ViewerUserIDs = append([]string{}, data.ViewerUserIDs...)
		event.Data = data
		return data.ChannelID, event, true
	case *ws.ScreenShareViewerUpdateData:
		if data != nil {
			copy := *data
			copy.ViewerUserIDs = append([]string{}, data.ViewerUserIDs...)
			event.Data = copy
			return data.ChannelID, event, true
		}
	}
	return "", event, false
}

func (f *voiceStateFanout) submit(serverID string, event ws.Event) {
	if f == nil || serverID == "" {
		return
	}
	channelID, snapshot, valid := snapshotVoiceEvent(event)
	if !valid || channelID == "" {
		f.dropCount.Add(1)
		voiceLogger.Warn("voice state fanout rejected event without channel", "server_id", serverID, "op", event.Op)
		return
	}
	snapshot.ServerID = serverID
	item := voiceStateFanoutEvent{queuedAt: time.Now(), serverID: serverID, channelID: channelID, event: snapshot}
	f.mu.Lock()
	if f.stopping {
		f.dropCount.Add(1)
		f.mu.Unlock()
		return
	}
	select {
	case f.queue <- item:
		if !f.worker {
			f.worker = true
			f.workerID++
			workerID := f.workerID
			f.workerWG.Add(1)
			logx.Go("voice-state-fanout", func() { f.run(workerID) })
		}
		f.mu.Unlock()
	default:
		f.dropCount.Add(1)
		f.mu.Unlock()
		voiceLogger.Warn("voice state fanout queue full; event dropped", "server_id", serverID, "channel_id", channelID, "op", event.Op)
	}
}

func (f *voiceStateFanout) run(workerID uint64) {
	defer func() {
		f.mu.Lock()
		if f.workerID == workerID {
			f.worker = false
			// A panic must never strand accepted items behind a dead worker.
			// Since normal idle exit only occurs with an empty queue, pending
			// items here can only be shutdown cancellations or failed work.
			for len(f.queue) > 0 {
				<-f.queue
				f.dropCount.Add(1)
			}
		}
		f.mu.Unlock()
		f.workerWG.Done()
	}()
	timer := time.NewTimer(voiceStateFanoutIdle)
	defer timer.Stop()
	for {
		select {
		case <-f.stop:
			return
		case item := <-f.queue:
			f.mu.Lock()
			stopping := f.stopping
			if stopping {
				f.dropCount.Add(1)
				f.mu.Unlock()
				return
			}
			// Drain only items already queued. Every item in the batch must
			// precede the mutation barrier and retain its FIFO position.
			batch := []voiceStateFanoutEvent{item}
			for n := min(len(f.queue), 15); n > 0; n-- {
				batch = append(batch, <-f.queue)
			}
			f.mu.Unlock()
			f.service.mu.RLock()
			f.service.mu.RUnlock()
			members := make(map[string][]string)
			for len(batch) > 0 {
				end := 1
				for end < len(batch) && batch[end].serverID == batch[0].serverID {
					end++
				}
				f.deliverServer(batch[:end], members)
				batch = batch[end:]
			}
			if !timer.Stop() {
				select {
				case <-timer.C:
				default:
				}
			}
			timer.Reset(voiceStateFanoutIdle)
		case <-timer.C:
			f.mu.Lock()
			if len(f.queue) == 0 || f.stopping {
				f.worker = false
				f.mu.Unlock()
				return
			}
			f.mu.Unlock()
			timer.Reset(voiceStateFanoutIdle)
		}
	}
}

// voiceFanoutServerRead is the snapshot visibility of every channel that one
// consecutive same-server run of a batch touches. A move or a channel switch
// queues a leave for the source channel directly followed by a join for the
// target; resolving both audiences with one statement saves the second event
// a database round trip.
//
// The read happens when the run's first group needs it and is reused only
// within that run: between the read and the last publication that relies on
// it there are hub publishes and no further database statement, so a later
// channel's audience is at most those in-memory publishes older than a read
// of its own would have been. A run of another server, and every later
// batch, reads again.
//
// Only a successful read is shared. After a failed one the run's next channel
// group reads again under its own deadline, so one failed statement costs one
// group its events and not the whole run: a move whose leave is lost still
// publishes its join.
type voiceFanoutServerRead struct {
	channelIDs []string
	resolved   bool
	visible    map[string][]string
	err        error
}

func newVoiceFanoutServerRead(run []voiceStateFanoutEvent) *voiceFanoutServerRead {
	read := &voiceFanoutServerRead{}
	for _, item := range run {
		if !slices.Contains(read.channelIDs, item.channelID) {
			read.channelIDs = append(read.channelIDs, item.channelID)
		}
	}
	return read
}

func (r *voiceFanoutServerRead) visibleIn(ctx context.Context, repo repository.VoiceAccessReader, serverID, channelID string, online []string) ([]string, error) {
	if !r.resolved {
		r.visible, r.err = repo.VoiceVisibleUsersByChannel(ctx, serverID, r.channelIDs, online)
		r.resolved = r.err == nil
	}
	return r.visible[channelID], r.err
}

// deliverServer publishes one consecutive same-server run of a batch, one
// (server, channel) group after the other in queue order.
func (f *voiceStateFanout) deliverServer(run []voiceStateFanoutEvent, membersByServer map[string][]string) {
	read := newVoiceFanoutServerRead(run)
	for len(run) > 0 {
		end := 1
		for end < len(run) && run[end].channelID == run[0].channelID {
			end++
		}
		f.deliver(run[:end], membersByServer, read)
		run = run[end:]
	}
}

func (f *voiceStateFanout) deliver(batch []voiceStateFanoutEvent, membersByServer map[string][]string, read *voiceFanoutServerRead) {
	item := batch[0]
	resolutionStart := time.Now()
	s := f.service
	provider := s.fanoutAudience.Online
	if provider == nil || s.permResolver == nil {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout unavailable; event dropped", "server_id", item.serverID, "channel_id", item.channelID)
		return
	}
	if s.channelGetter == nil {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout channel resolver unavailable; event dropped", "server_id", item.serverID, "channel_id", item.channelID)
		return
	}
	members := s.fanoutAudience.Members
	if members == nil {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout membership resolver unavailable; event dropped", "server_id", item.serverID)
		return
	}
	ctx, cancel := context.WithTimeout(f.ctx, broadcastResolveTimeout)
	defer cancel()
	onlineIDs := provider.GetOnlineUserIDsForServer(item.serverID)
	if len(onlineIDs) > voiceStateFanoutMaxOnline {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout online recipient limit exceeded; event dropped", "server_id", item.serverID, "count", len(onlineIDs))
		return
	}
	if len(onlineIDs) == 0 {
		return
	}
	if repo := s.voiceAccess; repo != nil {
		visible, err := read.visibleIn(ctx, repo, item.serverID, item.channelID, onlineIDs)
		if err != nil {
			f.dropCount.Add(uint64(len(batch)))
			voiceLogger.Warn("voice visibility query failed", "err", err)
			return
		}
		f.publishVisible(batch, visible, resolutionStart)
		return
	}
	channel, err := s.channelGetter.GetByID(ctx, item.channelID)
	if err != nil || channel == nil || channel.ServerID != item.serverID || channel.Type != models.ChannelTypeVoice {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout channel scope verification failed; event dropped", "server_id", item.serverID, "channel_id", item.channelID)
		return
	}
	memberIDs, known := membersByServer[item.serverID]
	if !known {
		memberIDs, err = members.ListMemberIDs(ctx, item.serverID)
		if err == nil && len(memberIDs) <= voiceStateFanoutMaxMembers {
			membersByServer[item.serverID] = memberIDs
		}
	}
	if err != nil || len(memberIDs) > voiceStateFanoutMaxMembers {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout membership resolution failed; event dropped", "server_id", item.serverID)
		return
	}
	memberSet := make(map[string]struct{}, len(memberIDs))
	for _, id := range memberIDs {
		if id != "" {
			memberSet[id] = struct{}{}
		}
	}
	recipients := make([]string, 0, len(onlineIDs))
	seen := make(map[string]struct{}, len(onlineIDs))
	for _, id := range onlineIDs {
		if id == "" {
			continue
		}
		if _, duplicate := seen[id]; duplicate {
			continue
		}
		seen[id] = struct{}{}
		if _, member := memberSet[id]; member {
			recipients = append(recipients, id)
		}
	}
	if len(recipients) == 0 {
		return
	}
	permissions, err := s.currentVoiceBulkPermissions(ctx, item.channelID, recipients)
	if err != nil {
		f.dropCount.Add(uint64(len(batch)))
		voiceLogger.Warn("voice state fanout permission resolution failed; event dropped", "server_id", item.serverID, "channel_id", item.channelID)
		return
	}
	visible := recipients[:0]
	for _, id := range recipients {
		perms, found := permissions[id]
		if found && perms.Has(models.PermViewChannel) {
			visible = append(visible, id)
		}
	}
	f.publishVisible(batch, visible, resolutionStart)
}

func (f *voiceStateFanout) publishVisible(batch []voiceStateFanoutEvent, visible []string, resolutionStart time.Time) {
	s := f.service
	item := batch[0]
	if len(visible) == 0 {
		return
	}
	voiceLogger.Debug("voice fanout timing", "queue_wait", resolutionStart.Sub(item.queuedAt), "visibility_resolution", time.Since(resolutionStart), "event_count", len(batch))
	for _, entry := range batch {
		if f.ctx.Err() != nil {
			return
		}
		s.hub.BroadcastToUsers(visible, entry.event)
	}
}

// Voice presence is private channel metadata. A revocation committed by a
// different app instance cannot invalidate this process's permission cache,
// so this publication boundary must read current role/override rows instead
// of accepting a cached grant for up to permCacheTTL.
func (s *voiceService) currentVoiceBulkPermissions(ctx context.Context, channelID string, recipients []string) (map[string]models.Permission, error) {
	if s.freshPermissions != nil {
		return s.freshPermissions.ResolveChannelPermissionsBulkFresh(ctx, channelID, recipients)
	}
	return s.permResolver.ResolveChannelPermissionsBulk(ctx, channelID, recipients)
}

func (f *voiceStateFanout) shutdown() {
	if f == nil {
		return
	}
	f.mu.Lock()
	if f.stopping {
		f.mu.Unlock()
		f.workerWG.Wait()
		return
	}
	f.stopping = true
	f.cancel()
	close(f.stop)
	// The worker receives without holding mu, so it can take the last item
	// after any length check. This drain must never wait for an item: the
	// worker needs mu to finish the one it took, and counts it itself.
	for drained := false; !drained; {
		select {
		case <-f.queue:
			f.dropCount.Add(1)
		default:
			drained = true
		}
	}
	f.mu.Unlock()
	f.workerWG.Wait()
}

func (f *voiceStateFanout) dropped() uint64 {
	if f == nil {
		return 0
	}
	return f.dropCount.Load()
}
