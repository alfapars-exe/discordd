// Prints `op<TAB>hex input<TAB>Go's result` lines for the Rust port of
// models/profile_showcase.go (src/users/showcase.rs). Run from server/:
//
//	go run ../crates/server/tools/showcase-vectors.go > ../crates/server/tests/showcase_go_vectors.txt
package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func emit(op, input, result string) {
	fmt.Printf("%s\t%s\t%s\n", op, hex.EncodeToString([]byte(input)), result)
}

func marshal(s *models.ProfileShowcase) string {
	raw, err := json.Marshal(s)
	if err != nil {
		return "MARSHAL " + err.Error()
	}
	return string(raw)
}

func main() {
	urls := []string{
		"https://example.com", "http://example.com/a?b#c", "https://EXAMPLE.com:8080/x",
		"ftp://example.com", "https://", "https:///path", "https://user@example.com",
		"https://user:pw@example.com", "//example.com", "example.com", "https:example.com",
		"HTTPS://example.com", "hTtP://x", "https://[::1]/", "https://[::1]:80/", "https://[::1",
		"https://[]/", "https://a:b", "https://a:80", "https://a:", "https://:80", "https://%41.com",
		"https://%zz.com", "https://a.com/%zz", "https://a.com/#%zz", "https://a.com/?%zz",
		"https://a b.com", "https://a.com/a b", "https://a.com\x7f", "https://a.com/\x01",
		"https://a.com/?", "https://a.com?x", "https://a.com#", "https://a{b}.com", "https://a|b.com",
		"https://ä.com", "https://%c3%a4.com", "https://%25.com", "https://[fe80::1%25en0]/",
		"https://[fe80::1%en0]/", "https://a.com:99999999999999", "1http://a.com", "h+t://a",
		"https://a.com" + strings.Repeat("a", 2040), "https://a.com" + strings.Repeat("a", 2036),
		"https://a.com/@x", "https://a@b@c", "https://a.com?u=@", "https://a.com#@",
		"https://\\a.com", "https://a.com\\b", "https://a.com/%", "https://%2", "https://[::1]x",
		"https://[::1]:x", "https://a]b", "https://a[b", "https://*.com", "https://a,b;c=d",
		"https://a<b>.com", "https://a\"b", "https://a'b", "https://a`b", "https://a^b", "http://.",
	}
	for _, u := range urls {
		s := models.ProfileShowcase{Links: []models.ProfileLink{{ID: "a", Label: "a", URL: u}}}
		emit("url", u, fmt.Sprint(s.Validate() == nil))
	}

	docs := []string{
		`{}`, `null`, `[]`, `"x"`, `{"widgets":null,"links":null}`, `{"version":5,"updated_at":"t","scope_server_id":"s"}`,
		`{"theme":{"primary":"#AbCdEf","secondary":""},"watching":" w ","widgets":[{"id":"a","type":"wishlist","items":[]}],"links":[{"id":"l","label":"L","url":"https://x","visible":true}]}`,
		`{"THEME":{"PRIMARY":"#000000"},"Watching":"x","WIDGETS":[{"ID":"z","Type":"t","ITEMS":["a",null,"b"]}]}`,
		`{"widgets":[{"items":["a","b"]}],"widgets":[{"title":"t"}]}`,
		`{"widgets":[{"id":"a"},{"id":"b"}],"widgets":[{"title":"t"}]}`,
		`{"widgets":[null,{"id":"b"}]}`, `{"version":1.5}`, `{"version":"1"}`, `{"version":1e2}`,
		`{"version":-0}`, `{"version":9223372036854775808}`, `{"theme":[]}`, `{"theme":null}`,
		`{"links":[{"visible":"yes"}]}`, `{"links":[{"visible":null}]}`, `{"links":{}}`, `{"unknown":1}`,
		`{"watching":"<&>\u2028"}`, `{"watching":"\ud800"}`, "{\"watching\":\"\xff\"}", `{"widgets":[{"items":[1]}]}`,
		`{"widgets":[{"id":"x","items":[]}]}`, ` {} `, `{} x`, `{"theme":{"primary":1,"secondary":"s"}}`,
		`{"ſcope_server_id":"k"}`, `{"K":1}`,
	}
	for _, d := range docs {
		var out models.ProfileShowcase
		if err := json.Unmarshal([]byte(d), &out); err != nil {
			emit("unmarshal", d, "ERR")
			continue
		}
		out.NormalizeCollections()
		emit("unmarshal", d, marshal(&out))
	}

	w := func(fields string) string { return `{"showcase":{"widgets":[` + fields + `]}}` }
	l := func(fields string) string { return `{"showcase":{"links":[` + fields + `]}}` }
	many := func(n int, f func(i int) string) string {
		parts := make([]string, n)
		for i := range parts {
			parts[i] = f(i)
		}
		return strings.Join(parts, ",")
	}
	puts := []string{
		`{}`, `{"expected_version":3}`, `{"expected_version":-1}`, `{"Expected_Version":2,"SHOWCASE":{}}`,
		`{"extra":1}`, `{"showcase":{"extra":1}}`, `{"showcase":{"theme":{"x":1}}}`, `{"showcase":{"widgets":[{"x":1}]}}`,
		`{"showcase":null}`, `null`, `[]`, `{} {"x":1}`, `{} [`, `{`, ``, ` `, `{"showcase":{}} trailing`,
		`{"showcase":{"version":9,"updated_at":"u","scope_server_id":"s"}}`,
		`{"showcase":{"watching":"` + strings.Repeat("é", 80) + `"}}`, `{"showcase":{"watching":"` + strings.Repeat("é", 81) + `"}}`,
		`{"showcase":{"watching":"  ` + strings.Repeat("a", 80) + `  "}}`,
		`{"showcase":{"theme":{"primary":"#12345g"}}}`, `{"showcase":{"theme":{"primary":"#123456"}}}`,
		`{"showcase":{"theme":{"secondary":"123456"}}}`, `{"showcase":{"theme":{"primary":"#１２３"}}}`,
		w(`{"id":" a ","type":" wishlist ","title":" t ","game":" g ","url":" https://x.com ","items":[" i "]}`),
		w(`{"id":"a","type":"bogus"}`), w(`{"id":"","type":"wishlist"}`), w(`{"id":"  ","type":"wishlist"}`),
		w(`{"id":"a","type":"wishlist"},{"id":"a","type":"liked_games"}`), w(`{"id":"a","type":"wishlist"},{"id":" a","type":"liked_games"}`),
		w(`{"id":"` + strings.Repeat("x", 64) + `","type":"game_link"}`), w(`{"id":"` + strings.Repeat("x", 65) + `","type":"game_link"}`),
		w(`{"id":"` + strings.Repeat("é", 33) + `","type":"game_link"}`),
		w(`{"id":"a","type":"favorite_game","title":"` + strings.Repeat("ş", 80) + `"}`),
		w(`{"id":"a","type":"favorite_game","title":"` + strings.Repeat("ş", 81) + `"}`),
		w(`{"id":"a","type":"rotation_games","game":"` + strings.Repeat("g", 101) + `"}`),
		w(`{"id":"a","type":"rotation_games","url":"ftp://x"}`), w(`{"id":"a","type":"rotation_games","url":"   "}`),
		w(`{"id":"a","type":"liked_games","items":[` + many(50, func(int) string { return `"x"` }) + `]}`),
		w(`{"id":"a","type":"liked_games","items":[` + many(51, func(int) string { return `"x"` }) + `]}`),
		w(`{"id":"a","type":"liked_games","items":["` + strings.Repeat("i", 101) + `"]}`),
		w(`{"id":"a","type":"liked_games","items":["  ` + strings.Repeat("i", 100) + `  "]}`),
		w(many(12, func(i int) string { return fmt.Sprintf(`{"id":"w%d","type":"wishlist"}`, i) })),
		w(many(13, func(i int) string { return fmt.Sprintf(`{"id":"w%d","type":"wishlist"}`, i) })),
		w(`{"id":"a","type":"wishlist","items":[]}`), w(`{"id":"a","type":"wishlist","items":null}`),
		l(`{"id":" l ","label":" L ","url":" https://a.com ","visible":true}`), l(`{"id":"l","label":"  ","url":"https://a.com"}`),
		l(`{"id":"l","label":"` + strings.Repeat("ö", 40) + `","url":"https://a.com"}`),
		l(`{"id":"l","label":"` + strings.Repeat("ö", 41) + `","url":"https://a.com"}`),
		l(`{"id":"l","label":"x","url":""}`), l(`{"id":"l","label":"x","url":"https://u@a.com"}`),
		l(`{"id":"l","label":"x","url":"https://a.com"},{"id":"l","label":"y","url":"https://b.com"}`),
		l(many(12, func(i int) string { return fmt.Sprintf(`{"id":"l%d","label":"x","url":"https://a.com"}`, i) })),
		l(many(13, func(i int) string { return fmt.Sprintf(`{"id":"l%d","label":"x","url":"https://a.com"}`, i) })),
		`{"showcase":{"widgets":[{"id":"a","type":"wishlist"}],"links":[{"id":"a","label":"x","url":"https://a.com"}]}}`,
		`{"showcase":{"watching":"<b>&amp;\u2028</b>","widgets":[{"id":"<i>","type":"game_link","items":["<&>"]}]}}`,
		`{"expected_version":1.0}`, `{"expected_version":"1"}`, `{"expected_version":null,"showcase":null}`,
	}
	for _, p := range puts {
		var body struct {
			ExpectedVersion int64                  `json:"expected_version"`
			Showcase        models.ProfileShowcase `json:"showcase"`
		}
		dec := json.NewDecoder(bytes.NewReader([]byte(p)))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&body); err != nil {
			emit("put", p, "ERR")
			continue
		}
		ok := body.Showcase.Validate() == nil
		emit("put", p, fmt.Sprintf("%d %v %s", body.ExpectedVersion, ok, marshal(&body.Showcase)))
	}
}
