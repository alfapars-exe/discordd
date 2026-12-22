//go:build ignore

// Writes vectors for social::go_quote and go_quote_bytes: inputs and
// strconv.Quote's output, both hex. The long input holds the code point
// before, at and after every change of strconv.IsPrint. The last group of
// inputs is not UTF-8: single bad bytes, sequences cut short, surrogates,
// overlong forms, code points past U+10FFFF, and bad bytes next to valid
// and escaped characters.
// Run from crates/server: go run tools/quote-vectors.go > tests/quote_go_vectors.txt
package main

import (
	"encoding/hex"
	"fmt"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

func main() {
	inputs := []string{
		"", "plain", "a\"b\\c", "x\ny\x01\x7f", "\a\b\f\n\r\t\v", "çağ 😀", "a\u00a0b\u200b\ufeff",
		"\U000e0001\U000f0000", "\u0378\u0379", "\U0010ffff", "\ufffd", "\u2028\u2029", "\u00ad",
		"\U0001f600\U0001faff\U0001fb00", "\u3000 \u1680", "\x00", "'`", "\ue000\uf8ff", "\U000e01f0",
	}
	var edges strings.Builder
	prev := false
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if !utf8.ValidRune(r) {
			continue
		}
		ok := strconv.IsPrint(r)
		if ok != prev {
			for _, c := range []rune{r - 1, r, r + 1} {
				if utf8.ValidRune(c) {
					edges.WriteRune(c)
				}
			}
			prev = ok
		}
	}
	inputs = append(inputs, edges.String())
	inputs = append(inputs,
		"\xff", "a\xffb", "\x80", "\xbf", "\xc3", "\xc3(", "\xe2\x82", "\xe2\x82x", "\xf0\x9f\x98", "\xf0\x9f",
		"\xed\xa0\x80", "\xed\xbf\xbf", "\xc0\xaf", "\xc1\xbf", "\xe0\x80\xaf", "\xf0\x80\x80\xaf",
		"\xf4\x90\x80\x80", "\xf5\x80\x80\x80", "\xf8\x88\x80\x80\x80", "\xfe\xff", "\xff\xfe\xfd",
		"\xef\xbf\xbd\xff", "\xff\xef\xbf\xbd", "ok\xfe\"\\\n\xffend", "\xffçağ\xfe😀\x80", "\u00a0\xff\u200b",
		"24h\xff", "\xe2\x28\xa1", "\xf0\x28\x8c\xbc", "\xf0\x90\x28\xbc", "\xc3\xa7\xc3",
	)
	for _, in := range inputs {
		fmt.Printf("%s %s\n", hex.EncodeToString([]byte(in)), hex.EncodeToString([]byte(strconv.Quote(in))))
	}
}
