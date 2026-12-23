//go:build ignore

// Vectors for what the music bot's engine does with the server's messages
// about its own track (crates/server/src/music/lk/engine.rs): mutes, the
// resync of a mute flag that differs, TrackUnpublished. Made by
// server-sdk-go v2.19.0 against a small signalling server in this program;
// the Rust test plays the same frames to its own engine. Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-room-vectors.go \
//	  > ../crates/server/tests/lk_room_go_vectors.txt
//
// Lines are tab separated:
//
//	scenario <name> <muted in TrackPublished> <answers to audio offers held>
//	step <frame sent, or "release" the held answers> <requests that followed> <bound> <muted, or - without a publication>
//
// Requests: mute:<sid>:<flag>, and offer:<the audio section's direction>:
// <msid lines>:<ssrc lines>.
package main

import (
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/gorilla/websocket"
	"github.com/livekit/protocol/livekit"
	protoLogger "github.com/livekit/protocol/logger"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"google.golang.org/protobuf/proto"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

const join = `{"join":{"room":{"name":"r"},"participant":{"sid":"PA_x","identity":"bot"},"subscriberPrimary":true,"fastPublish":true}}`

type server struct {
	mu       sync.Mutex
	conn     *websocket.Conn
	requests []string
	muted    bool
	hold     bool
	held     []string
}

func (s *server) send(frame string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	must(s.conn.WriteMessage(websocket.TextMessage, []byte(frame)))
}

func (s *server) say(r string) {
	s.mu.Lock()
	s.requests = append(s.requests, r)
	s.mu.Unlock()
}

func (s *server) take() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	r := strings.Join(s.requests, ",")
	s.requests = nil
	return r
}

func sdpFrame(kind, sdp string) string {
	b, _ := json.Marshal(sdp)
	return fmt.Sprintf(`{"%s":{"type":"%s","sdp":%s}}`, kind, kind, b)
}

// audioSection: "offer" for one without audio, else the section's direction
// and how many msid and ssrc lines it has.
func audioSection(sdp string) string {
	i := strings.Index(sdp, "m=audio")
	if i < 0 {
		return "offer"
	}
	dir, msid, ssrc := "", 0, 0
	for n, l := range strings.Split(sdp[i:], "\r\n") {
		if n > 0 && strings.HasPrefix(l, "m=") {
			break
		}
		switch {
		case l == "a=sendrecv" || l == "a=recvonly" || l == "a=sendonly" || l == "a=inactive":
			dir = l[2:]
		case strings.HasPrefix(l, "a=msid:"):
			msid++
		case strings.HasPrefix(l, "a=ssrc:"):
			ssrc++
		}
	}
	return fmt.Sprintf("offer:%s:%d:%d", dir, msid, ssrc)
}

func (s *server) serve(w http.ResponseWriter, r *http.Request) {
	up := websocket.Upgrader{CheckOrigin: func(*http.Request) bool { return true }}
	c, err := up.Upgrade(w, r, nil)
	must(err)
	s.conn = c
	s.send(join)
	pc := func(target string) *webrtc.PeerConnection {
		p, err := webrtc.NewPeerConnection(webrtc.Configuration{})
		must(err)
		p.OnICECandidate(func(c *webrtc.ICECandidate) {
			if c == nil {
				return
			}
			b, _ := json.Marshal(c.ToJSON())
			q, _ := json.Marshal(string(b))
			s.mu.Lock()
			_ = s.conn.WriteMessage(websocket.TextMessage, []byte(fmt.Sprintf(`{"trickle":{"candidateInit":%s,"target":"%s"}}`, q, target)))
			s.mu.Unlock()
		})
		return p
	}
	publisher, subscriber := pc("PUBLISHER"), pc("SUBSCRIBER")
	_, err = subscriber.CreateDataChannel("_reliable", nil)
	must(err)
	offer, err := subscriber.CreateOffer(nil)
	must(err)
	must(subscriber.SetLocalDescription(offer))
	s.send(sdpFrame("offer", offer.SDP))
	var early [2][]webrtc.ICECandidateInit
	for {
		_, b, err := c.ReadMessage()
		if err != nil {
			_ = publisher.Close()
			_ = subscriber.Close()
			return
		}
		m := &livekit.SignalRequest{}
		must(proto.Unmarshal(b, m))
		switch q := m.Message.(type) {
		case *livekit.SignalRequest_Offer:
			audio := audioSection(q.Offer.Sdp)
			s.say(audio)
			must(publisher.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: q.Offer.Sdp}))
			for _, i := range early[0] {
				_ = publisher.AddICECandidate(i)
			}
			early[0] = nil
			ans, err := publisher.CreateAnswer(nil)
			must(err)
			must(publisher.SetLocalDescription(ans))
			frame := sdpFrame("answer", ans.SDP)
			s.mu.Lock()
			held := s.hold && audio != "offer"
			if held {
				s.held = append(s.held, frame)
			}
			s.mu.Unlock()
			if !held {
				s.send(frame)
			}
		case *livekit.SignalRequest_Answer:
			must(subscriber.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: q.Answer.Sdp}))
			for _, i := range early[1] {
				_ = subscriber.AddICECandidate(i)
			}
			early[1] = nil
		case *livekit.SignalRequest_Trickle:
			var i webrtc.ICECandidateInit
			must(json.Unmarshal([]byte(q.Trickle.CandidateInit), &i))
			p, n := publisher, 0
			if q.Trickle.Target == livekit.SignalTarget_SUBSCRIBER {
				p, n = subscriber, 1
			}
			if p.RemoteDescription() == nil {
				early[n] = append(early[n], i)
			} else {
				_ = p.AddICECandidate(i)
			}
		case *livekit.SignalRequest_AddTrack:
			s.send(fmt.Sprintf(`{"trackPublished":{"cid":"%s","track":{"sid":"TR_srv","muted":%v}}}`, q.AddTrack.Cid, s.muted))
		case *livekit.SignalRequest_Mute:
			s.say(fmt.Sprintf("mute:%s:%v", q.Mute.Sid, q.Mute.Muted))
		}
	}
}

func update(sid, identity, track string, muted bool, version int) string {
	return fmt.Sprintf(`{"update":{"participants":[{"sid":"%s","identity":"%s","version":%d,"tracks":[{"sid":"%s","muted":%v}]}]}}`,
		sid, identity, version, track, muted)
}

func run(name string, muted, hold bool, steps []string) {
	fmt.Printf("scenario\t%s\t%v\t%v\n", name, muted, hold)
	s := &server{muted: muted, hold: hold}
	l, err := net.Listen("tcp", "127.0.0.1:0")
	must(err)
	go func() { _ = http.Serve(l, http.HandlerFunc(s.serve)) }()
	room, err := lksdk.ConnectToRoomWithToken("ws://"+l.Addr().String(), "tok", lksdk.NewRoomCallback(),
		lksdk.WithLogger(protoLogger.GetDiscardLogger()))
	must(err)
	track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	must(err)
	_, err = room.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "music"})
	must(err)
	for i := 0; !hold && !track.IsBound() && i < 500; i++ {
		time.Sleep(10 * time.Millisecond)
	}
	time.Sleep(200 * time.Millisecond)
	s.take()
	for _, frame := range steps {
		if frame == "release" {
			s.mu.Lock()
			held := s.held
			s.held, s.hold = nil, false
			s.mu.Unlock()
			for _, h := range held {
				s.send(h)
			}
		} else {
			s.send(frame)
		}
		time.Sleep(400 * time.Millisecond)
		state := "-"
		for _, p := range room.LocalParticipant.TrackPublications() {
			state = fmt.Sprint(p.IsMuted())
		}
		fmt.Printf("step\t%s\t%s\t%v\t%s\n", frame, s.take(), track.IsBound(), state)
	}
	room.Disconnect()
	_ = l.Close()
}

func main() {
	const moved = `{"roomMoved":{"room":{"name":"r2","sid":"RM_2"},"token":"tok2","participant":{"sid":"PA_new","identity":"bot","version":4,"tracks":[{"sid":"TR_srv","muted":true}]}}}`
	const mute = `{"mute":{"sid":"%s","muted":%v}}`
	gone := `{"trackUnpublished":{"trackSid":"%s"}}`
	run("mutes", false, false, []string{
		update("PA_x", "bot", "TR_srv", true, 3),
		update("PA_new", "bot", "TR_srv", true, 3),
		update("PA_x", "somebody", "TR_srv", true, 3),
		update("PA_new", "bot", "TR_srv", false, 3),
		fmt.Sprintf(mute, "TR_other", true),
		update("PA_new", "bot", "TR_srv", false, 3),
		fmt.Sprintf(mute, "TR_srv", true),
		update("PA_new", "bot", "TR_srv", true, 3),
		update("PA_new", "bot", "TR_srv", false, 3),
		update("PA_new", "bot", "TR_other", false, 3),
		fmt.Sprintf(mute, "TR_srv", false),
		update("PA_new", "bot", "TR_srv", true, 1),
		moved,
		fmt.Sprintf(gone, "TR_other"),
		fmt.Sprintf(gone, "TR_srv"),
		fmt.Sprintf(gone, "TR_srv"),
		update("PA_new", "bot", "TR_srv", true, 5),
	})
	run("published-muted", true, false, []string{
		update("PA_x", "bot", "TR_srv", true, 3),
		update("PA_x", "bot", "TR_srv", false, 3),
	})
	run("unpublished-before-the-answer", false, true, []string{
		fmt.Sprintf(gone, "TR_srv"),
		"release",
	})
}
