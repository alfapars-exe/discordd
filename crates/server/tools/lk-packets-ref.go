//go:build ignore

// Reads what the music listener and the page log recorded a second time
// with Go's own code (contract/parity/music-packets.mjs, check P1).
//
//	decrypt <listener-lines>  opens every raw packet of a listener log
//	    (MUSIC_AUDIO_LISTENER_LOG with MUSIC_AUDIO_LISTENER_RAW=1) with
//	    server-sdk-go's DecryptGCMAudioSample, the function a Go client
//	    uses, and compares the SHA-256 with the listener's `sha` and the
//	    injected frames with its `sif`. Prints the counts; exit 1 on a
//	    difference.
//	ogghash <file.ogg>        the payload hashes of the pages pion's
//	    oggreader gives, without OpusHead, OpusTags and empty pages, which
//	    pumpOggToTrack skips (music_bot_player.go).
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-packets-ref.go decrypt x.lines
package main

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"

	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4/pkg/media/oggreader"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

type line struct {
	Ev         string  `json:"ev"`
	Passphrase string  `json:"passphrase"`
	Index      int     `json:"index"`
	Trailer    string  `json:"trailer"`
	Raw        string  `json:"raw"`
	Sha        *string `json:"sha"`
	Sif        bool    `json:"sif"`
	Seq        uint16  `json:"seq"`
}

func decrypt(path string) bool {
	f, err := os.Open(path)
	must(err)
	defer f.Close()
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 1<<20), 1<<24)
	keys := map[int][]byte{}
	var trailer []byte
	var packets []line
	for sc.Scan() {
		var l line
		must(json.Unmarshal(sc.Bytes(), &l))
		switch l.Ev {
		case "raw_key":
			k, err := lksdk.DeriveKeyFromString(l.Passphrase)
			must(err)
			keys[l.Index%256] = k
		case "raw_trailer":
			trailer, err = hex.DecodeString(l.Trailer)
			must(err)
		case "packet":
			packets = append(packets, l)
		}
	}
	must(sc.Err())
	same, injected, bad := 0, 0, 0
	for _, p := range packets {
		raw, err := hex.DecodeString(p.Raw)
		must(err)
		if len(raw) == 0 {
			fmt.Println("no raw frame: record with MUSIC_AUDIO_LISTENER_RAW=1")
			return false
		}
		// The end of an injected frame is no key id; the SDK looks at the
		// key's length first.
		key := keys[int(raw[len(raw)-1])]
		if key == nil {
			key = make([]byte, 16)
		}
		plain, err := lksdk.DecryptGCMAudioSample(raw, key, trailer)
		switch {
		case err == nil && plain == nil && p.Sif:
			injected++
		case err == nil && plain != nil && !p.Sif && p.Sha != nil && fmt.Sprintf("%x", sha256.Sum256(plain)) == *p.Sha:
			same++
		default:
			bad++
			fmt.Printf("seq %d: go err %v, %d bytes; listener sif %v\n", p.Seq, err, len(plain), p.Sif)
		}
	}
	fmt.Printf("packets %d, same hash %d, injected %d, different %d, keys %d\n", len(packets), same, injected, bad, len(keys))
	return bad == 0 && same > 0
}

func ogghash(path string) {
	f, err := os.Open(path)
	must(err)
	defer f.Close()
	ogg, _, err := oggreader.NewWith(f)
	must(err)
	for {
		page, _, err := ogg.ParseNextPage()
		if errors.Is(err, io.EOF) {
			return
		}
		must(err)
		if len(page) == 0 || bytes.HasPrefix(page, []byte("OpusTags")) || bytes.HasPrefix(page, []byte("OpusHead")) {
			continue
		}
		fmt.Printf("%x\n", sha256.Sum256(page))
	}
}

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: lk-packets-ref.go decrypt|ogghash <file>")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "decrypt":
		if !decrypt(os.Args[2]) {
			os.Exit(1)
		}
	case "ogghash":
		ogghash(os.Args[2])
	}
}
