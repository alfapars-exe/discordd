//go:build ignore

// Writes the receiver reports pion's interceptor makes for a track of which
// one packet is read and every sender report is
// (crates/server/src/music/lk/unread.rs): ssrc, highest sequence number,
// fraction lost, total lost, jitter, last SR, delay since it.
//
// The clock is a made one: packet 1 at 20 ms, sender reports at 500, 1500
// and 2500 ms. webrtc-rs counts the second between reports from the first
// packet, so its reports, at 1020 and 2020 ms, are what is asked for here.
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-unread-vectors.go > ../crates/server/tests/lk_unread_go_vectors.txt
package main

import (
	"fmt"
	"sync/atomic"
	"time"

	"github.com/pion/interceptor"
	"github.com/pion/interceptor/pkg/report"
	"github.com/pion/rtcp"
	"github.com/pion/rtp"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	t0 := time.Unix(1_700_000_000, 0)
	var ms atomic.Int64
	f, err := report.NewReceiverInterceptor(
		report.ReceiverInterval(20*time.Millisecond),
		report.ReceiverNow(func() time.Time { return t0.Add(time.Duration(ms.Load()) * time.Millisecond) }),
	)
	must(err)
	i, err := f.NewInterceptor("")
	must(err)
	reports := make(chan rtcp.ReceptionReport)
	i.BindRTCPWriter(interceptor.RTCPWriterFunc(func(p []rtcp.Packet, _ interceptor.Attributes) (int, error) {
		reports <- p[0].(*rtcp.ReceiverReport).Reports[0]
		return 0, nil
	}))
	packet := func(b []byte) interceptor.RTPReaderFunc {
		return func(out []byte, a interceptor.Attributes) (int, interceptor.Attributes, error) {
			return copy(out, b), a, nil
		}
	}
	first, err := (&rtp.Packet{Header: rtp.Header{Version: 2, SSRC: 77, SequenceNumber: 65501, Timestamp: 1111}}).Marshal()
	must(err)
	track := i.BindRemoteStream(&interceptor.StreamInfo{SSRC: 77, ClockRate: 48000}, packet(first))
	buf := make([]byte, 1500)
	ms.Store(20)
	_, _, err = track.Read(buf, nil)
	must(err)
	for n, at := range []int64{1020, 2020} {
		sr, err := (&rtcp.SenderReport{SSRC: 77, NTPTime: uint64(1025+50*n) << 32}).Marshal()
		must(err)
		ms.Store(at - 520)
		_, _, err = i.BindRTCPReader(interceptor.RTCPReaderFunc(packet(sr))).Read(buf, nil)
		must(err)
		// Two reports may have been made before the clock moves.
		ms.Store(at)
		<-reports
		<-reports
		r := <-reports
		fmt.Printf("%d\t%d\t%d\t%d\t%d\t%d\t%d\n", r.SSRC, r.LastSequenceNumber, r.FractionLost, r.TotalLost, r.Jitter, r.LastSenderReport, r.Delay)
	}
}
