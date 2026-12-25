//go:build ignore

// Writes the vectors of `quoted_error_line` (crates/server/src/music/
// pipeline.rs): yt-dlp's last ERROR line as playTrack puts it into its
// error text. The two functions are copied from
// server/services/music_bot_errors.go:178-199, where they are private.
//
// A line: the stderr tail in hex, then the quoted line; nothing where there
// is none. Run from server/:
//
//	go run ../crates/server/tools/yt-error-line-vectors.go > ../crates/server/tests/yt_error_line_go_vectors.txt
package main

import (
	"encoding/hex"
	"fmt"
	"strconv"
	"strings"
)

func lastYtDlpErrorLine(tail string) string {
	lines := strings.Split(tail, "\n")
	for i := len(lines) - 1; i >= 0; i-- {
		line := strings.TrimSpace(lines[i])
		if strings.HasPrefix(line, "ERROR:") {
			return line
		}
	}
	return ""
}

func truncateRunes(s string, n int) string {
	if len(s) <= n {
		return s
	}
	r := []rune(s)
	if len(r) <= n {
		return s
	}
	return string(r[:n])
}

func main() {
	long := strings.Repeat("ığüşöç", 48) // 288 runes, "ERROR: " makes 295
	for _, tail := range []string{
		"", "\n", "WARNING: x\n", "ERROR:", "ERROR: \n", " \t ERROR: a \r\n", "ERROR: a\nERROR: b\nafter\n", "xERROR: a\n", "error: a\n",
		"ERROR: \xff\n", "ERROR: \xe2\x82\n", "ERROR: \xe2\x82 \xff\xfe end\n", "\xffERROR: a\n", "ERROR: a\xff \n", "ERROR: a \xff\n", " \xff ERROR: a\n",
		"\u00a0ERROR: a\u2003\u0085\n", "\u200bERROR: a\n", "ERROR: a\u200b\n", "\x85ERROR: a\n", "ERROR: a\xc2\n", "ERROR: \"q\" \\ \x00 \x7f\n",
		"ERROR: " + long + "\n", "ERROR: " + long + "12345\n", "ERROR: " + long + "123456\n", "ERROR: " + long + "1234\xff\n",
		"ERROR: " + long + "1234\xff\xfe\n", "ERROR: \xff\xe2\x82 " + long + "\n", "ERROR: \xff" + strings.Repeat("a", 292) + "\n", "ERROR: \xff" + strings.Repeat("a", 293) + "\n",
	} {
		line := lastYtDlpErrorLine(tail)
		if line != "" {
			line = strconv.Quote(truncateRunes(line, 300))
		}
		fmt.Printf("%s\t%s\n", hex.EncodeToString([]byte(tail)), line)
	}
}
