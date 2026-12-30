//go:build ignore

// Writes the nesting vectors for crates/server/src/gojson.rs: how deep a
// request body may nest before encoding/json refuses it. A line: the shape,
// how many containers are open at once, json.Decoder's class for a login
// request that has the value in an unknown field ("top": the value alone,
// into an any), json.Unmarshal's class for the same bytes into an any, and
// json.Unmarshal's into map[string]json.RawMessage. In "within" the unknown
// field stands between other members of the login request.
//
// Then the lines "marshal": how many maps are around a json.RawMessage, how
// deep it is, and whether json.Marshal writes it.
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

// nest builds a value of that many containers; the shapes are nested() in
// gojson.rs's tests.
func nest(shape string, depth int) string {
	switch shape {
	case "arrays":
		return strings.Repeat("[", depth) + strings.Repeat("]", depth)
	case "arrays-scalar":
		return strings.Repeat("[", depth) + "1" + strings.Repeat("]", depth)
	case "objects":
		return strings.Repeat(`{"a":`, depth-1) + "{}" + strings.Repeat("}", depth-1)
	case "objects-scalar":
		return strings.Repeat(`{"a":`, depth) + "1" + strings.Repeat("}", depth)
	case "mixed":
		var open, end strings.Builder
		for i := range depth {
			if i%2 == 0 {
				open.WriteString(`[0,"]",`)
			} else {
				open.WriteString(`{"b":"[","a":`)
			}
			if (depth-i)%2 == 1 {
				end.WriteString("]")
			} else {
				end.WriteString("}")
			}
		}
		return open.String() + "null" + end.String()
	case "escapes":
		return strings.Repeat(`{"\u005b\"[":["\\\"]}",`, depth/2) + strings.Repeat("[", depth%2) +
			`"\ud83d\ude00\n{"` + strings.Repeat("]", depth%2) + strings.Repeat("]}", depth/2)
	case "unclosed":
		return strings.Repeat("[", depth)
	}
	panic(shape)
}

func main() {
	for _, shape := range []string{"arrays", "arrays-scalar", "objects", "objects-scalar", "mixed", "escapes", "unclosed"} {
		for _, depth := range []int{100, 3000, 6000, 9999, 10000, 10001, 10002, 20000} {
			value := nest(shape, depth)
			var a any
			var m map[string]json.RawMessage
			fmt.Printf("%s\ttop\t%d\t%s\t%s\t%s\n", shape, depth,
				class(json.NewDecoder(strings.NewReader(value)).Decode(&a)),
				class(json.Unmarshal([]byte(value), &a)),
				class(json.Unmarshal([]byte(value), &m)))
			if shape == "unclosed" {
				continue
			}
			// One container less in the field: the login object is one.
			value = nest(shape, depth-1)
			for _, at := range []struct{ name, before, after string }{
				{"login", `{"username":"u","zz":`, `}`},
				{"within", `{"username":"u","p":[1,{"k":["v"]}],"zz":`, `,"password":"p","q":{"b":[true]}} `},
			} {
				body := at.before + value + at.after
				var req models.LoginRequest
				var b any
				var mm map[string]json.RawMessage
				fmt.Printf("%s\t%s\t%d\t%s\t%s\t%s\n", shape, at.name, depth,
					class(json.NewDecoder(strings.NewReader(body)).Decode(&req)),
					class(json.Unmarshal([]byte(body), &b)),
					class(json.Unmarshal([]byte(body), &mm)))
			}
		}
	}
	for around := range 4 {
		for depth := 9996; depth <= 10001; depth++ {
			var v any = json.RawMessage(nest("mixed", depth))
			for range around {
				v = map[string]any{"d": v}
			}
			_, err := json.Marshal(v)
			fmt.Printf("marshal\t%d\t%d\t%s\n", around, depth, class(err))
		}
	}
}
