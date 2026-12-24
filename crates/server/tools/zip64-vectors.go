//go:build ignore

// Writes vectors for the zip writer of crates/server/src/export/archive.rs:
// archives made by archive/zip as the export worker makes them (stored
// entries, a fixed UTC Modified), at the sizes, offsets and entry counts
// where the zip64 records begin. The entry data is zeros, so the stream is
// recorded with its long runs of zeros counted instead of kept:
//
//	case <name> <total bytes> <sha256 of the recorded stream>
//	entry <name> <size> | entries <count>       what the case holds
//	tail <hex>                                  the last 98 bytes or fewer
//	stream <tokens>                             only when it is short
//
// A token is "z<n>" for a run of n >= 32 zero bytes or "h<hex>" for the
// bytes between two runs.
//
// Run from crates/server: go run tools/zip64-vectors.go > tests/zip64_go_vectors.txt
package main

import (
	"archive/zip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"strings"
	"time"
)

const minRun = 32

type recorder struct {
	text    strings.Builder
	literal []byte
	zeros   uint64
	total   uint64
	tail    []byte
}

func (r *recorder) token(s string) {
	if r.text.Len() > 0 {
		r.text.WriteByte(' ')
	}
	r.text.WriteString(s)
}

func (r *recorder) flushZeros() {
	if r.zeros >= minRun {
		if len(r.literal) > 0 {
			r.token("h" + hex.EncodeToString(r.literal))
			r.literal = r.literal[:0]
		}
		r.token(fmt.Sprintf("z%d", r.zeros))
	} else {
		for ; r.zeros > 0; r.zeros-- {
			r.literal = append(r.literal, 0)
		}
	}
	r.zeros = 0
}

func allZero(p []byte) bool {
	for _, b := range p {
		if b != 0 {
			return false
		}
	}
	return true
}

func (r *recorder) Write(p []byte) (int, error) {
	r.total += uint64(len(p))
	if len(p) >= 98 {
		r.tail = append(r.tail[:0], p[len(p)-98:]...)
	} else {
		r.tail = append(r.tail, p...)
		if len(r.tail) > 98 {
			r.tail = r.tail[len(r.tail)-98:]
		}
	}
	if allZero(p) {
		r.zeros += uint64(len(p))
		return len(p), nil
	}
	for _, b := range p {
		if b == 0 {
			r.zeros++
			continue
		}
		r.flushZeros()
		r.literal = append(r.literal, b)
	}
	return len(p), nil
}

func (r *recorder) finish() string {
	r.flushZeros()
	if len(r.literal) > 0 {
		r.token("h" + hex.EncodeToString(r.literal))
	}
	return r.text.String()
}

type zeroReader struct{}

func (zeroReader) Read(p []byte) (int, error) {
	clear(p)
	return len(p), nil
}

type entry struct {
	name string
	size int64  // zeros, when text is empty
	text string // literal content
}

var modified = time.Unix(1709214359, 0).UTC()

func run(name string, entries []entry, describe bool) {
	rec := &recorder{}
	zw := zip.NewWriter(rec)
	for _, e := range entries {
		w, err := zw.CreateHeader(&zip.FileHeader{Name: e.name, Method: zip.Store, Modified: modified})
		if err != nil {
			panic(err)
		}
		if e.text != "" {
			_, err = io.WriteString(w, e.text)
		} else {
			_, err = io.CopyBuffer(w, io.LimitReader(zeroReader{}, e.size), make([]byte, 64<<10))
		}
		if err != nil {
			panic(err)
		}
	}
	if err := zw.Close(); err != nil {
		panic(err)
	}
	text := rec.finish()
	sum := sha256.Sum256([]byte(text))
	fmt.Printf("case %s %d %s\n", name, rec.total, hex.EncodeToString(sum[:]))
	if describe {
		for _, e := range entries {
			if e.text != "" {
				fmt.Printf("entry %s text %s\n", e.name, e.text)
			} else {
				fmt.Printf("entry %s zeros %d\n", e.name, e.size)
			}
		}
	} else {
		fmt.Printf("entries %d\n", len(entries))
	}
	fmt.Printf("tail %s\n", hex.EncodeToString(rec.tail))
	if len(text) <= 4000 {
		fmt.Printf("stream %s\n", text)
	}
}

func main() {
	const max32 = 1<<32 - 1
	first, second, manifest := "files/000001.bin", "files/000002.bin", "manifest.json"
	// The bytes of an entry around its data: local header, name, the
	// extended timestamp field and a 32-bit data descriptor.
	around := int64(30 + len(first) + 9 + 16)

	// Nothing needs zip64.
	run("small", []entry{{first, 0, "hello"}, {manifest, 0, "{}"}}, true)
	// An entry over 4 GiB - 1: a 64-bit data descriptor, and both sizes in
	// its zip64 field. Every entry after it has its offset there.
	run("size-over", []entry{{first, max32 + 2, ""}, {second, 0, "abc"}, {manifest, 0, "{}"}}, true)
	// An entry of exactly 4 GiB - 1: a 32-bit descriptor, yet a zip64 field.
	run("size-exact", []entry{{first, max32, ""}, {manifest, 0, "{}"}}, true)
	// One byte less: no zip64 field for the entry, only for the next
	// entry's offset.
	run("size-below", []entry{{first, max32 - 1, ""}, {manifest, 0, "{}"}}, true)
	// The second entry starts exactly at 4 GiB - 1.
	run("offset-exact", []entry{{first, max32 - around, ""}, {second, 0, "abc"}, {manifest, 0, "{}"}}, true)
	// One byte earlier: no entry needs zip64, but the directory starts
	// past 4 GiB - 1, so the zip64 end records are written.
	run("offset-below", []entry{{first, max32 - around - 1, ""}, {second, 0, "abc"}, {manifest, 0, "{}"}}, true)
	// 65535 entries need the zip64 end records; 65534 do not.
	for _, n := range []int{65534, 65535} {
		entries := make([]entry, n)
		for i := range entries {
			entries[i] = entry{name: fmt.Sprintf("files/%06d.bin", i+1)}
		}
		run(fmt.Sprintf("entries-%d", n), entries, false)
	}
}
