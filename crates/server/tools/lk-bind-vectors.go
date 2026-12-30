//go:build ignore

// Writes the binding half of U7 for crates/server/src/music/lk/track.rs:
// server-sdk-go v2.19.0's LocalTrack, made as music_bot_pipeline.go:91-95
// makes it, driven through Bind and Unbind with a fake TrackLocalContext.
//
// A line: step, WriteSample's error, packets that came out, and of the last
// one SSRC, payload type, marker, and whether sequence and timestamp go on
// from the packet before (seq+1, ts+960) or are new.
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-bind-vectors.go > ../crates/server/tests/lk_bind_go_vectors.txt
package main

import (
	"fmt"
	"io"
	"time"

	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/interceptor"
	"github.com/pion/rtp"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
)

type writer struct {
	err  error
	pkts []rtp.Header
}

func (w *writer) WriteRTP(h *rtp.Header, p []byte) (int, error) {
	if w.err != nil {
		return 0, w.err
	}
	w.pkts = append(w.pkts, *h)
	return len(p), nil
}
func (w *writer) Write(b []byte) (int, error) { return len(b), nil }

type ended struct{}

func (ended) Read([]byte, interceptor.Attributes) (int, interceptor.Attributes, error) {
	return 0, nil, io.EOF
}

type binding struct {
	w    *writer
	id   string
	ssrc webrtc.SSRC
	pt   webrtc.PayloadType
}

func (b binding) CodecParameters() []webrtc.RTPCodecParameters {
	return []webrtc.RTPCodecParameters{{RTPCodecCapability: webrtc.RTPCodecCapability{
		MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2,
		SDPFmtpLine: "minptime=10;useinbandfec=1"}, PayloadType: b.pt}}
}
func (binding) HeaderExtensions() []webrtc.RTPHeaderExtensionParameter { return nil }
func (b binding) SSRC() webrtc.SSRC                                    { return b.ssrc }
func (binding) SSRCRetransmission() webrtc.SSRC                        { return 0 }
func (binding) SSRCForwardErrorCorrection() webrtc.SSRC                { return 0 }
func (b binding) WriteStream() webrtc.TrackLocalWriter                 { return b.w }
func (b binding) ID() string                                           { return b.id }
func (binding) RTCPReader() interceptor.RTCPReader                     { return ended{} }

func main() {
	track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{
		MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	if err != nil {
		panic(err)
	}
	w := &writer{}
	var last *rtp.Header
	write := func(step string) {
		n := len(w.pkts)
		err := track.WriteSample(media.Sample{Data: []byte{1, 2, 3, 4}, Duration: 20 * time.Millisecond}, nil)
		if len(w.pkts) == n {
			fmt.Printf("%s\t%v\t0\n", step, err)
			return
		}
		h := w.pkts[len(w.pkts)-1]
		order := "new"
		if last != nil && h.SequenceNumber == last.SequenceNumber+1 && h.Timestamp == last.Timestamp+960 {
			order = "next"
		}
		last = &h
		fmt.Printf("%s\t%v\t%d\t%d\t%d\t%v\t%s\n", step, err, len(w.pkts)-n, h.SSRC, h.PayloadType, h.Marker, order)
	}
	bind := func(b binding) {
		if _, err := track.Bind(b); err != nil {
			panic(err)
		}
	}
	write("unbound")
	first := binding{w, "one", 1001, 109}
	bind(first)
	write("bound")
	write("bound-again")
	if err := track.Unbind(first); err != nil {
		panic(err)
	}
	write("after-unbind")
	bind(binding{w, "two", 1001, 111})
	write("rebound")
	write("rebound-again")
	w.err = io.ErrClosedPipe
	write("closed-pipe")
}
