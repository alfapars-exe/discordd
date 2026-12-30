//go:build ignore

// Prints json.Unmarshal's syntax errors for the vectors that
// crates/server/src/notifications/online_friends.rs checks
// (tests/unmarshal_syntax_go_vectors.txt): one line per document, its hex,
// a tab and the hex of the error text (empty when it decodes). Run from
// server/ with the Go that builds the server (1.27.5, encoding/json on
// json/v2; no json GODEBUG applies to the module's go version):
//   go run ../crates/server/tools/unmarshal-syntax-vectors.go > ../crates/server/tests/unmarshal_syntax_go_vectors.txt
package main

import (
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"strings"
)

func main() {
	docs := []string{
		"", " ", "\t\n\r ", "{", "}", "]", ",", ":", " ,", ", ", ":1", "{\"a\"", "{\"a\":", "{\"a\":1", "{\"a\":1,",
		"[", "[1", "[1,", "tru", "tr", "nul", "fals", "1.", "-", "1e", "1e+", "\"abc", "\"a\\", "\"a\\u12",
		"x", "{}x", "{} x", "{a}", "{\"a\" 1}", "{\"a\":1 2}", "[1 2]", "\"a\x01\"", "\"\\x\"", "\"\\u12g4\"",
		"-a", "01", "1.e", "1e+a", "trUe", "nulL", "{\"a\":1}}", "{\"a\":[1,]}", "[,]", "\x80", "\xc3\xa9", "'",
		"\"", "\u00a0", "{\"a\":tru}", "{,}", "[]]", "{\"a\":1,}", "{\"a\":\"b\"} \t\r\n", "{\"\\u00e9\":1}", "0",
		"-0.5e-3", "\x7f", "\x00", "\t{", "1 ", "{\"a\":nul}", "{\"a\":1]", "[1}", "{]", "[}", "{\"a\"]", "\"\\u1g\"",
		"\"\\u1 \"", "\"\\u`\"", "\"\\u\xff\"", "\"\\\xc3\xa9\"", "\"\\ud800\"", "\"\\ud800\\u0041\"", "\"\xff\"",
		"\"\xe2\x82\"", "\"\xe2\x82", "\"\xe2", "\"\xed\xa0\x80\"", "{\"a\":1,\"a\":2}", "{\"a\":\"\xff\"}",
		"[1,2,3", "[1,2,3,", "[-]", "[-01]", "[1.5e]", "[1.5e-]", "[.5]", "[+1]", "{\"\":{}}", "\"\\u0000\"",
		"\"\\u00\"", "\"\\u", "\"\\u0", "\"\\uZ", "\"\\\"", "\"\\/\"", "1x", "truex", "nullnull", "[true false]",
		"{\"a\" : 1 , \"b\" : [ ] }", "{\"notifications\":{\"onlineFriendNotifications\":true}} ,",
		"\xef\xbb\xbf{}", "{\"a\":\x01}", "[\"\t\"]", "\"\u2028\"", "{\"a\":1}\x00", "{1:2}", "{null:1}",
		"[1,,2]", "[1:2]", "{\"a\",1}", "{\"a\"::1}", "-", "--1", "-0", "-00", "0.0.0", "1E5", "1e05",
		strings.Repeat("[", 10000) + strings.Repeat("]", 10000),
		strings.Repeat("[", 10001) + strings.Repeat("]", 10001),
		strings.Repeat("{\"a\":", 10000) + "1" + strings.Repeat("}", 10000),
		strings.Repeat("{\"a\":", 10001) + "1" + strings.Repeat("}", 10001),
		strings.Repeat("[", 10001),
		strings.Repeat("[", 9999) + "{\"a\":[" + strings.Repeat("]", 9999),
	}
	r := rand.New(rand.NewPCG(1, 2))
	atoms := []string{"{", "}", "[", "]", "\"", ":", ",", "\\", "u", "0", "1", "9", "-", "+", ".", "e", "E",
		"t", "r", "n", "l", "f", "a", "s", "x", " ", "\t", "\n", "\x01", "\x80", "\xc3\xa9", "\xe2\x82",
		"`", "'", "true", "null", "false", "\"k\"", "\"k\":", "12", "\\u00", "\\n", "\u00a0", "\x7f"}
	for range 3000 {
		var sb strings.Builder
		for range r.IntN(12) {
			sb.WriteString(atoms[r.IntN(len(atoms))])
		}
		docs = append(docs, sb.String())
	}
	valid := []string{
		`{"notifications":{"onlineFriendNotifications":true},"privacy":{"shareOnlineUpdates":false}}`,
		`{"a":[1,-2.5e+3,true,false,null,"x\"\\\/\b\f\n\r\t\u00e9y"],"b":{}}`,
		`[{"k":"v"},[],{}]`,
	}
	for range 3000 {
		d := []byte(valid[r.IntN(len(valid))])
		for range 1 + r.IntN(3) {
			p := r.IntN(len(d) + 1)
			switch r.IntN(3) {
			case 0:
				d = append(d[:p], append([]byte(atoms[r.IntN(len(atoms))]), d[p:]...)...)
			case 1:
				if p < len(d) {
					d = append(d[:p], d[p+1:]...)
				}
			default:
				d = d[:p]
			}
		}
		docs = append(docs, string(d))
	}
	for _, d := range docs {
		var v any
		text := ""
		if err := json.Unmarshal([]byte(d), &v); err != nil {
			var se *json.SyntaxError
			if !errors.As(err, &se) {
				panic(err)
			}
			text = err.Error()
		}
		fmt.Printf("%s\t%s\n", hex.EncodeToString([]byte(d)), hex.EncodeToString([]byte(text)))
	}
}
