//go:build ignore

// Writes vectors for crates/server/src/music/lk/ogg.rs and the Ogg loop of
// crates/server/src/music/lk/pump.rs: what pion's oggreader
// (github.com/pion/webrtc/v4 v4.2.26, pkg/media/oggreader) and the music
// bot's pumpOggToTrack (server/services/music_bot_pipeline.go) make of a
// list of Ogg streams.
//
// The streams are hand-built byte strings for every malformed and edge case,
// plus one real stream made by ffmpeg with the bot's exact argv
// (playTrackFFmpegArgs), committed as tests/lk_ogg_ffmpeg_sample.ogg, and
// cuts and corruptions of it. pumpOggToTrack is unexported in package
// services, so it is copied below verbatim (only the logger is a recorder
// that prints each record).
//
// Output, one record per line:
//
//	case <name>
//	stream <hex>                         the input bytes, or
//	source ffmpeg <cut> <flip>           tests/lk_ogg_ffmpeg_sample.ogg cut to
//	                                     <cut> bytes (-1: whole), byte <flip>
//	                                     xor 0xff (-1: none)
//	readerr <offset> <quoted text>       the reader fails with this error once
//	                                     <offset> bytes were delivered
//	sink <n> canceled|deadline|<quoted>  the n-th WriteSample (1-based) fails
//	init ok | init <quoted error>        oggreader.NewWith
//	page <granule> <len> <sha256>        each ParseNextPage after NewWith
//	end <quoted error>                   the error that ended that loop
//	write <len> <sha256>                 each sample pumpOggToTrack wrote
//	onpage <n>                           how many times onPage fired
//	log <LEVEL> <quoted msg> [k=v ...]   each log record, values %q / %d
//	result nil | result <quoted error>   pumpOggToTrack's return
//
// Run from server/:
//
//	go run ../crates/server/tools/lk-ogg-vectors.go gen <ffmpeg.exe>   (once; writes the sample)
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-ogg-vectors.go > ../crates/server/tests/lk_ogg_go_vectors.txt
package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"time"

	"github.com/argeinfina/hichat/pkg"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/pion/webrtc/v4/pkg/media/oggreader"
)

const samplePath = "../crates/server/tests/lk_ogg_ffmpeg_sample.ogg"

// ---------------------------------------------------------------- logger

// recHandler prints every record as "log LEVEL msg k=v ...".
type recHandler struct{ out *strings.Builder }

func (h recHandler) Enabled(context.Context, slog.Level) bool { return true }
func (h recHandler) WithAttrs([]slog.Attr) slog.Handler        { return h }
func (h recHandler) WithGroup(string) slog.Handler             { return h }
func (h recHandler) Handle(_ context.Context, r slog.Record) error {
	fmt.Fprintf(h.out, "log %s %q", r.Level.String(), r.Message)
	r.Attrs(func(a slog.Attr) bool {
		switch a.Value.Kind() {
		case slog.KindString:
			fmt.Fprintf(h.out, " %s=%q", a.Key, a.Value.String())
		case slog.KindInt64:
			fmt.Fprintf(h.out, " %s=%d", a.Key, a.Value.Int64())
		default:
			panic("unexpected attr kind")
		}
		return true
	})
	h.out.WriteString("\n")
	return nil
}

var musicBotLogger *slog.Logger

// ---------------------------------------------------------------- copied from server/services/music_bot_pipeline.go:886-948

// sampleWriter is the subset of *lksdk.LocalSampleTrack that pumpOggToTrack
// needs, declared as an interface so the Ogg loop is unit-testable without a
// LiveKit connection.
type sampleWriter interface {
	WriteSample(sample media.Sample, opts *lksdk.SampleWriteOptions) error
}

func pumpOggToTrack(reader io.Reader, track sampleWriter, onPage func()) error {
	ogg, _, err := oggreader.NewWith(reader)
	if err != nil {
		musicBotLogger.Error("pumpOggToTrack: oggreader init failed", "err", pkg.ErrText(err))
		return fmt.Errorf("oggreader init: %w", err)
	}
	const frameDuration = 20 * time.Millisecond
	samplesWritten := 0
	for {
		page, _, perr := ogg.ParseNextPage()
		if errors.Is(perr, io.EOF) {
			if samplesWritten == 0 {
				return errors.New("audio stream ended without any Opus samples")
			}
			musicBotLogger.Info("pumpOggToTrack: clean EOF", "samples_written", samplesWritten)
			return nil
		}
		if perr != nil {
			musicBotLogger.Error("pumpOggToTrack: ogg parse error", "samples_written", samplesWritten, "err", pkg.ErrText(perr))
			return fmt.Errorf("ogg parse: %w", perr)
		}
		// A parsed page is proof the pipeline is alive, even an empty one.
		if onPage != nil {
			onPage()
		}
		// NewWith consumes OpusHead, but the next page is OpusTags, not
		// encoded audio. Publishing it creates an invalid RTP Opus packet.
		if len(page) == 0 || bytes.HasPrefix(page, []byte("OpusTags")) || bytes.HasPrefix(page, []byte("OpusHead")) {
			continue
		}
		if werr := track.WriteSample(media.Sample{Data: page, Duration: frameDuration}, nil); werr != nil {
			if errors.Is(werr, context.Canceled) {
				return werr
			}
			musicBotLogger.Error("pumpOggToTrack: WriteSample failed", "samples_written", samplesWritten, "err", pkg.ErrText(werr))
			return fmt.Errorf("write sample: %w", werr)
		}
		samplesWritten++
		if samplesWritten == 1 {
			// One-shot log so we know the audio path actually started — silence
			// here = pipeline broken between ffmpeg stdout and the LK track.
			musicBotLogger.Info("pumpOggToTrack: first sample written successfully")
		}
	}
}

// ---------------------------------------------------------------- page builder

var crcTable = func() [256]uint32 {
	var t [256]uint32
	for i := range t {
		r := uint32(i) << 24
		for range 8 {
			if r&0x80000000 != 0 {
				r = (r << 1) ^ 0x04c11db7
			} else {
				r <<= 1
			}
		}
		t[i] = r
	}
	return t
}()

type pg struct {
	sig     string // "" = OggS
	ver     byte
	typ     byte
	gran    uint64
	serial  uint32
	idx     uint32
	lacing  []byte // nil = standard lacing of payload
	payload []byte
	badCRC  bool
}

func lace(n int) []byte {
	var l []byte
	for n >= 255 {
		l = append(l, 255)
		n -= 255
	}
	return append(l, byte(n))
}

func (p pg) bytes() []byte {
	sig := p.sig
	if sig == "" {
		sig = "OggS"
	}
	lacing := p.lacing
	if lacing == nil {
		lacing = lace(len(p.payload))
	}
	b := make([]byte, 27)
	copy(b[0:4], sig)
	b[4] = p.ver
	b[5] = p.typ
	binary.LittleEndian.PutUint64(b[6:14], p.gran)
	serial := p.serial
	if serial == 0 {
		serial = 0x1d2c3b4a
	}
	binary.LittleEndian.PutUint32(b[14:18], serial)
	binary.LittleEndian.PutUint32(b[18:22], p.idx)
	b[26] = byte(len(lacing))
	b = append(b, lacing...)
	b = append(b, p.payload...)
	var crc uint32
	for _, v := range b {
		crc = (crc << 8) ^ crcTable[byte(crc>>24)^v]
	}
	if p.badCRC {
		crc ^= 0x00000100
	}
	binary.LittleEndian.PutUint32(b[22:26], crc)
	return b
}

func opusHead(family, channels byte, extra []byte) []byte {
	p := []byte("OpusHead")
	p = append(p, 1, channels)
	p = binary.LittleEndian.AppendUint16(p, 312)
	p = binary.LittleEndian.AppendUint32(p, 48000)
	p = binary.LittleEndian.AppendUint16(p, 0)
	p = append(p, family)
	return append(p, extra...)
}

func headPage() pg { return pg{typ: 2, payload: opusHead(0, 2, nil)} }

func tagsPage() pg {
	p := []byte("OpusTags")
	p = binary.LittleEndian.AppendUint32(p, 6)
	p = append(p, "hichat"...)
	p = binary.LittleEndian.AppendUint32(p, 0)
	return pg{idx: 1, payload: p}
}

// audio is a deterministic fake Opus frame of n bytes.
func audio(seed, n int) []byte {
	b := make([]byte, n)
	b[0] = 0xfc
	for i := 1; i < n; i++ {
		b[i] = byte(seed*31 + i*7)
	}
	return b
}

func audioPage(i int, n int) pg {
	return pg{gran: uint64(i) * 960, idx: uint32(i + 1), payload: audio(i, n)}
}

func cat(pages ...pg) []byte {
	var out []byte
	for _, p := range pages {
		out = append(out, p.bytes()...)
	}
	return out
}

// normal is OpusHead, OpusTags and n audio pages.
func normal(n int) []pg {
	ps := []pg{headPage(), tagsPage()}
	for i := 1; i <= n; i++ {
		ps = append(ps, audioPage(i, 40+i*13))
	}
	return ps
}

// ---------------------------------------------------------------- readers and sinks

// failReader delivers data, then fails with err once it is exhausted.
type failReader struct {
	data []byte
	err  error
}

func (r *failReader) Read(p []byte) (int, error) {
	if len(r.data) == 0 {
		return 0, r.err
	}
	n := copy(p, r.data)
	r.data = r.data[n:]
	return n, nil
}

type recSink struct {
	out    *strings.Builder
	n      int
	failAt int
	fail   error
}

func (s *recSink) WriteSample(sample media.Sample, _ *lksdk.SampleWriteOptions) error {
	s.n++
	if s.n == s.failAt {
		return s.fail
	}
	if sample.Duration != 20*time.Millisecond {
		panic("duration")
	}
	sum := sha256.Sum256(sample.Data)
	fmt.Fprintf(s.out, "write %d %s\n", len(sample.Data), hex.EncodeToString(sum[:]))
	return nil
}

// ---------------------------------------------------------------- cases

type tc struct {
	name    string
	data    []byte
	source  string // "" = data; else the "source" line
	readErr *[2]any
	sinkAt  int
	sinkErr error
	sinkTxt string
}

func errText(err error) string { return fmt.Sprintf("%q", err.Error()) }

func run(out *strings.Builder, c tc) {
	fmt.Fprintf(out, "case %s\n", c.name)
	if c.source != "" {
		fmt.Fprintf(out, "source %s\n", c.source)
	} else {
		fmt.Fprintf(out, "stream %s\n", hex.EncodeToString(c.data))
	}
	newReader := func() io.Reader { return bytes.NewReader(c.data) }
	if c.readErr != nil {
		off := c.readErr[0].(int)
		msg := c.readErr[1].(string)
		fmt.Fprintf(out, "readerr %d %q\n", off, msg)
		newReader = func() io.Reader {
			return &failReader{data: append([]byte(nil), c.data[:off]...), err: errors.New(msg)}
		}
	}
	if c.sinkAt > 0 {
		fmt.Fprintf(out, "sink %d %s\n", c.sinkAt, c.sinkTxt)
	}

	// The reader alone.
	r, _, err := oggreader.NewWith(newReader())
	if err != nil {
		fmt.Fprintf(out, "init %s\n", errText(err))
	} else {
		fmt.Fprintf(out, "init ok\n")
		for {
			payload, h, perr := r.ParseNextPage()
			if perr != nil {
				fmt.Fprintf(out, "end %s\n", errText(perr))
				break
			}
			sum := sha256.Sum256(payload)
			fmt.Fprintf(out, "page %d %d %s\n", h.GranulePosition, len(payload), hex.EncodeToString(sum[:]))
		}
	}

	// The bot's loop.
	musicBotLogger = slog.New(recHandler{out: out})
	sink := &recSink{out: out, failAt: c.sinkAt, fail: c.sinkErr}
	pages := 0
	perr := pumpOggToTrack(newReader(), sink, func() { pages++ })
	fmt.Fprintf(out, "onpage %d\n", pages)
	if perr == nil {
		fmt.Fprintf(out, "result nil\n")
	} else {
		fmt.Fprintf(out, "result %s\n", errText(perr))
	}
}

func cut(b []byte, n int) []byte { return append([]byte(nil), b[:n]...) }

func main() {
	if len(os.Args) == 3 && os.Args[1] == "gen" {
		gen(os.Args[2])
		return
	}
	if len(os.Args) == 2 && os.Args[1] == "pipe" {
		pipeCases()
		return
	}
	// The child of pipeCases: the file to stdout, then, with "wait", a read
	// of stdin that lasts until the parent kills this process.
	if len(os.Args) >= 3 && os.Args[1] == "child" {
		data, err := os.ReadFile(os.Args[2])
		if err != nil {
			panic(err)
		}
		if _, err := os.Stdout.Write(data); err != nil {
			os.Exit(1)
		}
		if len(os.Args) == 4 && os.Args[3] == "wait" {
			_, _ = os.Stdin.Read(make([]byte, 1))
		}
		return
	}
	sample, err := os.ReadFile(samplePath)
	if err != nil {
		panic(err)
	}

	var cases []tc
	add := func(name string, data []byte) { cases = append(cases, tc{name: name, data: data}) }

	norm := cat(normal(5)...)
	add("normal", norm)
	add("empty", nil)
	add("head-only", cat(headPage()))
	add("head-and-tags-only", cat(headPage(), tagsPage()))

	// Two packets laced into one page: one sample, the whole page payload.
	two := audio(9, 30)
	add("two-packets-one-page", cat(headPage(), tagsPage(),
		pg{gran: 1920, idx: 2, lacing: []byte{10, 20}, payload: two}, audioPage(3, 50)))
	// One packet across two pages (continued flag on the second): two samples.
	span := audio(4, 300)
	add("packet-spanning-two-pages", cat(headPage(), tagsPage(),
		pg{gran: ^uint64(0), idx: 2, lacing: []byte{255}, payload: span[:255]},
		pg{typ: 1, gran: 960, idx: 3, lacing: []byte{45}, payload: span[255:]}))
	// Lacing runs of 255.
	add("lacing-255-runs", cat(headPage(), tagsPage(),
		audioPage(1, 255), audioPage(2, 510), audioPage(3, 600), audioPage(4, 254), audioPage(5, 256)))
	// 255 segments: the largest table.
	big := make([]byte, 255)
	for i := range big {
		big[i] = 3
	}
	add("lacing-255-segments", cat(headPage(), tagsPage(),
		pg{gran: 960, idx: 2, lacing: big, payload: audio(2, 765)}, audioPage(3, 70)))
	// Zero-segment pages: empty payloads, skipped, still progress.
	add("zero-segment-middle", cat(headPage(), tagsPage(), audioPage(1, 60),
		pg{idx: 3, gran: 960, lacing: []byte{}}, audioPage(2, 61)))
	add("zero-segment-last", cat(headPage(), tagsPage(), audioPage(1, 60),
		pg{idx: 3, gran: 960, lacing: []byte{}}))
	add("zero-segment-after-tags", cat(headPage(), tagsPage(), pg{idx: 2, lacing: []byte{}}))
	// A segment of 0 inside the table.
	add("lacing-zero-entries", cat(headPage(), tagsPage(),
		pg{gran: 960, idx: 2, lacing: []byte{0, 20, 0}, payload: audio(1, 20)}))
	// Later OpusHead / OpusTags payloads are skipped by the pump.
	add("later-opushead-and-tags", cat(headPage(), tagsPage(), audioPage(1, 40),
		pg{typ: 2, idx: 3, payload: opusHead(0, 2, nil)}, pg{idx: 4, payload: tagsPage().payload}, audioPage(2, 41)))
	// Payloads shorter than 8 bytes and audio-like payloads.
	add("short-audio-payloads", cat(headPage(), tagsPage(), audioPage(1, 1), audioPage(2, 7), audioPage(3, 8)))

	// Truncations in page 0 (the OpusHead page, 27 + 1 + 19 bytes).
	head := headPage().bytes()
	for _, n := range []int{1, 10, 26, 27, 28, 30, 46} {
		add(fmt.Sprintf("cut-page0-at-%d", n), cut(head, n))
	}
	// Truncations in a later page after one sample was written: header,
	// right after it, inside the table, right after it, inside the payload.
	pre := cat(headPage(), tagsPage(), audioPage(1, 40))
	late := audioPage(2, 600).bytes() // 3 lacing values
	for _, n := range []int{0, 1, 13, 26, 27, 28, 29, 30, 31, 300, len(late) - 1} {
		add(fmt.Sprintf("cut-page3-at-%d", n), append(append([]byte(nil), pre...), late[:n]...))
	}
	// The same cuts before any sample (in the page after OpusTags).
	pre0 := cat(headPage(), tagsPage())
	for _, n := range []int{0, 5, 27, 29, 30, 31} {
		add(fmt.Sprintf("cut-page2-at-%d", n), append(append([]byte(nil), pre0...), late[:n]...))
	}
	// The same cuts in the OpusTags page.
	tags := tagsPage().bytes()
	for _, n := range []int{0, 20, 27, 28, 40} {
		add(fmt.Sprintf("cut-page1-at-%d", n), append(append([]byte(nil), head...), tags[:n]...))
	}

	// CRC.
	bad0 := normal(5)
	bad0[0].badCRC = true
	add("bad-crc-page0", cat(bad0...))
	bad5 := normal(5)
	bad5[5].badCRC = true
	add("bad-crc-page5", cat(bad5...))
	bad1 := normal(5)
	bad1[1].badCRC = true
	add("bad-crc-page1", cat(bad1...))

	// Capture pattern.
	sig0 := normal(3)
	sig0[0].sig = "OggX"
	add("bad-sig-page0-good-crc", cat(sig0...))
	sig0b := cat(normal(3)...)
	sig0b[3] = 'X'
	add("bad-sig-page0-bad-crc", sig0b)
	sig5 := normal(5)
	sig5[5].sig = "XggS"
	add("bad-sig-page5-good-crc", cat(sig5...))
	sig5b := normal(5)
	off := len(cat(sig5b[:5]...))
	sig5bb := cat(sig5b...)
	sig5bb[off] = 'X'
	add("bad-sig-page5-bad-crc", sig5bb)

	// Version (not checked by pion).
	v0 := normal(3)
	v0[0].ver = 7
	add("bad-version-page0", cat(v0...))
	v4 := normal(5)
	v4[4].ver = 1
	add("bad-version-page4", cat(v4...))

	// Page 0 validation.
	for _, t := range []byte{0, 1, 3, 4, 6} {
		p := normal(2)
		p[0].typ = t
		add(fmt.Sprintf("page0-type-%d", t), cat(p...))
	}
	tagsFirst := normal(2)
	tagsFirst[0] = pg{typ: 2, payload: append(tagsPage().payload, make([]byte, 8)...)}
	add("page0-opustags", cat(tagsFirst...))
	tagsShort := normal(2)
	tagsShort[0] = pg{typ: 2, payload: tagsPage().payload[:18]}
	add("page0-opustags-18-bytes", cat(tagsShort...))
	other := normal(2)
	other[0] = pg{typ: 2, payload: []byte("NotOpus!...........")}
	add("page0-other-signature", cat(other...))
	short := normal(2)
	short[0] = pg{typ: 2, payload: opusHead(0, 2, nil)[:18]}
	add("page0-18-bytes", cat(short...))
	zero0 := normal(2)
	zero0[0] = pg{typ: 2, lacing: []byte{}}
	add("page0-zero-segments", cat(zero0...))
	long := normal(2)
	long[0] = pg{typ: 2, payload: opusHead(0, 2, []byte{0})}
	add("page0-family0-20-bytes", cat(long...))
	for _, f := range []struct {
		name     string
		family   byte
		channels byte
		extra    []byte
	}{
		{"family1-ok", 1, 2, []byte{1, 1, 0, 1}},
		{"family1-short", 1, 2, []byte{1, 1, 0}},
		{"family1-long", 1, 2, []byte{1, 1, 0, 1, 9}},
		{"family1-no-extra", 1, 2, nil},
		{"family2-ok", 2, 4, []byte{2, 2, 0, 1, 2, 3}},
		{"family255-ok", 255, 1, []byte{1, 0, 0}},
		{"family255-zero-channels", 255, 0, []byte{1, 0}},
		{"family3", 3, 2, []byte{1, 1, 0, 1}},
		{"family7", 7, 2, nil},
		{"family254", 254, 2, []byte{1, 1, 0, 1}},
	} {
		p := normal(2)
		p[0] = pg{typ: 2, payload: opusHead(f.family, f.channels, f.extra)}
		add("page0-"+f.name, cat(p...))
	}

	// Read errors other than EOF.
	cases = append(cases,
		tc{name: "readerr-inside-header", data: norm, readErr: &[2]any{10, "subprocess killed"}},
		tc{name: "readerr-page-boundary", data: norm, readErr: &[2]any{len(cat(normal(5)[:3]...)), "read |0: file already closed"}},
		tc{name: "readerr-inside-payload", data: norm, readErr: &[2]any{len(cat(normal(5)[:3]...)) + 30, "subprocess killed"}},
		tc{name: "readerr-at-start", data: norm, readErr: &[2]any{0, "subprocess killed"}},
	)

	// Write failures.
	cases = append(cases,
		tc{name: "sink-fails-first", data: norm, sinkAt: 1, sinkErr: errors.New("boom"), sinkTxt: `"boom"`},
		tc{name: "sink-fails-third", data: norm, sinkAt: 3, sinkErr: errors.New("frame encryption: no key"), sinkTxt: `"frame encryption: no key"`},
		tc{name: "sink-canceled", data: norm, sinkAt: 2, sinkErr: context.Canceled, sinkTxt: "canceled"},
		tc{name: "sink-deadline", data: norm, sinkAt: 2, sinkErr: context.DeadlineExceeded, sinkTxt: "deadline"},
	)

	// The real ffmpeg stream, whole, cut and corrupted.
	pageStarts := []int{}
	for i := 0; i+4 <= len(sample); i++ {
		if string(sample[i:i+4]) == "OggS" {
			pageStarts = append(pageStarts, i)
		}
	}
	ff := func(name string, n, flip int) {
		data := sample
		if n >= 0 {
			data = data[:n]
		}
		data = append([]byte(nil), data...)
		if flip >= 0 {
			data[flip] ^= 0xff
		}
		cases = append(cases, tc{name: name, data: data, source: fmt.Sprintf("ffmpeg %d %d", n, flip)})
	}
	ff("ffmpeg-whole", -1, -1)
	ff("ffmpeg-cut-at-page-10", pageStarts[10], -1)
	ff("ffmpeg-cut-in-header-10", pageStarts[10]+12, -1)
	ff("ffmpeg-cut-after-header-10", pageStarts[10]+27, -1)
	ff("ffmpeg-cut-in-payload-10", pageStarts[10]+60, -1)
	ff("ffmpeg-cut-in-tags", pageStarts[1]+40, -1)
	ff("ffmpeg-flip-payload-5", -1, pageStarts[5]+80)
	ff("ffmpeg-flip-granule-7", -1, pageStarts[7]+6)
	ff("ffmpeg-flip-head", -1, 40)

	var out strings.Builder
	for _, c := range cases {
		run(&out, c)
	}
	fmt.Print(out.String())
}

// ---------------------------------------------------------------- pipe

// pipeCases runs pumpOggToTrack over a real child's stdout, as the bot reads
// ffmpeg's (exec.Cmd.StdoutPipe, music_bot_pipeline.go:597 and 701), for
// cuts of the ffmpeg sample. The child is cmd.exe: "type" writes the file
// byte for byte. "exit": the child ends after writing (the pipe's
// ERROR_BROKEN_PIPE, which Go reads as io.EOF). "kill": the child then
// blocks on "set /p" and is killed (Process.Kill, as the stall watchdog's
// cancel does) once the pump has seen <pages> pages and 300 ms passed, so
// the read in progress ends by the kill. Windows only.
//
// Output (tests/lk_ogg_pipe_go_vectors.txt):
//
//	case <name>
//	source ffmpeg <cut> -1
//	child exit|kill <pages>
//	write / log / onpage / result   as in the main output
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-ogg-vectors.go pipe > ../crates/server/tests/lk_ogg_pipe_go_vectors.txt
func pipeCases() {
	sample, err := os.ReadFile(samplePath)
	if err != nil {
		panic(err)
	}
	pageStarts := []int{}
	for i := 0; i+4 <= len(sample); i++ {
		if string(sample[i:i+4]) == "OggS" {
			pageStarts = append(pageStarts, i)
		}
	}
	dir, err := os.MkdirTemp("", "lk-ogg-pipe")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(dir)
	var out strings.Builder
	one := func(name string, cut int, mode string, pages int64) {
		data := sample
		if cut >= 0 {
			data = data[:cut]
		}
		path := filepath.Join(dir, name+".ogg")
		if err := os.WriteFile(path, data, 0o600); err != nil {
			panic(err)
		}
		fmt.Fprintf(&out, "case %s\nsource ffmpeg %d -1\nchild %s %d\n", name, cut, mode, pages)
		args := []string{"child", path}
		if mode == "kill" {
			args = append(args, "wait")
		}
		cmd := exec.Command(os.Args[0], args...)
		stdin, err := cmd.StdinPipe()
		if err != nil {
			panic(err)
		}
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			panic(err)
		}
		if err := cmd.Start(); err != nil {
			panic(err)
		}
		var seen atomic.Int64
		killed := make(chan struct{})
		if mode == "kill" {
			go func() {
				defer close(killed)
				for seen.Load() < pages {
					time.Sleep(5 * time.Millisecond)
				}
				time.Sleep(300 * time.Millisecond)
				_ = cmd.Process.Kill()
			}()
		} else {
			close(killed)
		}
		musicBotLogger = slog.New(recHandler{out: &out})
		sink := &recSink{out: &out}
		perr := pumpOggToTrack(stdout, sink, func() { seen.Add(1) })
		<-killed
		_ = stdin.Close()
		_ = cmd.Wait()
		fmt.Fprintf(&out, "onpage %d\n", seen.Load())
		if perr == nil {
			fmt.Fprintf(&out, "result nil\n")
		} else {
			fmt.Fprintf(&out, "result %s\n", errText(perr))
		}
	}
	one("pipe-exit-whole", -1, "exit", 0)
	one("pipe-exit-cut-at-page-10", pageStarts[10], "exit", 0)
	one("pipe-exit-cut-in-header-10", pageStarts[10]+12, "exit", 0)
	one("pipe-exit-cut-in-payload-10", pageStarts[10]+60, "exit", 0)
	one("pipe-exit-head-only", pageStarts[1], "exit", 0)
	one("pipe-kill-at-page-10", pageStarts[10], "kill", 9)
	one("pipe-kill-in-header-10", pageStarts[10]+12, "kill", 9)
	one("pipe-kill-in-payload-10", pageStarts[10]+60, "kill", 9)
	one("pipe-kill-after-tags", pageStarts[2], "kill", 1)
	one("pipe-kill-in-head", 20, "kill", 0)
	fmt.Print(out.String())
}

// gen writes the ffmpeg sample: a 1.5 s stereo tone (440 Hz left, 880 Hz
// right) as WAV on a pipe into ffmpeg with the bot's argv.
func gen(ffmpeg string) {
	src := exec.Command(ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi",
		"-i", "aevalsrc=sin(440*2*PI*t)|sin(880*2*PI*t):s=48000:d=1.5", "-f", "wav", "pipe:1")
	bot := exec.Command(ffmpeg,
		"-hide_banner", "-loglevel", "warning", "-nostdin",
		"-re", "-i", "pipe:0", "-vn", "-ac", "2", "-ar", "48000",
		"-c:a", "libopus", "-b:a", "128k", "-application", "audio",
		"-frame_duration", "20", "-page_duration", "20000", "-f", "ogg", "pipe:1")
	pipe, err := src.StdoutPipe()
	if err != nil {
		panic(err)
	}
	bot.Stdin = pipe
	var buf bytes.Buffer
	bot.Stdout = &buf
	bot.Stderr = os.Stderr
	if err := src.Start(); err != nil {
		panic(err)
	}
	if err := bot.Run(); err != nil {
		panic(err)
	}
	_ = src.Wait()
	if err := os.WriteFile(samplePath, buf.Bytes(), 0o644); err != nil {
		panic(err)
	}
}
