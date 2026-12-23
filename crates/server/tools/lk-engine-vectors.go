//go:build ignore

// Vectors for the music bot's LiveKit engine in Rust
// (crates/server/src/music/lk/{engine,pc,xr}.rs), made by the libraries the
// Go server links: server-sdk-go v2.19.0 (connectionManager, PCTransport),
// pion/webrtc v4.2.26 and livekit/mediatransportutil's RTTFromXR
// interceptor.
//
// The connection manager and createAndSendOffer are unexported, so the
// lksdk half (tools/lk-engine-vectors_lksdk.go) is compiled into a copy of
// the lksdk package in a scratch directory (go's -overlay refuses files in
// the module cache); a throwaway module replaces server-sdk-go with that
// copy. Nothing in the module cache or in server/ changes. Run from server/
// (Git Bash), W being any empty scratch directory:
//
//	LKSDK=$(GOFLAGS=-mod=mod GOPROXY=off go list -m -f '{{.Dir}}' github.com/livekit/server-sdk-go/v2)
//	mkdir -p $W/main; cp -r "$LKSDK" $W/lksdk; chmod -R u+w $W/lksdk
//	cp ../crates/server/tools/lk-engine-vectors_lksdk.go $W/lksdk/zz_engine_vectors.go
//	sed 's#^module .*#module lkvec#' go.mod > $W/main/go.mod
//	echo 'replace github.com/livekit/server-sdk-go/v2 => ../lksdk' >> $W/main/go.mod
//	cp go.sum $W/main/; cp ../crates/server/tools/lk-engine-vectors.go $W/main/main.go
//	(cd $W/main && GOFLAGS=-mod=mod GOPROXY=off go run main.go) > ../crates/server/tests/lk_engine_go_vectors.txt
//	(cd $W/main && GOFLAGS=-mod=mod GOPROXY=off go run main.go recovery) > ../crates/server/tests/lk_recovery_go_vectors.txt
//
// Lines are tab separated; hex fields end with a '.' so that an empty one
// is still a field.
//
//	cm <state> <recovering> <regions> <op> <result> <state'> <recovering'> <regions'>
//	   connection_manager.go: states 0 Initial, 1 Connected, 2 Resuming,
//	   3 Reconnecting, 4 Closed
//	neg <scenario> <step> <offers> <signaling state> <extra>   transport.go:432-503
//	sdp <name> <hex SDP>                                        the publisher's offers, a subscriber's codecs
//	dtls <gaps between a subscriber's unanswered ClientHellos in ms, to 50>
//	tcp-passive <sdk|control> dialled=<whether a passive TCP candidate is>
//	xr-case <name> <hex local ssrcs, 4 bytes each> <hex RTCP in> <hex RTCP out, one write per '|'> <onRTT calls>
//	xr-send <name> <hex remote ssrcs bound> <hex remote ssrcs unbound> <sender ssrc hex> <blocks> <first after ms, rounded to 100>
package main

import (
	"encoding/binary"
	"fmt"
	"os"
	"strings"
	"sync"
	"time"

	lkinterceptor "github.com/livekit/mediatransportutil/pkg/interceptor"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/interceptor"
	"github.com/pion/rtcp"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

func ssrcHex(ss []uint32) string {
	b := make([]byte, 4*len(ss))
	for i, s := range ss {
		binary.BigEndian.PutUint32(b[4*i:], s)
	}
	return fmt.Sprintf("%x.", b)
}

type capture struct {
	mu     sync.Mutex
	writes []string
	at     []time.Time
	pkts   [][]rtcp.Packet
}

func (c *capture) writer() interceptor.RTCPWriter {
	return interceptor.RTCPWriterFunc(func(pkts []rtcp.Packet, _ interceptor.Attributes) (int, error) {
		b, err := rtcp.Marshal(pkts)
		must(err)
		c.mu.Lock()
		c.writes = append(c.writes, fmt.Sprintf("%x", b))
		c.at = append(c.at, time.Now())
		c.pkts = append(c.pkts, pkts)
		c.mu.Unlock()
		return len(b), nil
	})
}

func xrCase(name string, locals []uint32, in []rtcp.Packet) {
	rttCalls := 0
	f := lkinterceptor.NewRTTFromXRFactory(func(uint32) { rttCalls++ })
	i, err := f.NewInterceptor("")
	must(err)
	defer i.Close()
	for _, s := range locals {
		i.BindLocalStream(&interceptor.StreamInfo{SSRC: s}, nil)
	}
	c := &capture{}
	i.BindRTCPWriter(c.writer())
	raw, err := rtcp.Marshal(in)
	must(err)
	r := i.BindRTCPReader(interceptor.RTCPReaderFunc(func(b []byte, a interceptor.Attributes) (int, interceptor.Attributes, error) {
		return copy(b, raw), a, nil
	}))
	buf := make([]byte, 1500)
	_, _, err = r.Read(buf, nil)
	must(err)
	fmt.Printf("xr-case\t%s\t%s\t%x.\t%s.\t%d\n", name, ssrcHex(locals), raw, strings.Join(c.writes, "|"), rttCalls)
}

func xrSend(name string, remotes, unbind []uint32) {
	f := lkinterceptor.NewRTTFromXRFactory(func(uint32) {})
	i, err := f.NewInterceptor("")
	must(err)
	c := &capture{}
	i.BindRTCPWriter(c.writer())
	start := time.Now()
	for _, s := range remotes {
		i.BindRemoteStream(&interceptor.StreamInfo{SSRC: s}, nil)
	}
	for _, s := range unbind {
		i.UnbindRemoteStream(&interceptor.StreamInfo{SSRC: s})
	}
	time.Sleep(1300 * time.Millisecond)
	i.Close()
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.pkts) == 0 {
		fmt.Printf("xr-send\t%s\t%s\t%s\t-\t-\t-\n", name, ssrcHex(remotes), ssrcHex(unbind))
		return
	}
	xr := c.pkts[0][0].(*rtcp.ExtendedReport)
	var blocks []string
	for _, b := range xr.Reports {
		switch rb := b.(type) {
		case *rtcp.ReceiverReferenceTimeReportBlock:
			// The NTP time of the send, checked against the wall clock.
			now := time.Now()
			ntpNow := toNtp(now)
			ok := ntpNow >= rb.NTPTimestamp && ntpNow-rb.NTPTimestamp < 2<<32
			blocks = append(blocks, fmt.Sprintf("rrtr(len=%d,ntp-recent=%v)", len(c.writes[0])/2, ok))
		default:
			blocks = append(blocks, fmt.Sprintf("%T", b))
		}
	}
	ms := (c.at[0].Sub(start).Milliseconds() + 50) / 100 * 100
	fmt.Printf("xr-send\t%s\t%s\t%s\t%08x\t%s\t%d\n", name, ssrcHex(remotes), ssrcHex(unbind), xr.SenderSSRC, strings.Join(blocks, ","), ms)
}

// mediatransportutil ToNtpTime (helpers.go:46-55).
func toNtp(t time.Time) uint64 {
	epoch := time.Date(1900, 1, 1, 0, 0, 0, 0, time.UTC)
	nsec := uint64(t.Sub(epoch))
	sec := nsec / 1e9
	nsec = (nsec - sec*1e9) << 32
	frac := nsec / 1e9
	if nsec%1e9 >= 1e9/2 {
		frac++
	}
	return sec<<32 | frac
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "recovery" {
		must(lksdk.ZZRecoveryVectors(os.Stdout))
		return
	}
	lksdk.ZZConnectionManagerVectors(os.Stdout)
	must(lksdk.ZZNegotiationVectors(os.Stdout))
	must(lksdk.ZZOffers(os.Stdout))
	must(lksdk.ZZDtlsRetransmissions(os.Stdout, 30*time.Second))
	must(lksdk.ZZTCPPassive(os.Stdout))

	rrtr := func(sender uint32, ntp uint64) *rtcp.ExtendedReport {
		return &rtcp.ExtendedReport{SenderSSRC: sender, Reports: []rtcp.ReportBlock{
			&rtcp.ReceiverReferenceTimeReportBlock{NTPTimestamp: ntp}}}
	}
	dlrr := func(sender uint32) *rtcp.ExtendedReport {
		return &rtcp.ExtendedReport{SenderSSRC: sender, Reports: []rtcp.ReportBlock{
			&rtcp.DLRRReportBlock{Reports: []rtcp.DLRRReport{{SSRC: 7, LastRR: 0x12345678, DLRR: 0x10}}}}}
	}
	xrCase("rrtr-two-locals", []uint32{0x11111111, 0x22222222}, []rtcp.Packet{rrtr(0xAABBCCDD, 0x0123456789ABCDEF)})
	xrCase("rrtr-one-local", []uint32{0x01020304}, []rtcp.Packet{rrtr(0x55667788, 0xE5F1C2D3A4B59687)})
	xrCase("rrtr-no-local", nil, []rtcp.Packet{rrtr(0xAABBCCDD, 0x0123456789ABCDEF)})
	xrCase("rr-then-rrtr", []uint32{0x11111111}, []rtcp.Packet{
		&rtcp.ReceiverReport{SSRC: 0x99999999},
		rrtr(0xAABBCCDD, 0x0000000100000002),
	})
	xrCase("dlrr-then-rrtr", []uint32{0x11111111}, []rtcp.Packet{dlrr(0x31313131), rrtr(0xAABBCCDD, 0x0123456789ABCDEF)})
	xrCase("two-rrtr-blocks", []uint32{0x11111111}, []rtcp.Packet{&rtcp.ExtendedReport{SenderSSRC: 0x0A0B0C0D, Reports: []rtcp.ReportBlock{
		&rtcp.ReceiverReferenceTimeReportBlock{NTPTimestamp: 0x1111222233334444},
		&rtcp.ReceiverReferenceTimeReportBlock{NTPTimestamp: 0x5555666677778888},
	}}})
	xrCase("dlrr-only", []uint32{0x11111111}, []rtcp.Packet{dlrr(0x31313131)})
	xrCase("rr-only", []uint32{0x11111111}, []rtcp.Packet{&rtcp.ReceiverReport{SSRC: 0x99999999}})

	xrSend("two-remotes", []uint32{0x33333333, 0x44444444}, nil)
	xrSend("unbind-first", []uint32{0x33333333, 0x44444444, 0x55555555}, []uint32{0x33333333})
	xrSend("no-remote", nil, nil)
	xrSend("all-unbound", []uint32{0x33333333}, []uint32{0x33333333})
}
