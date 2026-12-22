//go:build ignore

// Writes vectors for the callers of crates/server/src/localtime.rs whose
// answer differs from UTC only near a month's end or a daylight saving
// change, which a parity run on one machine in one zone does not reach:
//
//	zone <name>                 a zone of Go's own lib/time/zoneinfo.zip
//	day <unix> <y> <m> <d> <reset> <days>
//	                            now.Date(), which is the quota year and month
//	                            (livekit_admin_service.go:530,574 and the
//	                            voice token and state paths), and
//	                            daysUntilNextReset(now, reset), copied below
//	                            from livekit_admin_service.go:604-621
//	cut <unix> <unix>           now.AddDate(0,0,-7), the app log retention
//	                            cutoff (app_log_service.go:198,373)
//	ago <unix> <seconds> <text> now.Add(-d).Format("2006-01-02 15:04:05"),
//	                            the history cutoff (sqlite_metrics_history.go:205-217)
//
// For each zone the instants are taken around every change of offset of
// 2026 (from five weeks before, so that the change falls inside a
// span counted to the next reset day, to three days after), at clock times
// that land in the skipped and in the repeated hour, and around each
// month's end of 2026.
//
// Run from crates/server: go run tools/localtime-callers-vectors.go > tests/localtime_callers_go_vectors.txt
package main

import (
	"archive/zip"
	"fmt"
	"io"
	"path/filepath"
	"runtime"
	"time"
)

var names = []string{
	"Europe/Istanbul", "America/New_York", "Australia/Lord_Howe", "Europe/Dublin",
	"Asia/Kathmandu", "America/Sao_Paulo", "Africa/Casablanca", "America/Nuuk",
	"Etc/UTC", "Etc/GMT+5", "Pacific/Chatham", "Asia/Tehran",
}

// daysUntilNextReset is services/livekit_admin_service.go:604-621, as it is.
func daysUntilNextReset(today time.Time, resetDay int) int {
	if resetDay < 1 {
		resetDay = 1
	}
	if resetDay > 28 {
		resetDay = 28 // matches the validator cap; never special-case Feb
	}
	year, month, day := today.Date()
	if resetDay >= day {
		return resetDay - day
	}
	// Reset day has passed for this month — count to next month's reset day.
	nextMonth := today.AddDate(0, 1, 0)
	ny, nm, _ := nextMonth.Date()
	target := time.Date(ny, nm, resetDay, 0, 0, 0, 0, today.Location())
	cur := time.Date(year, month, day, 0, 0, 0, 0, today.Location())
	return int(target.Sub(cur).Hours() / 24)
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

func main() {
	z, err := zip.OpenReader(filepath.Join(runtime.GOROOT(), "lib", "time", "zoneinfo.zip"))
	if err != nil {
		panic(err)
	}
	defer z.Close()
	from := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC).Unix()
	to := time.Date(2027, 1, 1, 0, 0, 0, 0, time.UTC).Unix()
	spans := []time.Duration{24 * time.Hour, 7 * 24 * time.Hour, 30 * 24 * time.Hour}
	resets := []int{-3, 1, 2, 9, 15, 27, 28, 31}
	// Clock times of the instants, as seconds into the UTC day.
	clocks := []int64{0, 1800, 3 * 3600, 9*3600 + 59*60 + 59, 14*3600 + 30*60, 86399}
	for _, name := range names {
		loc, err := time.LoadLocationFromTZData(name, zoneFile(z, name))
		if err != nil {
			panic(err)
		}
		fmt.Printf("zone %s\n", name)
		seen := map[int64]bool{}
		emit := func(unix int64, n int) {
			if seen[unix] {
				return
			}
			seen[unix] = true
			now := time.Unix(unix, 0).In(loc)
			y, m, d := now.Date()
			reset := resets[n%len(resets)]
			fmt.Printf("day %d %d %d %d %d %d\n", unix, y, int(m), d, reset, daysUntilNextReset(now, reset))
			other := resets[(n+3)%len(resets)]
			fmt.Printf("day %d %d %d %d %d %d\n", unix, y, int(m), d, other, daysUntilNextReset(now, other))
			fmt.Printf("cut %d %d\n", unix, now.AddDate(0, 0, -7).Unix())
			span := spans[n%len(spans)]
			fmt.Printf("ago %d %d %s\n", unix, int64(span/time.Second), now.Add(-span).Format("2006-01-02 15:04:05"))
		}
		n := 0
		// Around every change of offset.
		_, last := time.Unix(from, 0).In(loc).Zone()
		for t := from; t < to; t += 900 {
			_, offset := time.Unix(t, 0).In(loc).Zone()
			if offset == last {
				continue
			}
			last = offset
			// The second before, the change itself, and inside the hour
			// after it; seven days later, where the cutoff reaches back
			// across it.
			for _, at := range []int64{t - 1, t, t + 1799, t + 7*86400 - 1, t + 7*86400 + 1800} {
				emit(at, n)
				n++
			}
			for day := int64(-35); day <= 3; day++ {
				emit(t-t%86400+day*86400+clocks[n%len(clocks)], n)
				n++
			}
		}
		// Around each month's end of 2026, where the local date and the UTC
		// date name different months.
		for month := time.January; month <= time.December; month++ {
			end := time.Date(2026, month+1, 1, 0, 0, 0, 0, time.UTC).Unix()
			for _, at := range []int64{end - 14*3600, end - 3600, end - 1, end, end + 3600, end + 14*3600} {
				emit(at, n)
				n++
			}
		}
	}
}
