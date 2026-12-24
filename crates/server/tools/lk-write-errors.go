//go:build ignore

// What server-sdk-go's LocalTrack.WriteSample returns while the connection
// under it goes away: the question behind "a write never fails" in the Rust
// bot (plan-v2 §10.4 and §20.1; parity-notes/music.md, "Write errors").
//
// It joins a LiveKit server of your own, publishes the bot's track and
// writes a sample every <interval> while one of these happens, <rounds>
// times each:
//
//	disconnect    our own Room.Disconnect (Stop, an empty channel)
//	pc-close      the publisher connection is closed under the room
//	unpublish     LocalParticipant.UnpublishTrack (the server's TrackUnpublished)
//	removed       RoomService.RemoveParticipant (the server's Leave)
//	room-deleted  RoomService.DeleteRoom
//
// Each once with the bot's `ready` gate in front of every write
// (music_bot_pipeline.go:689-700) and once without it. Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-write-errors.go \
//	  ws://127.0.0.1:<port> <key> <secret> <rounds> <interval>
//
// A line: <case> <gated|bare> rounds=<n> rounds-with-an-error=<n> writes=<n>
// errors=<n> texts=<each text and its count>.
package main

import (
	"context"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	protoLogger "github.com/livekit/protocol/logger"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

func main() {
	url, key, secret := os.Args[1], os.Args[2], os.Args[3]
	rounds, err := strconv.Atoi(os.Args[4])
	must(err)
	interval, err := time.ParseDuration(os.Args[5])
	must(err)
	if !strings.HasPrefix(url, "ws://127.0.0.1:") {
		must(fmt.Errorf("a LiveKit on this machine only"))
	}
	service := lksdk.NewRoomServiceClient(strings.Replace(url, "ws", "http", 1), key, secret)
	for _, what := range []string{"disconnect", "pc-close", "unpublish", "removed", "room-deleted"} {
		for _, gated := range []bool{true, false} {
			writes, errs, bad, texts := 0, 0, 0, map[string]int{}
			for i := range rounds {
				w, e := round(service, url, key, secret, fmt.Sprintf("we-%s-%v-%d", what, gated, i), what, gated, interval)
				writes += w
				if len(e) > 0 {
					bad++
				}
				errs += len(e)
				for _, t := range e {
					texts[t]++
				}
			}
			var all []string
			for t, n := range texts {
				all = append(all, fmt.Sprintf("%q x%d", t, n))
			}
			sort.Strings(all)
			mode := "bare"
			if gated {
				mode = "gated"
			}
			fmt.Printf("%s %s rounds=%d rounds-with-an-error=%d writes=%d errors=%d texts=%s\n", what, mode, rounds, bad, writes, errs, strings.Join(all, ", "))
		}
	}
}

func round(service *lksdk.RoomServiceClient, url, key, secret, name, what string, gated bool, interval time.Duration) (int, []string) {
	yes := true
	token, err := auth.NewAccessToken(key, secret).SetIdentity("bot").SetVideoGrant(&auth.VideoGrant{RoomJoin: true, Room: name, CanPublish: &yes, CanSubscribe: &yes}).ToJWT()
	must(err)
	room, err := lksdk.ConnectToRoomWithToken(url, token, lksdk.NewRoomCallback(), lksdk.WithLogger(protoLogger.GetDiscardLogger()))
	must(err)
	track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	must(err)
	pub, err := room.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "music"})
	must(err)
	ready := func() bool {
		if !track.IsBound() || room.ConnectionState() != lksdk.ConnectionStateConnected {
			return false
		}
		p := room.LocalParticipant.GetPublisherPeerConnection()
		return p != nil && p.ConnectionState() == webrtc.PeerConnectionStateConnected
	}
	for !ready() {
		time.Sleep(5 * time.Millisecond)
	}
	stop, done := make(chan struct{}), make(chan struct{})
	writes, errs := 0, []string(nil)
	go func() {
		defer close(done)
		next := time.Now()
		for {
			select {
			case <-stop:
				return
			default:
			}
			if !gated || ready() {
				writes++
				if err := track.WriteSample(media.Sample{Data: make([]byte, 300), Duration: 20 * time.Millisecond}, nil); err != nil {
					errs = append(errs, err.Error())
				}
			}
			next = next.Add(interval)
			time.Sleep(time.Until(next))
		}
	}()
	time.Sleep(200 * time.Millisecond)
	ctx := context.Background()
	switch what {
	case "disconnect":
		room.Disconnect()
	case "pc-close":
		must(room.LocalParticipant.GetPublisherPeerConnection().Close())
	case "unpublish":
		must(room.LocalParticipant.UnpublishTrack(pub.SID()))
	case "removed":
		_, err = service.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: name, Identity: "bot"})
		must(err)
	case "room-deleted":
		_, err = service.DeleteRoom(ctx, &livekit.DeleteRoomRequest{Room: name})
		must(err)
	}
	time.Sleep(300 * time.Millisecond)
	close(stop)
	<-done
	room.Disconnect()
	return writes, errs
}
