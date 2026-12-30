//go:build ignore

// Writes vectors for the last zone source of Go's loadLocation, which
// crates/server/src/localtime.rs ports for Unix:
// $GOROOT/lib/time/zoneinfo.zip, read by loadTzinfoFromZip.
//
// Two archives are built here with archive/zip from zone files of Go's own
// zoneinfo.zip, and Go is then asked for locations out of each one: this
// program runs itself again with GOROOT set to a directory that holds the
// archive, so that time.LoadLocation reaches loadTzinfoFromZip (on Windows
// the GOROOT archive is the only source LoadLocation has).
//
//	instants <unix>...           where the offsets are taken
//	zip <label> <now> <hex>      the archive, and the Unix time of the loads
//	load <name> ok <offset>...   the offsets east of UTC at the instants below
//	load <name> err              Go found no usable entry of that name
//
// The archives:
//
//	plain    stored entries written three ways (a data descriptor, sizes in
//	         the local header, an extra field before the data), one deflated
//	         entry, and entries that are not zone files
//	comment  the same with an archive comment, which moves the end record
//	         away from the last 22 bytes: Go calls the file corrupt
//
// Run from crates/server: go run tools/localtime-zip-vectors.go > tests/localtime_zip_go_vectors.txt
package main

import (
	"archive/zip"
	"bytes"
	"encoding/hex"
	"fmt"
	"hash/crc32"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

// 1970, a northern summer and winter before 2007, both again in 2024 and
// 2025, and 2100, past every stored transition.
var instants = []int64{0, 17280000, 1000000000, 1009843200, 1719792000, 1735689600, 4102444800, 4118083200}

var probes = []string{
	"Europe/Berlin", "America/New_York", "Asia/Kolkata", "Raw/Zone", "localtime",
	"Deflated/Zone", "Missing/Zone", "Not/AZone", "Empty/Zone", "Europe", "europe/berlin",
}

func source(z *zip.ReadCloser, name string) []byte {
	for _, f := range z.File {
		if f.Name == name {
			r, err := f.Open()
			if err != nil {
				panic(err)
			}
			defer r.Close()
			data, err := io.ReadAll(r)
			if err != nil {
				panic(err)
			}
			return data
		}
	}
	panic("no zone " + name)
}

func build(comment string) []byte {
	z, err := zip.OpenReader(filepath.Join(runtime.GOROOT(), "lib", "time", "zoneinfo.zip"))
	if err != nil {
		panic(err)
	}
	defer z.Close()
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	put := func(name string, method uint16, data []byte) {
		f, err := w.CreateHeader(&zip.FileHeader{Name: name, Method: method})
		if err != nil {
			panic(err)
		}
		if _, err := f.Write(data); err != nil {
			panic(err)
		}
	}
	// Stored, with a data descriptor: the local header's sizes are zero.
	put("Europe/Berlin", zip.Store, source(z, "Europe/Berlin"))
	put("Not/AZone", zip.Store, []byte("this is not a zone file"))
	put("America/New_York", zip.Store, source(z, "America/New_York"))
	// Stored, sizes in the local header and no descriptor, as zip -0 writes
	// Go's own archive.
	raw := func(name string, extra []byte, data []byte) {
		h := &zip.FileHeader{Name: name, Method: zip.Store, Extra: extra}
		h.CRC32 = crc32.ChecksumIEEE(data)
		h.CompressedSize64 = uint64(len(data))
		h.UncompressedSize64 = uint64(len(data))
		f, err := w.CreateRaw(h)
		if err != nil {
			panic(err)
		}
		if _, err := f.Write(data); err != nil {
			panic(err)
		}
	}
	raw("Raw/Zone", nil, source(z, "Asia/Tokyo"))
	raw("Asia/Kolkata", []byte{0x55, 0x54, 5, 0, 1, 0x80, 0x43, 0x6d, 0x38}, source(z, "Asia/Kolkata"))
	put("Deflated/Zone", zip.Deflate, source(z, "Europe/Paris"))
	put("localtime", zip.Store, source(z, "Pacific/Auckland"))
	put("Empty/Zone", zip.Store, nil)
	if comment != "" {
		if err := w.SetComment(comment); err != nil {
			panic(err)
		}
	}
	if err := w.Close(); err != nil {
		panic(err)
	}
	return buf.Bytes()
}

func probe() {
	for _, name := range probes {
		loc, err := time.LoadLocation(name)
		if err != nil {
			fmt.Printf("load %s err\n", name)
			continue
		}
		var out strings.Builder
		for _, sec := range instants {
			_, offset := time.Unix(sec, 0).In(loc).Zone()
			fmt.Fprintf(&out, " %d", offset)
		}
		fmt.Printf("load %s ok%s\n", name, out.String())
	}
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "probe" {
		probe()
		return
	}
	self, err := os.Executable()
	if err != nil {
		panic(err)
	}
	fmt.Printf("instants %s\n", strings.Trim(fmt.Sprint(instants), "[]"))
	for _, c := range []struct{ label, comment string }{{"plain", ""}, {"comment", "a comment"}} {
		archive := build(c.comment)
		root, err := os.MkdirTemp("", "hichat-goroot-")
		if err != nil {
			panic(err)
		}
		dir := filepath.Join(root, "lib", "time")
		if err := os.MkdirAll(dir, 0o755); err != nil {
			panic(err)
		}
		if err := os.WriteFile(filepath.Join(dir, "zoneinfo.zip"), archive, 0o644); err != nil {
			panic(err)
		}
		now := time.Now().Unix()
		cmd := exec.Command(self, "probe")
		var env []string
		for _, kv := range os.Environ() {
			key := strings.ToUpper(strings.SplitN(kv, "=", 2)[0])
			if key != "GOROOT" && key != "ZONEINFO" {
				env = append(env, kv)
			}
		}
		cmd.Env = append(env, "GOROOT="+root)
		cmd.Stderr = os.Stderr
		out, err := cmd.Output()
		if err != nil {
			panic(err)
		}
		fmt.Printf("zip %s %d %s\n", c.label, now, hex.EncodeToString(archive))
		os.Stdout.Write(out)
		os.RemoveAll(root)
	}
}
