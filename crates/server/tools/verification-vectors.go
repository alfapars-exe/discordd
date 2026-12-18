//go:build ignore

// Writes vectors for decode_verification in crates/server/src/auth/handlers.rs:
// request bodies run through handlers.decodeVerificationBody's steps (a 4 KiB
// MaxBytesReader, one Decode into the handler's struct, a second Decode that
// must be io.EOF) with the fields Go filled in.
// Run from server/: go run ../crates/server/tools/verification-vectors.go > ../crates/server/tests/verification_go_vectors.txt
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
)

type requestBody struct {
	ExpectedUserID string `json:"expected_user_id"`
	Generation     *int64 `json:"generation"`
}

type verifyBody struct {
	Token string `json:"token"`
}

// The body of handlers.decodeVerificationBody, minus the error response.
func decode(body string, target any) bool {
	r := httptest.NewRequest(http.MethodPost, "/", strings.NewReader(body))
	w := httptest.NewRecorder()
	r.Body = http.MaxBytesReader(w, r.Body, 4096)
	decoder := json.NewDecoder(r.Body)
	if err := decoder.Decode(target); err != nil {
		return false
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return false
	}
	return true
}

func h(s string) string { return hex.EncodeToString([]byte(s)) }

var bodies = []string{
	``, `  `, `null`, ` null `, `{}`, `[]`, `"x"`, `1`, `true`,
	`{"expected_user_id":"u1","generation":0}`,
	`{"expected_user_id":"u1","generation":7}` + "\n\t ",
	`{"expected_user_id":"u1","generation":-3}`,
	`{"expected_user_id":"u1","generation":1.0}`,
	`{"expected_user_id":"u1","generation":1e2}`,
	`{"expected_user_id":"u1","generation":-0}`,
	`{"expected_user_id":"u1","generation":9223372036854775807}`,
	`{"expected_user_id":"u1","generation":9223372036854775808}`,
	`{"expected_user_id":"u1","generation":-9223372036854775808}`,
	`{"expected_user_id":"u1","generation":"1"}`,
	`{"expected_user_id":"u1","generation":true}`,
	`{"expected_user_id":"u1","generation":null}`,
	`{"expected_user_id":"u1","generation":4,"generation":null}`,
	`{"expected_user_id":"u1","generation":null,"generation":5}`,
	`{"expected_user_id":1,"generation":2}`,
	`{"EXPECTED_USER_ID":"u2","Generation":3}`,
	`{"expected_user_id":"u1","generation":2} {}`,
	`{"expected_user_id":"u1","generation":2}}`,
	`{"expected_user_id":"u1","generation":2`,
	`{"expected_user_id":"u1","generation":2,"extra":[1,{"a":null}]}`,
	`{"token":"` + strings.Repeat("ab", 32) + `"}`,
	`{"token":"` + strings.Repeat("AB", 32) + `"}`,
	`{"token":null}`,
	`{"token":12}`,
	`{"TOKEN":"x","token":"y"}`,
	"{\"token\":\"\xff\"}",
	`{"token":"` + strings.Repeat("a", 4084) + `"}`,
	`{"token":"` + strings.Repeat("a", 4085) + `"}`,
	`{"token":"` + strings.Repeat("a", 4084) + `"} `,
	`{"token":"a"}` + strings.Repeat(" ", 4084),
	`{"token":"a"}` + strings.Repeat(" ", 4083),
	"\ufeff{}",
}

func field(set bool, s string) string {
	if !set {
		return "-"
	}
	return h(s)
}

func main() {
	for _, b := range bodies {
		var r requestBody
		ok := decode(b, &r)
		gen := "nil"
		if r.Generation != nil {
			gen = fmt.Sprint(*r.Generation)
		}
		fmt.Printf("request\t%s\t%v\t%s\t%s\n", h(b), ok, field(ok, r.ExpectedUserID), gen)
		var v verifyBody
		ok = decode(b, &v)
		fmt.Printf("verify\t%s\t%v\t%s\t-\n", h(b), ok, field(ok, v.Token))
	}
}
