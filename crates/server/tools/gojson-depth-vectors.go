//go:build ignore

// Writes the nesting vectors for crates/server/src/gojson.rs: how deep a
// request body may nest before encoding/json refuses it. A line: the shape,
// how many containers are open at once, json.Decoder's class for a login
// request that has the value in an unknown field ("top": the value alone,
// into an any), json.Unmarshal's class for the same bytes into an any, and
// json.Unmarshal's into map[string]json.RawMessage.
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/gojson-depth-vectors.go > ../crates/server/tests/gojson_depth_go_vectors.txt
package main

import (
	"encoding/json"
	"fmt"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func class(err error) string {
	if err == nil {
		return "ok"
	}
	if _, typ := err.(*json.UnmarshalTypeError); typ {
		return "type"
	}
	return "refused"
}

func main() {
	shapes := []struct{ name, open, inner, end string }{
		{"arrays", "[", "", "]"},
		{"arrays-scalar", "[", "1", "]"},
		{"objects", `{"a":`, "{}", "}"},
		{"objects-scalar", `{"a":`, "1", "}"},
		{"unclosed", "[", "", ""},
	}
	for _, s := range shapes {
		for _, depth := range []int{100, 3000, 6000, 9999, 10000, 10001, 10002, 20000} {
			n := depth
			if s.inner == "{}" {
				n-- // the innermost object is a container too
			}
			value := strings.Repeat(s.open, n) + s.inner + strings.Repeat(s.end, n)
			var a any
			var m map[string]json.RawMessage
			fmt.Printf("%s\ttop\t%d\t%s\t%s\t%s\n", s.name, depth,
				class(json.NewDecoder(strings.NewReader(value)).Decode(&a)),
				class(json.Unmarshal([]byte(value), &a)),
				class(json.Unmarshal([]byte(value), &m)))
			body := `{"username":"u","zz":` + value[len(s.open):max(len(s.open), len(value)-len(s.end))] + `}`
			if s.name == "unclosed" {
				continue
			}
			// One container less in the field: the login object is one.
			var req models.LoginRequest
			var b any
			var mm map[string]json.RawMessage
			fmt.Printf("%s\tlogin\t%d\t%s\t%s\t%s\n", s.name, depth,
				class(json.NewDecoder(strings.NewReader(body)).Decode(&req)),
				class(json.Unmarshal([]byte(body), &b)),
				class(json.Unmarshal([]byte(body), &mm)))
		}
	}
}
