//go:build ignore

// Writes vectors for crates/server/src/music/lk/pump.rs, all made by Go:
//
//  1. clock: musicSampleController.WriteSample (server/services/
//     music_bot_clock.go) driven by a fake clock through scripted arrival
//     patterns. The type and botInstance.killRequestedLocked are unexported
//     in package services, so WriteSample, clockNow and waitFor are copied
//     below verbatim, on a stand-in botInstance with the fields they use.
//     The harness (fake clock, events, sink) is mirrored by the Rust test.
//  2. rtp: server-sdk-go v2.19.0's LocalTrack.WriteSample bound to a fake
//     TrackLocalContext whose write stream is server-sdk-go's
//     LimitSizeInterceptor, with a fake frame encryptor; and pion rtp's
//     packetizer with a fixed sequencer and timestamp across the wraps.
//     Each packet's header is printed as the write stream got it, marshalled
//     (seq and ts rebased to the first packet), and each packet of the
//     fixed packetizer whole ("wire"), so the Rust test checks the wire
//     bytes: version, padding, extension, CSRC count, marker, PT, SSRC.
//  3. exit: os/exec's error text for real child processes (this program run as "exit N"),
//     and syscall.Signal.String as Linux spells it (the table is read from
//     GOROOT/src/syscall/zerrors_linux_amd64.go, the rule is copied from
//     syscall_unix.go, since this tool runs on Windows).
//  4. ffmpeg: playTrackFFmpegArgs, copied verbatim.
//
// Run from server/ (Windows, for the exit codes):
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-pump-vectors.go > ../crates/server/tests/lk_pump_go_vectors.txt
package main

import (
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	lksdk "github.com/livekit/server-sdk-go/v2"
	lkinterceptor "github.com/livekit/server-sdk-go/v2/pkg/interceptor"
	"github.com/pion/interceptor"
	"github.com/pion/rtp"
	"github.com/pion/rtp/codecs"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
)

var out strings.Builder

func p(format string, a ...any) { fmt.Fprintf(&out, format+"\n", a...) }

// ---------------------------------------------------------------- 1. clock

// botInstance stands in for services.botInstance: the fields WriteSample
// and killRequestedLocked use.
type botInstance struct {
	mu            sync.Mutex
	isPaused      bool
	startedAt     *time.Time
	elapsed       time.Duration
	skipFlag      bool
	seekRequested bool
	stopFlag      bool
	stopping      atomic.Bool
}

// killRequestedLocked: copied from music_bot_pipeline.go.
func (b *botInstance) killRequestedLocked() bool {
	return b.skipFlag || b.seekRequested || b.stopFlag || b.stopping.Load()
}

type sampleWriter interface {
	WriteSample(sample media.Sample, opts *lksdk.SampleWriteOptions) error
}

// ---- copied from server/services/music_bot_clock.go:11-95 (verbatim)

type musicSampleController struct {
	ctx     context.Context
	bot     *botInstance
	sink    sampleWriter
	onStart func()
	ready   func() bool
	now     func() time.Time
	wait    func(context.Context, time.Duration) error
	next    time.Time
}

func (c *musicSampleController) WriteSample(sample media.Sample, opts *lksdk.SampleWriteOptions) error {
	for {
		if err := c.ctx.Err(); err != nil {
			return err
		}
		c.bot.mu.Lock()
		if c.bot.killRequestedLocked() {
			c.bot.mu.Unlock()
			return context.Canceled
		}
		paused := c.bot.isPaused
		ready := c.ready == nil || c.ready()
		now := c.clockNow()
		if paused || !ready {
			// Resume from the current time, never from a paused backlog.
			c.next = time.Time{}
		}
		delay := c.next.Sub(now)
		if !paused && ready && delay <= 0 {
			deadline := c.next
			// Keep ordinary timer/write overhead out of the media clock. A
			// whole missed frame starts a new schedule instead of a burst.
			if deadline.IsZero() || now.Sub(deadline) >= sample.Duration {
				deadline = now
			}
			// Serialize the write with Pause: once Pause returns no further
			// sample can escape until Resume. SDK WriteSample is a local RTP
			// write, not a request waiting for a remote peer's reply.
			err := c.sink.WriteSample(sample, opts)
			first := c.bot.startedAt == nil
			if err == nil {
				if first {
					c.bot.startedAt = &now
				}
				c.bot.elapsed += sample.Duration
				c.next = deadline.Add(sample.Duration)
			}
			c.bot.mu.Unlock()
			if err == nil && first && c.onStart != nil {
				c.onStart()
			}
			return err
		}
		c.bot.mu.Unlock()
		if paused || !ready || delay > 20*time.Millisecond {
			delay = 20 * time.Millisecond
		}
		if err := c.waitFor(delay); err != nil {
			return err
		}
	}
}

func (c *musicSampleController) clockNow() time.Time {
	if c.now != nil {
		return c.now()
	}
	return time.Now()
}

func (c *musicSampleController) waitFor(delay time.Duration) error {
	if c.wait != nil {
		return c.wait(c.ctx, delay)
	}
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-c.ctx.Done():
		return c.ctx.Err()
	case <-timer.C:
		return nil
	}
}

// ---- end of the copy

// The harness. The Rust test mirrors it line for line.

var base = time.Date(2026, 12, 22, 0, 0, 0, 0, time.UTC)

type event struct {
	at   int64
	kind string
}

// fakeCtx is a context whose Err the script sets.
type fakeCtx struct {
	context.Context
	err error
}

func (c *fakeCtx) Err() error { return c.err }

type scenario struct {
	name     string
	arrivals []int64 // ns
	events   []event
	cost     int64          // ns each successful sink write takes
	fail     map[int]string // k-th sink write (1-based) fails
	started  bool           // startedAt already set
	noReady  bool           // ready == nil
}

type harness struct {
	t      int64
	events []event
	bot    *botInstance
	ctx    *fakeCtx
	ready  bool
	writes int
	sc     scenario
}

func (h *harness) apply(upto int64) {
	for len(h.events) > 0 && h.events[0].at <= upto {
		switch h.events[0].kind {
		case "pause":
			h.bot.isPaused = true
		case "resume":
			h.bot.isPaused = false
		case "notready":
			h.ready = false
		case "ready":
			h.ready = true
		case "kill":
			h.bot.skipFlag = true
		case "stopping":
			h.bot.stopping.Store(true)
		case "cancel":
			h.ctx.err = context.Canceled
		case "deadline":
			h.ctx.err = context.DeadlineExceeded
		default:
			panic(h.events[0].kind)
		}
		h.events = h.events[1:]
	}
}

func (h *harness) WriteSample(sample media.Sample, _ *lksdk.SampleWriteOptions) error {
	h.writes++
	p("write %d", h.t)
	if text, ok := h.sc.fail[h.writes]; ok {
		return errors.New(text)
	}
	h.t += h.sc.cost
	h.apply(h.t)
	return nil
}

func ns(t time.Time) string {
	if t.IsZero() {
		return "zero"
	}
	return strconv.FormatInt(t.Sub(base).Nanoseconds(), 10)
}

func runClock(sc scenario) {
	p("case %s", sc.name)
	arr := make([]string, len(sc.arrivals))
	for i, a := range sc.arrivals {
		arr[i] = strconv.FormatInt(a, 10)
	}
	p("arrivals %s", strings.Join(arr, " "))
	for _, e := range sc.events {
		p("event %d %s", e.at, e.kind)
	}
	if sc.cost != 0 {
		p("cost %d", sc.cost)
	}
	keys := []int{}
	for k := range sc.fail {
		keys = append(keys, k)
	}
	sort.Ints(keys)
	for _, k := range keys {
		p("fail %d %q", k, sc.fail[k])
	}
	if sc.started {
		p("flag started")
	}
	if sc.noReady {
		p("flag noready")
	}

	bot := &botInstance{}
	if sc.started {
		s := base.Add(-time.Hour)
		bot.startedAt = &s
	}
	h := &harness{events: append([]event(nil), sc.events...), bot: bot, ctx: &fakeCtx{Context: context.Background()}, ready: true, sc: sc}
	sort.SliceStable(h.events, func(i, j int) bool { return h.events[i].at < h.events[j].at })
	h.apply(0)
	c := &musicSampleController{
		ctx: h.ctx, bot: bot, sink: h,
		onStart: func() { p("onstart %d", h.t) },
		ready: func() bool {
			p("ready %d %t", h.t, h.ready)
			return h.ready
		},
		now: func() time.Time { return base.Add(time.Duration(h.t)) },
		wait: func(ctx context.Context, d time.Duration) error {
			p("wait %d %d", h.t, d.Nanoseconds())
			h.t += d.Nanoseconds()
			h.apply(h.t)
			return ctx.Err()
		},
	}
	if sc.noReady {
		c.ready = nil
	}
	for k, a := range sc.arrivals {
		if h.t < a {
			h.t = a
		}
		h.apply(h.t)
		p("call %d %d", k+1, h.t)
		err := c.WriteSample(media.Sample{Data: []byte{1}, Duration: 20 * time.Millisecond}, nil)
		res := "ok"
		if err != nil {
			res = strconv.Quote(err.Error())
		}
		started := "nil"
		if bot.startedAt != nil {
			started = ns(*bot.startedAt)
		}
		p("done %d %d %s next=%s elapsed=%d started=%s", k+1, h.t, res, ns(c.next), bot.elapsed.Nanoseconds(), started)
	}
}

func every(n int, step, from int64) []int64 {
	a := make([]int64, n)
	for i := range a {
		a[i] = from + int64(i)*step
	}
	return a
}

const ms = int64(time.Millisecond)

func clock() {
	runClock(scenario{name: "steady", arrivals: every(6, 20*ms, 0)})
	runClock(scenario{name: "burst", arrivals: every(8, 0, 0)})
	runClock(scenario{name: "early-arrivals", arrivals: []int64{0, 5 * ms, 9 * ms, 33 * ms, 41 * ms, 79 * ms}})
	runClock(scenario{name: "late-just-under-a-frame", arrivals: []int64{0, 20 * ms, 40*ms + 20*ms - 1, 0, 0, 0}})
	runClock(scenario{name: "late-exactly-a-frame", arrivals: []int64{0, 20 * ms, 40*ms + 20*ms, 0, 0, 0}})
	runClock(scenario{name: "late-by-one-ns", arrivals: []int64{0, 20*ms + 1, 0, 0}})
	runClock(scenario{name: "very-late", arrivals: []int64{0, 20 * ms, 400 * ms, 0, 0}})
	runClock(scenario{name: "partial-wait", arrivals: []int64{0, 13 * ms, 0, 47 * ms, 0}})
	runClock(scenario{name: "write-cost", arrivals: every(6, 0, 0), cost: 3 * ms})
	runClock(scenario{name: "write-cost-over-a-frame", arrivals: every(4, 0, 0), cost: 25 * ms})
	runClock(scenario{name: "pause-during-wait", arrivals: every(6, 0, 0),
		events: []event{{30 * ms, "pause"}, {115 * ms, "resume"}}})
	runClock(scenario{name: "paused-at-start", arrivals: every(3, 0, 0),
		events: []event{{0, "pause"}, {50 * ms, "resume"}}})
	runClock(scenario{name: "pause-one-second", arrivals: every(4, 0, 0),
		events: []event{{21 * ms, "pause"}, {1021 * ms, "resume"}}})
	runClock(scenario{name: "not-ready-window", arrivals: every(6, 0, 0),
		events: []event{{25 * ms, "notready"}, {87 * ms, "ready"}}})
	runClock(scenario{name: "not-ready-at-start", arrivals: every(3, 0, 0),
		events: []event{{0, "notready"}, {61 * ms, "ready"}}})
	runClock(scenario{name: "paused-and-not-ready", arrivals: every(3, 0, 0),
		events: []event{{10 * ms, "pause"}, {30 * ms, "notready"}, {70 * ms, "resume"}, {95 * ms, "ready"}}})
	runClock(scenario{name: "kill-while-waiting", arrivals: every(5, 0, 0),
		events: []event{{45 * ms, "kill"}}})
	runClock(scenario{name: "stopping-while-paused", arrivals: every(3, 0, 0),
		events: []event{{10 * ms, "pause"}, {75 * ms, "stopping"}}})
	runClock(scenario{name: "cancel-while-waiting", arrivals: every(5, 0, 0),
		events: []event{{50 * ms, "cancel"}}})
	runClock(scenario{name: "cancel-while-paused", arrivals: every(3, 0, 0),
		events: []event{{5 * ms, "pause"}, {66 * ms, "cancel"}}})
	runClock(scenario{name: "deadline-while-waiting", arrivals: every(5, 0, 0),
		events: []event{{50 * ms, "deadline"}}})
	runClock(scenario{name: "cancel-and-kill", arrivals: every(3, 0, 0),
		events: []event{{30 * ms, "kill"}, {30 * ms, "cancel"}}})
	runClock(scenario{name: "write-fails", arrivals: every(5, 0, 0), fail: map[int]string{3: "boom"}})
	runClock(scenario{name: "first-write-fails", arrivals: every(3, 0, 0), fail: map[int]string{1: "frame encryption: no key"}})
	runClock(scenario{name: "already-started", arrivals: every(3, 0, 0), started: true})
	runClock(scenario{name: "ready-nil", arrivals: every(3, 0, 0), noReady: true,
		events: []event{{25 * ms, "pause"}, {60 * ms, "resume"}}})
}

// ---------------------------------------------------------------- 2. rtp

type recWriter struct {
	limited interceptor.RTPWriter
	pkts    []rtp.Packet
}

func (w *recWriter) WriteRTP(h *rtp.Header, payload []byte) (int, error) {
	return w.limited.Write(h, payload, nil)
}

func (w *recWriter) Write(b []byte) (int, error) { panic("Write") }

type trackCtx struct{ w *recWriter }

func (c trackCtx) CodecParameters() []webrtc.RTPCodecParameters {
	return []webrtc.RTPCodecParameters{{
		RTPCodecCapability: webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2, SDPFmtpLine: "minptime=10;useinbandfec=1"},
		PayloadType:        111,
	}}
}
func (c trackCtx) HeaderExtensions() []webrtc.RTPHeaderExtensionParameter { return nil }
func (c trackCtx) SSRC() webrtc.SSRC                                    { return 0x11223344 }
func (c trackCtx) SSRCRetransmission() webrtc.SSRC                      { return 0 }
func (c trackCtx) SSRCForwardErrorCorrection() webrtc.SSRC              { return 0 }
func (c trackCtx) WriteStream() webrtc.TrackLocalWriter                 { return c.w }
func (c trackCtx) ID() string                                           { return "ctx" }
func (c trackCtx) RTCPReader() interceptor.RTCPReader {
	return interceptor.RTCPReaderFunc(func([]byte, interceptor.Attributes) (int, interceptor.Attributes, error) {
		return 0, nil, io.EOF
	})
}

// encryptor is the fake frame encryptor: "none" passes the frame, "pad30"
// adds the 30 bytes Go's GCM frame encryptor adds, "fail" fails.
type encryptor struct{ mode string }

func (e *encryptor) EncryptFrame(payload []byte) ([]byte, error) {
	switch e.mode {
	case "pad30":
		out := append([]byte(nil), payload...)
		for range 30 {
			out = append(out, 0xee)
		}
		return out, nil
	case "fail":
		return nil, errors.New("no key for index 3")
	}
	return payload, nil
}

type write struct {
	size int
	enc  string
}

func runTrack(name string, bind bool, writes []write) {
	p("case %s", name)
	if !bind {
		p("flag unbound")
	}
	enc := &encryptor{}
	track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2},
		lksdk.WithFrameEncryptor(enc))
	if err != nil {
		panic(err)
	}
	w := &recWriter{}
	limit, err := lkinterceptor.NewLimitSizeInterceptorFactory().NewInterceptor("")
	if err != nil {
		panic(err)
	}
	w.limited = limit.BindLocalStream(&interceptor.StreamInfo{},
		interceptor.RTPWriterFunc(func(h *rtp.Header, payload []byte, _ interceptor.Attributes) (int, error) {
			w.pkts = append(w.pkts, rtp.Packet{Header: *h, Payload: append([]byte(nil), payload...)})
			return len(payload), nil
		}))
	if bind {
		if _, err := track.Bind(trackCtx{w: w}); err != nil {
			panic(err)
		}
	}
	var firstSeq uint16
	var firstTs uint32
	seen := 0
	for _, wr := range writes {
		enc.mode = wr.enc
		data := make([]byte, wr.size)
		for i := range data {
			data[i] = byte(i*13 + wr.size)
		}
		before := len(w.pkts)
		err := track.WriteSample(media.Sample{Data: data, Duration: 20 * time.Millisecond}, nil)
		res := "ok"
		if err != nil {
			res = strconv.Quote(err.Error())
		}
		p("w %d %s %s", wr.size, wr.enc, res)
		for _, pk := range w.pkts[before:] {
			if seen == 0 {
				firstSeq, firstTs = pk.SequenceNumber, pk.Timestamp
				p("firstseq-in-range %t", pk.SequenceNumber >= 1 && pk.SequenceNumber <= 32767)
			}
			seen++
			// The header as the binding's write stream got it, on the wire,
			// with the random origins taken out of seq and ts.
			h := pk.Header
			h.SequenceNumber -= firstSeq
			h.Timestamp -= firstTs
			hb, err := h.Marshal()
			if err != nil {
				panic(err)
			}
			p("pkt %d %d %t %d %t %t %d %d %d %d %s", pk.SequenceNumber-firstSeq, pk.Timestamp-firstTs, pk.Marker,
				pk.Version, pk.Padding, pk.Extension, len(pk.CSRC), len(pk.Payload), pk.SSRC, pk.PayloadType,
				hex.EncodeToString(hb))
		}
	}
}

func rtpVectors() {
	runTrack("plain", true, []write{{1, "none"}, {160, "none"}, {320, "none"}, {1200, "none"}, {1201, "none"}, {900, "none"}, {1500, "none"}, {200, "none"}})
	runTrack("encrypted", true, []write{{160, "pad30"}, {1170, "pad30"}, {1171, "pad30"}, {500, "pad30"}, {400, "fail"}, {300, "pad30"}, {400, "fail"}, {1, "pad30"}})
	runTrack("empty-sample", true, []write{{100, "none"}, {0, "none"}, {100, "none"}, {0, "none"}, {0, "none"}, {100, "none"}})
	runTrack("unbound", false, []write{{100, "none"}, {1500, "none"}, {100, "fail"}})

	// The packetizer across the 16-bit sequence and 32-bit timestamp wraps.
	pk := rtp.NewPacketizerWithOptions(1200, &codecs.OpusPayloader{}, rtp.NewFixedSequencer(65534), 48000,
		rtp.WithTimestamp(0xFFFFF000), rtp.WithPayloadType(111), rtp.WithSSRC(7))
	p("case packetizer-wrap")
	for i, size := range []int{10, 20, 0, 30, 40, 1500} {
		data := make([]byte, size)
		pkts := pk.Packetize(data, 960)
		p("packetize %d %d %d", i, size, len(pkts))
		for _, q := range pkts {
			b, err := q.Marshal()
			if err != nil {
				panic(err)
			}
			p("seq %d ts %d marker %t len %d", q.SequenceNumber, q.Timestamp, q.Marker, len(q.Payload))
			p("wire %s", hex.EncodeToString(b))
		}
	}
}

// ---------------------------------------------------------------- 3. exit

func exitVectors() {
	if runtime.GOOS != "windows" {
		panic("run on Windows: the exit codes are Windows codes")
	}
	for _, code := range []int64{0, 1, 3, 101, 255, 256, 65535, 65536, -1073741819, -1, 2147483647} {
		err := exec.Command(os.Args[0], "exit", strconv.FormatInt(code, 10)).Run()
		if err == nil {
			p("exit %d nil", code)
		} else {
			p("exit %d %q", code, err.Error())
		}
	}
	// syscall.Signal.String on linux/amd64.
	src := filepath.Join(runtime.GOROOT(), "src", "syscall", "zerrors_linux_amd64.go")
	f, err := parser.ParseFile(token.NewFileSet(), src, nil, 0)
	if err != nil {
		panic(err)
	}
	var signals []string
	ast.Inspect(f, func(n ast.Node) bool {
		vs, ok := n.(*ast.ValueSpec)
		if !ok || len(vs.Names) != 1 || vs.Names[0].Name != "signals" {
			return true
		}
		for _, el := range vs.Values[0].(*ast.CompositeLit).Elts {
			kv := el.(*ast.KeyValueExpr)
			idx, _ := strconv.Atoi(kv.Key.(*ast.BasicLit).Value)
			name, _ := strconv.Unquote(kv.Value.(*ast.BasicLit).Value)
			for len(signals) <= idx {
				signals = append(signals, "")
			}
			signals[idx] = name
		}
		return false
	})
	if len(signals) < 32 {
		panic("signal table not found")
	}
	// Signal.String, copied from syscall_unix.go.
	str := func(s int) string {
		if 0 <= s && s < len(signals) {
			if str := signals[s]; str != "" {
				return str
			}
		}
		return "signal " + strconv.Itoa(s)
	}
	for s := -1; s <= 66; s++ {
		p("signal %d %q", s, str(s))
	}
}

// ---------------------------------------------------------------- 4. ffmpeg

// playTrackFFmpegArgs: copied from music_bot_pipeline.go:803-810.
func playTrackFFmpegArgs() []string {
	return []string{
		"-hide_banner", "-loglevel", "warning", "-nostdin",
		"-re", "-i", "pipe:0", "-vn", "-ac", "2", "-ar", "48000",
		"-c:a", "libopus", "-b:a", "128k", "-application", "audio",
		"-frame_duration", "20", "-page_duration", "20000", "-f", "ogg", "pipe:1",
	}
}

func main() {
	// The child of exitVectors: this program again, ending with the code.
	if len(os.Args) == 3 && os.Args[1] == "exit" {
		code, err := strconv.ParseInt(os.Args[2], 10, 64)
		if err != nil {
			panic(err)
		}
		os.Exit(int(code))
	}
	p("section clock")
	clock()
	p("section rtp")
	p("limit %q", lkinterceptor.ErrPayloadSizeTooLarge.Error())
	rtpVectors()
	p("section exit")
	exitVectors()
	p("section ffmpeg")
	for _, a := range playTrackFFmpegArgs() {
		p("arg %q", a)
	}
	fmt.Print(out.String())
	_ = os.Stdout.Sync()
}
