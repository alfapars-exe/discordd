//go:build ignore

// The Go half of examples/lk-join.rs: what the HiChat Go server's music bot
// does, with the SDK it links (server-sdk-go v2.19.0). Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-join-ref.go \
//	  join <ws-url> <key> <secret> <room> <identity> <seconds> <out-dir> [publish]
//	... list <http-url> <key> <secret> <room>   ListParticipants as JSON
//	... fail <ws-url> <token> [give up after ms] [the caller's deadline in ms]
//	... token <key> <secret> <room> <identity>
//
// The output lines are the example's.
package main

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	"github.com/livekit/protocol/logger"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/interceptor"
	"github.com/pion/rtcp"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"google.golang.org/protobuf/encoding/protojson"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

func say(k string, v any) { fmt.Printf("%s\t%v\n", k, v) }

func token(key, secret, room, identity string) string {
	yes, no := true, false
	t, err := auth.NewAccessToken(key, secret).
		SetVideoGrant(&auth.VideoGrant{RoomJoin: true, Room: room, CanPublish: &yes, CanSubscribe: &yes, CanPublishData: &no}).
		SetIdentity(identity).SetName("MusicBot").SetValidFor(24 * time.Hour).ToJWT()
	must(err)
	return t
}

func save(dir, name string, sd *webrtc.SessionDescription) {
	if sd == nil {
		return
	}
	var b strings.Builder
	for _, l := range strings.Split(strings.TrimRight(sd.SDP, "\r\n"), "\r\n") {
		if !strings.HasPrefix(l, "a=candidate:") && l != "a=end-of-candidates" {
			b.WriteString(l + "\r\n")
		}
	}
	must(os.WriteFile(filepath.Join(dir, name+".sdp"), []byte(b.String()), 0o644))
}

// reports is an interceptor of the connections (nearer the wire than the
// default ones) that notes the receiver reports they send.
type reports struct {
	interceptor.NoOp
	m   sync.Mutex
	all []rtcp.ReceptionReport
}

func (w *reports) NewInterceptor(string) (interceptor.Interceptor, error) { return w, nil }

func (w *reports) BindRTCPWriter(next interceptor.RTCPWriter) interceptor.RTCPWriter {
	return interceptor.RTCPWriterFunc(func(p []rtcp.Packet, a interceptor.Attributes) (int, error) {
		w.m.Lock()
		for _, p := range p {
			if r, ok := p.(*rtcp.ReceiverReport); ok {
				w.all = append(w.all, r.Reports...)
			}
		}
		w.m.Unlock()
		return next.Write(p, a)
	})
}

func (w *reports) say() {
	w.m.Lock()
	defer w.m.Unlock()
	of := map[uint32][]rtcp.ReceptionReport{}
	for _, r := range w.all {
		of[r.SSRC] = append(of[r.SSRC], r)
	}
	for ssrc, rs := range of {
		var changes int
		var fraction uint8
		var lost, jitter uint32
		for i, r := range rs {
			if i > 0 && r.LastSequenceNumber != rs[i-1].LastSequenceNumber {
				changes++
			}
			fraction, lost, jitter = max(fraction, r.FractionLost), max(lost, r.TotalLost), max(jitter, r.Jitter)
		}
		fmt.Fprintf(os.Stderr, "receiver reports of %d: %d\n", ssrc, len(rs))
		say("receiver_reports", fmt.Sprintf("highest_changes=%d fraction=%d lost=%d jitter=%d", changes, fraction, lost, jitter))
	}
}

func join(a []string) {
	url, key, secret, room, identity, out := a[0], a[1], a[2], a[3], a[4], a[6]
	seconds, err := strconv.ParseFloat(a[5], 64)
	must(err)
	publish := len(a) > 7 && a[7] == "publish"
	r := lksdk.NewRoom(&lksdk.RoomCallback{
		OnDisconnected: func() { say("disconnected", "") },
		ParticipantCallback: lksdk.ParticipantCallback{
			OnTrackSubscribed: func(_ *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
				say("remote_track", 1)
				// The bot has no callback here: nobody reads the track.
			},
		},
	})
	watch := &reports{}
	t0 := time.Now()
	if err := r.JoinWithContextAndToken(context.Background(), url, token(key, secret, room, identity), lksdk.WithConnectTimeout(10*time.Second),
		lksdk.WithInterceptors([]interceptor.Factory{watch}), lksdk.WithIncludeDefaultInterceptors(true)); err != nil {
		say("join_error", err)
		say("ms", time.Since(t0).Milliseconds())
		os.Exit(2)
	}
	say("joined", true)
	say("ms", time.Since(t0).Milliseconds())
	p, s := r.LocalParticipant.GetPublisherPeerConnection(), r.LocalParticipant.GetSubscriberPeerConnection()
	say("subscriber_connected_at_return", s.ICEConnectionState() == webrtc.ICEConnectionStateConnected)
	say("publisher_connected_at_return", p.ICEConnectionState() == webrtc.ICEConnectionStateConnected)
	must(os.MkdirAll(out, 0o755))
	time.Sleep(500 * time.Millisecond)
	save(out, "first-offer", p.LocalDescription())
	save(out, "answer", s.LocalDescription())
	stop := make(chan struct{})
	if publish {
		track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
		must(err)
		_, err = r.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{
			Name: "music", Source: livekit.TrackSource_MICROPHONE, Stereo: true, DisableDTX: true, Encryption: livekit.Encryption_GCM,
		})
		say("published", err == nil)
		for p.ConnectionState() != webrtc.PeerConnectionStateConnected {
			time.Sleep(10 * time.Millisecond)
		}
		save(out, "audio-offer", p.LocalDescription())
		go func() {
			t := time.NewTicker(20 * time.Millisecond)
			defer t.Stop()
			for {
				select {
				case <-stop:
					return
				case <-t.C:
					_ = track.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond}, nil)
				}
			}
		}()
	}
	time.Sleep(time.Duration(seconds * float64(time.Second)))
	watch.say()
	close(stop)
	r.Disconnect()
	time.Sleep(500 * time.Millisecond)
}

func fail(a []string) {
	limit := 30000
	if len(a) > 2 {
		limit, _ = strconv.Atoi(a[2])
	}
	ctx := context.Background()
	if len(a) > 3 {
		ms, _ := strconv.Atoi(a[3])
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, time.Duration(ms)*time.Millisecond)
		defer cancel()
	}
	r := lksdk.NewRoom(&lksdk.RoomCallback{})
	done := make(chan error, 1)
	t0 := time.Now()
	go func() {
		done <- r.JoinWithContextAndToken(ctx, a[0], a[1], lksdk.WithConnectTimeout(10*time.Second))
	}()
	select {
	case err := <-done:
		ms := time.Since(t0).Milliseconds()
		if err == nil {
			fmt.Printf("joined\t%d\n", ms)
		} else {
			fmt.Printf("error\t%v\t%d\n", err, ms)
		}
	case <-time.After(time.Duration(limit) * time.Millisecond):
		fmt.Printf("pending\t%d\n", time.Since(t0).Milliseconds())
	}
}

func main() {
	if os.Getenv("LK_DEBUG") != "" {
		logger.InitFromConfig(&logger.Config{Level: "debug"}, "goref")
		lksdk.SetLogger(logger.GetLogger())
	} else {
		lksdk.SetLogger(logger.GetDiscardLogger())
	}
	a := os.Args[2:]
	switch os.Args[1] {
	case "join":
		join(a)
	case "fail":
		fail(a)
	case "token":
		fmt.Println(token(a[0], a[1], a[2], a[3]))
	case "list":
		c := lksdk.NewRoomServiceClient(a[0], a[1], a[2])
		res, err := c.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: a[3]})
		must(err)
		for _, p := range res.Participants {
			b, err := protojson.MarshalOptions{EmitUnpopulated: true}.Marshal(p)
			must(err)
			fmt.Println(string(b))
		}
	}
}
