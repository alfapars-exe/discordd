// Package-internal half of tools/lk-engine-vectors.go: compiled into a
// scratch copy of server-sdk-go v2.19.0's lksdk package (nothing in the
// module cache is changed), so that the unexported connectionManager and
// PCTransport.createAndSendOffer can be driven. See lk-engine-vectors.go for
// how to run it and what the lines mean.
package lksdk

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/livekit/protocol/livekit"
	protoLogger "github.com/livekit/protocol/logger"
	"github.com/pion/webrtc/v4"
	"google.golang.org/protobuf/proto"

	"github.com/livekit/server-sdk-go/v2/signalling"
)

var zzStates = []connectionManagerState{
	connectionManagerStateInitial,
	connectionManagerStateConnected,
	connectionManagerStateResuming,
	connectionManagerStateReconnecting,
	connectionManagerStateClosed,
}

func zzRegions() *livekit.RegionSettings {
	return &livekit.RegionSettings{Regions: []*livekit.RegionInfo{{Region: "r1", Url: "https://r1.example"}}}
}

// ZZConnectionManagerVectors: every operation of the connection manager
// from every state, with and without a running recovery worker and stored
// region settings.
//
//	cm <state> <recovering 0|1> <regions 0|1> <op> <result> <state'> <recovering'> <regions'>
func ZZConnectionManagerVectors(w io.Writer) {
	ops := []string{
		"reconnect", "reconnect+regions", "resume", "resume+regions",
		"setReconnecting", "setConnected", "setResumed", "setClosed",
		"shouldContinue", "stopRecovery", "isReconnecting", "isRecovering",
		"roomState", "plan",
	}
	for _, st := range zzStates {
		for _, rec := range []bool{false, true} {
			for _, reg := range []bool{false, true} {
				for _, op := range ops {
					c := newConnectionManager(newRegionURLProvider())
					c.setIncomingRequestParams(context.Background(), "ws://127.0.0.1:7880", "tok",
						&signalling.ConnectParams{AutoSubscribe: true, ConnectTimeout: 10 * time.Second}, false)
					c.state = st
					c.recovering = rec
					if reg {
						c.regionSettings = zzRegions()
					}
					result := "-"
					switch op {
					case "reconnect":
						result = fmt.Sprint(c.requestRecovery(true, nil))
					case "reconnect+regions":
						result = fmt.Sprint(c.requestRecovery(true, zzRegions()))
					case "resume":
						result = fmt.Sprint(c.requestRecovery(false, nil))
					case "resume+regions":
						result = fmt.Sprint(c.requestRecovery(false, zzRegions()))
					case "setReconnecting":
						c.setReconnecting(nil)
					case "setConnected":
						c.setConnected(&livekit.RegionInfo{Region: cOriginalRegion, Url: "ws://127.0.0.1:7880"})
					case "setResumed":
						c.setResumed(&livekit.RegionInfo{Region: cOriginalRegion, Url: "ws://127.0.0.1:7880"})
					case "setClosed":
						c.setClosed()
					case "shouldContinue":
						result = fmt.Sprint(c.recoveryWorkerShouldContinue())
					case "stopRecovery":
						c.stopRecoveryWorker()
					case "isReconnecting":
						result = fmt.Sprint(c.isReconnectingState())
					case "isRecovering":
						result = fmt.Sprint(c.isRecovering())
					case "roomState":
						// room.go ConnectionState
						switch c.currentState() {
						case connectionManagerStateInitial, connectionManagerStateClosed:
							result = string(ConnectionStateDisconnected)
						case connectionManagerStateResuming, connectionManagerStateReconnecting:
							result = string(ConnectionStateReconnecting)
						case connectionManagerStateConnected:
							result = string(ConnectionStateConnected)
						}
					case "plan":
						plan, err := c.getConnectionPlan()
						if err != nil {
							result = "err:" + err.Error()
						} else {
							var parts []string
							for _, a := range plan {
								_, dl := a.ctx.Deadline()
								kind := "caller"
								if a.ctx == context.Background() {
									kind = "background"
								}
								parts = append(parts, fmt.Sprintf("%s|%s|%s|%v|%v", a.region.Region, a.region.Url, kind, dl, a.backoffWait))
							}
							result = strings.Join(parts, ",")
						}
					}
					fmt.Fprintf(w, "cm\t%d\t%d\t%d\t%s\t%s\t%d\t%d\t%d\n", st, b2i(rec), b2i(reg), op, result,
						c.state, b2i(c.recovering), b2i(c.regionSettings != nil))
				}
			}
		}
	}
}

func b2i(b bool) int {
	if b {
		return 1
	}
	return 0
}

// zzPublisher builds the publisher transport as createPublisherPCLocked
// does: NewPCTransport with IsSender, then _lossy and _reliable.
func zzPublisher(offers *[]webrtc.SessionDescription) (*PCTransport, error) {
	t, err := NewPCTransport(PCTransportParams{
		Configuration: webrtc.Configuration{},
		OnRTTUpdate:   func(uint32) {},
		IsSender:      true,
	})
	if err != nil {
		return nil, err
	}
	t.SetLogger(logger)
	t.OnOffer = func(sd webrtc.SessionDescription) { *offers = append(*offers, sd) }
	f, tr := false, true
	one := uint16(1)
	if _, err := t.pc.CreateDataChannel(lossyDataChannelName, &webrtc.DataChannelInit{Ordered: &f, MaxRetransmits: &one}); err != nil {
		return nil, err
	}
	if _, err := t.pc.CreateDataChannel(reliableDataChannelName, &webrtc.DataChannelInit{Ordered: &tr}); err != nil {
		return nil, err
	}
	return t, nil
}

func zzAnswer(remote *webrtc.PeerConnection, offer webrtc.SessionDescription) (webrtc.SessionDescription, error) {
	if err := remote.SetRemoteDescription(offer); err != nil {
		return webrtc.SessionDescription{}, err
	}
	ans, err := remote.CreateAnswer(nil)
	if err != nil {
		return webrtc.SessionDescription{}, err
	}
	if err := remote.SetLocalDescription(ans); err != nil {
		return webrtc.SessionDescription{}, err
	}
	return ans, nil
}

func zzUfrag(sdp string) string {
	for _, l := range strings.Split(sdp, "\r\n") {
		if strings.HasPrefix(l, "a=ice-ufrag:") {
			return strings.TrimPrefix(l, "a=ice-ufrag:")
		}
	}
	return ""
}

func zzWaitGathered(pc *webrtc.PeerConnection) {
	for i := 0; i < 500 && pc.ICEGatheringState() != webrtc.ICEGatheringStateComplete; i++ {
		time.Sleep(10 * time.Millisecond)
	}
}

// ZZNegotiationVectors: PCTransport's offer rules (transport.go:432-503).
//
//	neg <scenario> <step> <offers so far> <signaling state> <extra>
func ZZNegotiationVectors(w io.Writer) error {
	emit := func(sc, step string, n int, t *PCTransport, extra string) {
		fmt.Fprintf(w, "neg\t%s\t%s\t%d\t%s\t%s\n", sc, step, n, t.pc.SignalingState(), extra)
	}

	// debounce: three Negotiate calls within 20 ms make one offer, sent
	// 20 ms after the last call (trailing).
	{
		var offers []webrtc.SessionDescription
		t, err := zzPublisher(&offers)
		if err != nil {
			return err
		}
		t.Negotiate()
		time.Sleep(5 * time.Millisecond)
		t.Negotiate()
		time.Sleep(5 * time.Millisecond)
		last := time.Now()
		t.Negotiate()
		for i := 0; i < 100 && len(offers) == 0; i++ {
			time.Sleep(time.Millisecond)
		}
		after := time.Since(last)
		time.Sleep(200 * time.Millisecond)
		emit("debounce", "three-calls", len(offers), t, fmt.Sprintf("after>=20ms=%v", after >= 20*time.Millisecond))
		t.Close()
	}

	// deferred: an offer asked for in have-local-offer waits for the answer.
	var remote *webrtc.PeerConnection
	{
		var offers []webrtc.SessionDescription
		t, err := zzPublisher(&offers)
		if err != nil {
			return err
		}
		remote, err = webrtc.NewPeerConnection(webrtc.Configuration{})
		if err != nil {
			return err
		}
		if err := t.createAndSendOffer(nil); err != nil {
			return err
		}
		emit("deferred", "first", len(offers), t, fmt.Sprintf("renegotiate=%v", t.renegotiate))
		if err := t.createAndSendOffer(nil); err != nil {
			return err
		}
		emit("deferred", "second-in-have-local-offer", len(offers), t, fmt.Sprintf("renegotiate=%v", t.renegotiate))
		ans, err := zzAnswer(remote, offers[0])
		if err != nil {
			return err
		}
		if err := t.SetRemoteDescription(ans); err != nil {
			return err
		}
		for i := 0; i < 200 && len(offers) < 2; i++ {
			time.Sleep(time.Millisecond)
		}
		emit("deferred", "after-answer", len(offers), t, fmt.Sprintf("renegotiate=%v", t.renegotiate))

		// restart: an ICE-restart offer in have-local-offer rolls back to the
		// current remote description first, then offers with new credentials.
		ans2, err := zzAnswer(remote, offers[1])
		if err != nil {
			return err
		}
		if err := t.SetRemoteDescription(ans2); err != nil {
			return err
		}
		zzWaitGathered(t.pc)
		if err := t.createAndSendOffer(nil); err != nil {
			return err
		}
		emit("restart", "plain-offer", len(offers), t, "")
		before := zzUfrag(offers[len(offers)-1].SDP)
		errText := "nil"
		if err := t.createAndSendOffer(&webrtc.OfferOptions{ICERestart: true}); err != nil {
			errText = err.Error()
		}
		emit("restart", "restart-in-have-local-offer", len(offers), t,
			fmt.Sprintf("err=%s ufrag-changed=%v", errText, zzUfrag(offers[len(offers)-1].SDP) != before))

		t.Close()
		errText = "nil"
		if err := t.createAndSendOffer(nil); err != nil {
			errText = err.Error()
		}
		emit("closed", "offer-after-close", len(offers), t, "err="+errText)
		_ = remote.Close()
	}
	return nil
}

// ZZOffers: the publisher's offers as createPublisherPCLocked and
// PublishTrack shape them: the data-only first offer, then the offer after
// AddTrack(Opus 48000/2) with the codec preferences Opus first.
//
//	sdp <name> <hex SDP>
func ZZOffers(w io.Writer) error {
	var offers []webrtc.SessionDescription
	t, err := zzPublisher(&offers)
	if err != nil {
		return err
	}
	defer t.Close()
	if err := t.createAndSendOffer(nil); err != nil {
		return err
	}
	fmt.Fprintf(w, "sdp\tpublisher-first\t%x.\n", offers[0].SDP)

	remote, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		return err
	}
	defer remote.Close()
	ans, err := zzAnswer(remote, offers[0])
	if err != nil {
		return err
	}
	if err := t.SetRemoteDescription(ans); err != nil {
		return err
	}
	track, err := NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	if err != nil {
		return err
	}
	sender, err := t.pc.AddTrack(track)
	if err != nil {
		return err
	}
	for _, tr := range t.pc.GetTransceivers() {
		if tr.Sender() == sender {
			codecs := append([]webrtc.RTPCodecParameters{}, sender.GetParameters().Codecs...)
			for i, c := range codecs {
				if strings.EqualFold(c.MimeType, webrtc.MimeTypeOpus) {
					codecs[0], codecs[i] = codecs[i], codecs[0]
					break
				}
			}
			if err := tr.SetCodecPreferences(codecs); err != nil {
				return err
			}
		}
	}
	if err := t.createAndSendOffer(nil); err != nil {
		return err
	}
	fmt.Fprintf(w, "sdp\tpublisher-audio\t%x.\n", offers[len(offers)-1].SDP)

	// A subscriber's media engine: every codec it can accept, audio and
	// video, as a receive-only offer shows them.
	sub, err := NewPCTransport(PCTransportParams{Configuration: webrtc.Configuration{}})
	if err != nil {
		return err
	}
	defer sub.Close()
	sub.SetLogger(logger)
	recv := webrtc.RTPTransceiverInit{Direction: webrtc.RTPTransceiverDirectionRecvonly}
	for _, k := range []webrtc.RTPCodecType{webrtc.RTPCodecTypeAudio, webrtc.RTPCodecTypeVideo} {
		if _, err := sub.pc.AddTransceiverFromKind(k, recv); err != nil {
			return err
		}
	}
	offer, err := sub.pc.CreateOffer(nil)
	if err != nil {
		return err
	}
	fmt.Fprintf(w, "sdp\tsubscriber-kinds\t%x.\n", offer.SDP)
	return nil
}

// ZZDtlsRetransmissions: a subscriber's ClientHellos when nothing answers
// them. The peer is reached through a relay that passes STUN and drops
// DTLS; the gaps are rounded to 50 ms.
//
//	dtls <gaps in ms, first to last, comma separated>
func ZZDtlsRetransmissions(w io.Writer, run time.Duration) error {
	peer, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		return err
	}
	defer peer.Close()
	if _, err := peer.CreateDataChannel("x", nil); err != nil {
		return err
	}
	offer, err := peer.CreateOffer(nil)
	if err != nil {
		return err
	}
	if err := peer.SetLocalDescription(offer); err != nil {
		return err
	}
	zzWaitGathered(peer)
	var target *net.UDPAddr
	var bare []string
	for _, l := range strings.Split(peer.LocalDescription().SDP, "\r\n") {
		if strings.HasPrefix(l, "a=candidate:") {
			f := strings.Fields(l)
			if ip := net.ParseIP(f[4]); ip != nil && ip.To4() != nil && target == nil {
				port, _ := strconv.Atoi(f[5])
				target = &net.UDPAddr{IP: ip, Port: port}
			}
			continue
		}
		if l != "a=end-of-candidates" {
			bare = append(bare, l)
		}
	}
	if target == nil {
		return fmt.Errorf("no IPv4 host candidate")
	}
	near, err := net.ListenUDP("udp4", &net.UDPAddr{IP: target.IP})
	if err != nil {
		return err
	}
	defer near.Close()
	far, err := net.ListenUDP("udp4", &net.UDPAddr{IP: target.IP})
	if err != nil {
		return err
	}
	defer far.Close()
	var mu sync.Mutex
	var bot *net.UDPAddr
	var hellos []time.Time
	go func() {
		b := make([]byte, 2048)
		for {
			n, from, err := near.ReadFromUDP(b)
			if err != nil {
				return
			}
			if n > 0 && b[0] >= 20 && b[0] <= 63 {
				mu.Lock()
				hellos = append(hellos, time.Now())
				mu.Unlock()
				continue
			}
			mu.Lock()
			bot = from
			mu.Unlock()
			_, _ = far.WriteToUDP(b[:n], target)
		}
	}()
	go func() {
		b := make([]byte, 2048)
		for {
			n, _, err := far.ReadFromUDP(b)
			if err != nil {
				return
			}
			mu.Lock()
			to := bot
			mu.Unlock()
			if to != nil && n > 0 && b[0] < 20 {
				_, _ = near.WriteToUDP(b[:n], to)
			}
		}
	}()

	t, err := NewPCTransport(PCTransportParams{Configuration: webrtc.Configuration{}})
	if err != nil {
		return err
	}
	defer t.Close()
	t.SetLogger(logger)
	if err := t.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: strings.Join(bare, "\r\n")}); err != nil {
		return err
	}
	ans, err := t.pc.CreateAnswer(nil)
	if err != nil {
		return err
	}
	if err := t.pc.SetLocalDescription(ans); err != nil {
		return err
	}
	if err := peer.SetRemoteDescription(ans); err != nil {
		return err
	}
	mid, idx := "0", uint16(0)
	c := fmt.Sprintf("candidate:1 1 udp 2130706431 %s %d typ host", target.IP, near.LocalAddr().(*net.UDPAddr).Port)
	if err := t.AddICECandidate(webrtc.ICECandidateInit{Candidate: c, SDPMid: &mid, SDPMLineIndex: &idx}); err != nil {
		return err
	}
	time.Sleep(run)
	mu.Lock()
	defer mu.Unlock()
	var gaps []string
	for i := 1; i < len(hellos); i++ {
		gaps = append(gaps, fmt.Sprint((hellos[i].Sub(hellos[i-1]).Milliseconds()+25)/50*50))
	}
	fmt.Fprintf(w, "dtls\t%s\n", strings.Join(gaps, ","))
	return nil
}

// ZZTCPPassive: whether a remote passive TCP candidate at a routable
// address of this machine is dialled, by the SDK's transport and, to show
// that the listener would notice, by pion told to use TCP.
//
//	tcp-passive <sdk|control> dialled=<bool>
func ZZTCPPassive(w io.Writer) error {
	peer, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		return err
	}
	defer peer.Close()
	if _, err := peer.CreateDataChannel("x", nil); err != nil {
		return err
	}
	offer, err := peer.CreateOffer(nil)
	if err != nil {
		return err
	}
	conn, err := net.Dial("udp4", "192.0.2.1:9") // sends nothing: the local address of the default route
	if err != nil {
		return err
	}
	ip := conn.LocalAddr().(*net.UDPAddr).IP
	_ = conn.Close()
	run := func(name string, pc *webrtc.PeerConnection) error {
		l, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: ip})
		if err != nil {
			return err
		}
		defer l.Close()
		if err := pc.SetRemoteDescription(offer); err != nil {
			return err
		}
		ans, err := pc.CreateAnswer(nil)
		if err != nil {
			return err
		}
		if err := pc.SetLocalDescription(ans); err != nil {
			return err
		}
		mid, idx := "0", uint16(0)
		c := fmt.Sprintf("candidate:1 1 tcp 1671430143 %s %d typ host tcptype passive", ip, l.Addr().(*net.TCPAddr).Port)
		if err := pc.AddICECandidate(webrtc.ICECandidateInit{Candidate: c, SDPMid: &mid, SDPMLineIndex: &idx}); err != nil {
			return err
		}
		_ = l.SetDeadline(time.Now().Add(3 * time.Second))
		c2, err := l.Accept()
		if err == nil {
			_ = c2.Close()
		}
		fmt.Fprintf(w, "tcp-passive\t%s\tdialled=%v\n", name, err == nil)
		return nil
	}
	t, err := NewPCTransport(PCTransportParams{Configuration: webrtc.Configuration{}})
	if err != nil {
		return err
	}
	defer t.Close()
	t.SetLogger(logger)
	if err := run("sdk", t.pc); err != nil {
		return err
	}
	se := webrtc.SettingEngine{}
	se.SetNetworkTypes([]webrtc.NetworkType{webrtc.NetworkTypeUDP4, webrtc.NetworkTypeTCP4})
	control, err := webrtc.NewAPI(webrtc.WithSettingEngine(se)).NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		return err
	}
	defer control.Close()
	return run("control", control)
}

// zzWorker is the engine's room and its signal transport in one, scripted:
// the n-th dial, a join or a resume, does what the n-th word says.
type zzWorker struct {
	engineHandler
	e      *RTCEngine
	mu     sync.Mutex
	script []string
	during string // what OnResumed still has to do
	last   time.Time
	events []string
	done   chan struct{}
}

func (z *zzWorker) note(what string) {
	z.mu.Lock()
	defer z.mu.Unlock()
	now := time.Now()
	z.events = append(z.events, fmt.Sprintf("%s+%d", what, now.Sub(z.last).Round(100*time.Millisecond).Milliseconds()))
	z.last = now
}
func (z *zzWorker) OnRestarting() { z.note("restarting") }
func (z *zzWorker) OnResuming()   { z.note("resuming") }
func (z *zzWorker) OnResumed() {
	z.note("resumed")
	if z.during != "" {
		z.e.handleDisconnect("script", z.during == "full", nil)
		z.during = ""
	}
}
func (z *zzWorker) OnDisconnected(r livekit.DisconnectReason) {
	z.note("disconnected")
	z.e.Close()
	select {
	case z.done <- struct{}{}:
	default:
	}
}
func (z *zzWorker) SetLogger(protoLogger.Logger)    {}
func (z *zzWorker) Start()                          {}
func (z *zzWorker) IsStarted() bool                 { return false }
func (z *zzWorker) Close()                          {}
func (z *zzWorker) SendMessage(proto.Message) error { return nil }
func (z *zzWorker) dial(kind string) error {
	z.note(kind)
	word := "fail"
	if len(z.script) > 0 {
		word, z.script = z.script[0], z.script[1:]
	}
	switch word {
	case "ok":
		return nil
	case "ok/full", "ok/resume":
		z.during = strings.TrimPrefix(word, "ok/")
		return nil
	case "full":
		// A Leave{RECONNECT} instead of an answer.
		z.e.handleDisconnect("script", true, nil)
	case "close":
		z.e.Close()
	case "leave":
		// Leave{DISCONNECT} (engine.go:1628-1630).
		z.e.Close()
		z.OnDisconnected(livekit.DisconnectReason_ROOM_DELETED)
	}
	return errors.New(word)
}
func (z *zzWorker) Join(context.Context, string, string, signalling.ConnectParams, []*livekit.AddTrackRequest, webrtc.SessionDescription) error {
	err := z.dial("join")
	if err == nil {
		z.connect()
	}
	return err
}
func (z *zzWorker) Reconnect(context.Context, string, string, signalling.ConnectParams, string) error {
	return z.dial("resume")
}

// connect gives the engine a transport that is connected to a peer here: as
// the primary subscriber, so that a resume without a publication sends no
// offer, which nobody would answer.
func (z *zzWorker) connect() {
	fail := func(err error) {
		if err != nil {
			panic(err)
		}
	}
	var offers []webrtc.SessionDescription
	p, err := zzPublisher(&offers)
	fail(err)
	fail(p.createAndSendOffer(nil))
	zzWaitGathered(p.pc)
	remote, err := webrtc.NewPeerConnection(webrtc.Configuration{})
	fail(err)
	_, err = zzAnswer(remote, *p.pc.LocalDescription())
	fail(err)
	zzWaitGathered(remote)
	fail(p.SetRemoteDescription(*remote.LocalDescription()))
	s, err := NewPCTransport(PCTransportParams{OnRTTUpdate: func(uint32) {}})
	fail(err)
	s.SetLogger(logger)
	for !p.IsConnected() {
		time.Sleep(5 * time.Millisecond)
	}
	z.e.pclock.Lock()
	z.e.publisher, z.e.subscriber, z.e.subscriberPrimary = s, p, true
	z.e.pclock.Unlock()
	z.mu.Lock()
	z.last = time.Now()
	z.mu.Unlock()
}

// ZZRecoveryVectors: the recovery worker's loop (engine.go:841-924) with
// scripted dials. One line each:
//
//	rec <script> <event>+<ms since the one before, to 100>...
//
// The script starts with what asks for the recovery (resume, full), then a
// word for each dial; a dial without one fails. The scenarios run side by
// side: one that gives up takes a minute.
func ZZRecoveryVectors(w io.Writer) error {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	// validate passes at once.
	go func() { _ = http.Serve(l, http.HandlerFunc(func(http.ResponseWriter, *http.Request) {})) }()
	scripts := []string{
		"resume ok",
		"resume",
		"full",
		"full ok",
		"resume fail ok",
		"resume full ok",
		"full fail fail ok",
		"resume ok/resume ok",
		"resume ok/full ok",
		"resume ok/full fail fail ok",
		"full close",
		"full fail fail close",
		"resume close",
		"full leave",
		"resume leave",
		"resume fail leave",
	}
	lines := make([]string, len(scripts))
	var wg sync.WaitGroup
	for i, script := range scripts {
		wg.Add(1)
		go func() {
			defer wg.Done()
			words := strings.Split(script, " ")
			z := &zzWorker{script: words[1:], done: make(chan struct{}, 2)}
			z.e = NewRTCEngine(false, z, func() string { return "PA_1" }, nil)
			z.e.signalTransport = z
			region := &livekit.RegionInfo{Region: cOriginalRegion, Url: "ws://" + l.Addr().String()}
			z.e.connectionManager.setIncomingRequestParams(context.Background(), region.Url, "tok", &signalling.ConnectParams{ConnectTimeout: 10 * time.Second}, true)
			z.connect()
			z.e.connectionManager.setConnected(region)
			z.e.handleDisconnect("script", words[0] == "full", nil)
			// Until the worker has ended, and whatever comes of it.
			for z.e.connectionManager.isRecovering() {
				time.Sleep(20 * time.Millisecond)
			}
			time.Sleep(500 * time.Millisecond)
			z.mu.Lock()
			lines[i] = fmt.Sprintf("rec\t%s\t%s", script, strings.Join(z.events, " "))
			z.mu.Unlock()
			z.e.Close()
		}()
	}
	wg.Wait()
	for _, line := range lines {
		fmt.Fprintln(w, line)
	}
	return nil
}
