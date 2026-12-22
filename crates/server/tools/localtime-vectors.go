//go:build ignore

// Writes vectors for crates/server/src/localtime.rs: zone files (TZif, hex)
// from Go's own lib/time/zoneinfo.zip and a few built here, each with what
// Go's time package answers for them:
//
//	zone <name> <now> <hex>     the file, and the Unix time it was loaded at
//	bad                         LoadLocationFromTZData refused it
//	at <unix> <offset>          the offset east of UTC at that instant
//	fmt <unix> <json> <sql>     json.Marshal of the instant plus 123456700 ns
//	                            and Format("2006-01-02 15:04:05"), in the zone
//	date <y> <mo> <d> <h> <mi> <s> <unix>   time.Date(...).Unix()
//	add <unix> <years> <months> <days> <unix>   AddDate(...).Unix()
//	win <name> <unix> <offset>  offsets in years where the Windows rule of
//	                            Go's test zones is the real one
//
// Run from crates/server: go run tools/localtime-vectors.go > tests/localtime_go_vectors.txt
package main

import (
	"archive/zip"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

var names = []string{
	"Europe/Istanbul", "America/New_York", "Australia/Lord_Howe", "Europe/Dublin",
	"Asia/Kathmandu", "America/Sao_Paulo", "Africa/Casablanca", "America/Nuuk",
	"Etc/UTC", "Etc/GMT+5", "Pacific/Chatham", "Asia/Tehran",
}

func zoneFile(z *zip.ReadCloser, name string) []byte {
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

// tzif builds a version 2 file: one zone per offset, the transitions given
// as (when, zone index) and a footer.
func tzif(version byte, offsets []int32, dst []bool, tx [][2]int64, footer string) []byte {
	block := func(size int) []byte {
		var b []byte
		b = append(b, "TZif"...)
		b = append(b, version)
		b = append(b, make([]byte, 15)...)
		counts := []uint32{0, 0, 0, uint32(len(tx)), uint32(len(offsets)), uint32(4 * len(offsets))}
		for _, c := range counts {
			b = binary.BigEndian.AppendUint32(b, c)
		}
		for _, t := range tx {
			if size == 8 {
				b = binary.BigEndian.AppendUint64(b, uint64(t[0]))
			} else {
				b = binary.BigEndian.AppendUint32(b, uint32(int32(t[0])))
			}
		}
		for _, t := range tx {
			b = append(b, byte(t[1]))
		}
		for i, off := range offsets {
			b = binary.BigEndian.AppendUint32(b, uint32(off))
			d := byte(0)
			if dst[i] {
				d = 1
			}
			b = append(b, d, byte(4*i))
		}
		for i := range offsets {
			b = append(b, 'Z', byte('A'+i), 'Z', 0)
		}
		return b
	}
	if version == 0 {
		return block(4)
	}
	out := append(block(4), block(8)...)
	return append(out, footer...)
}

func emit(name string, data []byte, now time.Time) {
	fmt.Printf("zone %s %d %s\n", name, now.Unix(), hex.EncodeToString(data))
	loc, err := time.LoadLocationFromTZData(name, data)
	if err != nil {
		fmt.Println("bad")
		return
	}
	offset := func(sec int64) int {
		_, off := time.Unix(sec, 0).In(loc).Zone()
		return off
	}
	seen := map[int64]bool{}
	at := func(sec int64) {
		if !seen[sec] {
			seen[sec] = true
			fmt.Printf("at %d %d\n", sec, offset(sec))
		}
	}
	// A coarse grid, 1900 to 2110.
	for sec := int64(-2208988800); sec < 4417977600; sec += 977*86400 + 3671 {
		at(sec)
	}
	// Every change of offset in a few years, to the second.
	var changes []int64
	for _, year := range []int{1985, now.Year(), now.Year() + 1, 2040, 2087} {
		start := time.Date(year, 1, 1, 0, 0, 0, 0, time.UTC).Unix()
		for day := int64(0); day < 366; day++ {
			lo, hi := start+day*86400, start+(day+1)*86400
			if offset(lo) == offset(hi) {
				continue
			}
			for hi-lo > 1 {
				mid := (lo + hi) / 2
				if offset(mid) == offset(lo) {
					lo = mid
				} else {
					hi = mid
				}
			}
			changes = append(changes, hi)
			for _, d := range []int64{-3600, -1, 0, 1, 3600} {
				at(hi + d)
			}
		}
	}
	at(now.Unix())
	at(now.Unix() - 30*86400)
	at(now.Unix() + 30*86400)
	// The printed forms.
	for _, sec := range append([]int64{0, now.Unix(), 951782400, 4102444800 - 1, -1}, changes...) {
		t := time.Unix(sec, 123456700).In(loc)
		j, err := json.Marshal(t)
		if err != nil {
			continue
		}
		fmt.Printf("fmt %d %s %s\n", sec, strings.Trim(string(j), `"`), t.Format("2006-01-02 15:04:05"))
	}
	// time.Date around the changes (gaps and repeated hours), and with
	// fields out of range.
	date := func(y, mo, d, h, mi, s int) {
		fmt.Printf("date %d %d %d %d %d %d %d\n", y, mo, d, h, mi, s, time.Date(y, time.Month(mo), d, h, mi, s, 0, loc).Unix())
	}
	for _, c := range changes {
		for _, d := range []int64{-3601, -1, 0, 1800, 3600} {
			u := time.Unix(c+d, 0).UTC()
			// The same wall clock read in the zone, before and after.
			for _, off := range []int{offset(c - 1), offset(c)} {
				w := u.Add(time.Duration(off) * time.Second)
				date(w.Year(), int(w.Month()), w.Day(), w.Hour(), w.Minute(), w.Second())
			}
		}
	}
	date(now.Year(), 13, 1, 0, 0, 0)
	date(now.Year(), 0, 0, 0, 0, 0)
	date(now.Year(), 2, 31, 25, 61, 61)
	date(now.Year(), 3, -5, -1, -1, -1)
	date(2026, 12, 22, 0, 0, 0)
	// AddDate from instants near the changes and from now.
	add := func(sec int64, y, mo, d int) {
		fmt.Printf("add %d %d %d %d %d\n", sec, y, mo, d, time.Unix(sec, 0).In(loc).AddDate(y, mo, d).Unix())
	}
	froms := []int64{now.Unix(), now.Unix() + 13*3600}
	for _, c := range changes {
		froms = append(froms, c-1, c+1800, c-31*86400+600)
	}
	for _, f := range froms {
		add(f, 0, 0, -7)
		add(f, 0, 0, -30)
		add(f, 0, 1, 0)
		add(f, 0, -1, 31)
	}
}

func main() {
	now := time.Now()
	z, err := zip.OpenReader(filepath.Join(runtime.GOROOT(), "lib", "time", "zoneinfo.zip"))
	if err != nil {
		panic(err)
	}
	defer z.Close()
	for _, name := range names {
		emit(name, zoneFile(z, name), now)
	}

	// Files built here: footers the zone database does not use, a last
	// transition this year (so Go's load-time cache covers the months
	// before it), version 1, and files Go refuses.
	year := time.Date(now.Year(), 1, 1, 0, 0, 0, 0, time.UTC).Unix()
	two := []int32{-3 * 3600, -2 * 3600}
	flags := []bool{false, true}
	old := [][2]int64{{86400 * 365, 1}, {86400 * 500, 0}}
	recent := [][2]int64{{86400 * 365, 1}, {now.Unix() - 10*86400, 0}}
	_ = year
	synthetic := []struct {
		name string
		data []byte
	}{
		{"x/julian", tzif('2', two, flags, old, "\nXXX3YYY,J60/2,J300/2\n")},
		{"x/doy", tzif('2', two, flags, old, "\nAAA-3BBB,59,300\n")},
		{"x/doy-reversed", tzif('2', two, flags, old, "\nAAA-3BBB,300/1:30,59/26\n")},
		{"x/default-rule", tzif('2', two, flags, old, "\nEST5EDT\n")},
		{"x/semicolon", tzif('3', two, flags, old, "\nEST5EDT;M3.2.0/2:00:00,M11.1.0\n")},
		{"x/quoted", tzif('2', two, flags, old, "\n<-0330>3:30<-0230>,M3.5.0/-1,M10.5.0/167\n")},
		{"x/seconds", tzif('2', two, flags, old, "\nLMT-1:27:44\n")},
		{"x/bad-footer", tzif('2', two, flags, old, "\nAB3\n")},
		{"x/bad-rule", tzif('2', two, flags, old, "\nEST5EDT,M13.1.0,M11.1.0\n")},
		{"x/no-footer", tzif('2', two, flags, old, "")},
		{"x/recent", tzif('2', two, flags, recent, "\nEST5EDT,M3.2.0,M11.1.0\n")},
		{"x/recent-fixed", tzif('2', two, flags, recent, "\n<+07>-7\n")},
		{"x/version1", tzif(0, two, flags, old, "")},
		{"x/no-transitions", tzif('2', []int32{5*3600 + 45*60}, []bool{false}, nil, "")},
		{"x/dst-first", tzif('2', []int32{3600, 7200, 0}, []bool{true, true, false}, [][2]int64{{1000, 1}, {86400 * 400, 0}}, "")},
		{"x/first-unused", tzif('2', []int32{3600, 7200, 0}, []bool{true, false, false}, [][2]int64{{1000, 1}, {86400 * 400, 2}}, "")},
		{"x/version4", tzif('4', two, flags, old, "\nEST5EDT\n")},
		{"x/no-zones", tzif('2', nil, nil, nil, "")},
		{"x/short", tzif('2', two, flags, old, "\nEST5EDT\n")[:70]},
		{"x/magic", append([]byte("TZjf"), tzif('2', two, flags, old, "")[4:]...)},
		{"x/zone-index", tzif('2', two, flags, [][2]int64{{1000, 2}}, "")},
	}
	for _, s := range synthetic {
		emit(s.name, s.data, now)
	}

	// The Windows rule of Go's own test zones (zoneinfo_windows.go) is the
	// real rule from 2008 on: Go's offsets from the zone database for those
	// years are what a table built from the rule must give.
	for _, name := range []string{"America/Los_Angeles", "Australia/Sydney"} {
		loc, err := time.LoadLocationFromTZData(name, zoneFile(z, name))
		if err != nil {
			panic(err)
		}
		start := time.Date(2009, 1, 1, 0, 0, 0, 0, time.UTC).Unix()
		end := time.Date(2036, 1, 1, 0, 0, 0, 0, time.UTC).Unix()
		prev := 1 << 30
		for sec := start; sec < end; sec += 3 * 3600 {
			_, off := time.Unix(sec, 0).In(loc).Zone()
			if off != prev {
				// The exact second of the change, and both sides of it.
				lo, hi := sec-3*3600, sec
				if prev != 1<<30 {
					for hi-lo > 1 {
						mid := (lo + hi) / 2
						if _, o := time.Unix(mid, 0).In(loc).Zone(); o == prev {
							lo = mid
						} else {
							hi = mid
						}
					}
					fmt.Printf("win %s %d %d\n", name, lo, prev)
					fmt.Printf("win %s %d %d\n", name, hi, off)
				}
				prev = off
			}
			if sec%(86400*45) < 3*3600 {
				fmt.Printf("win %s %d %d\n", name, sec, off)
			}
		}
	}
}
