//go:build ignore

// Writes vectors for crates/server/src/servers/positions.rs: request bodies
// run through the reorder handlers' json.NewDecoder(r.Body).Decode(&body)
// into struct{ Items []models.PositionUpdate }, with the items Go filled in.
// Run from server/: go run ../crates/server/tools/positions-vectors.go > ../crates/server/tests/positions_go_vectors.txt
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func h(s string) string { return hex.EncodeToString([]byte(s)) }

var bodies = []string{
	``, `  `, `null`, `{}`, `[]`, `"x"`, `1`, `true`, `{`, `{"items":`,
	`{"items":null}`, `{"items":[]}`, `{"items":{}}`, `{"items":"x"}`, `{"items":1}`,
	`{"items":[{"id":"a","position":1}]}`,
	`{"items":[{"id":"a","position":1}]} trailing garbage`,
	`{"items":[{"id":"a","position":1}]}{"items":[]}`,
	`{"items":[{"id":"a","position":1},{"id":"b","position":-2}]}`,
	`{"items":[{"id":"a","position":1.0}]}`,
	`{"items":[{"id":"a","position":1e2}]}`,
	`{"items":[{"id":"a","position":-0}]}`,
	`{"items":[{"id":"a","position":9223372036854775807}]}`,
	`{"items":[{"id":"a","position":9223372036854775808}]}`,
	`{"items":[{"id":"a","position":"1"}]}`,
	`{"items":[{"id":"a","position":null}]}`,
	`{"items":[{"id":1,"position":1}]}`,
	`{"items":[{"id":null,"position":1}]}`,
	`{"items":[{"id":"a","position":1,"category_id":"c"}]}`,
	`{"items":[{"id":"a","position":1,"category_id":null}]}`,
	`{"items":[{"id":"a","position":1,"category_id":""}]}`,
	`{"items":[{"id":"a","position":1,"category_id":5}]}`,
	`{"items":[{"id":"a","position":1,"category_id":"c","category_id":null}]}`,
	`{"items":[null]}`, `{"items":[null,{"id":"b"}]}`, `{"items":[1]}`, `{"items":["a"]}`, `{"items":[[]]}`,
	`{"items":[{}]}`, `{"items":[{"unknown":{"deep":[1,2]}}]}`,
	`{"ITEMS":[{"ID":"a","Position":3,"Category_ID":"c"}]}`,
	`{"items":[{"id":"a","id":"b","position":1,"position":2}]}`,
	`{"items":[{"id":"a","position":5}],"items":[{"id":"b"}]}`,
	`{"items":[{"id":"a","position":5},{"id":"b","position":6}],"items":[{"position":7}]}`,
	`{"items":[{"id":"a","position":5},{"id":"b","position":6}],"items":[{"position":7}],"items":[{},{}]}`,
	`{"items":[{"id":"a","position":5}],"items":[],"items":[{}]}`,
	`{"items":[{"id":"a","position":5}],"items":null,"items":[{}]}`,
	`{"items":[{"id":"a","position":5,"category_id":"c"}],"items":[null]}`,
	`{"items":[{"id":"a"}],"items":5}`,
	`{"items":5,"items":[{"id":"a"}]}`,
	`{"items":[{"id":"a","position":1.5},{"id":"b","position":2}]}`,
	`{"items":[{"id":"\u00e9\ud800x","position":1}]}`,
	"{\"items\":[{\"id\":\"\xff\",\"position\":1}]}",
	`{"items":[{"id":"a","position":1}`,
	`{"items":[{"id":"a","position":1},]}`,
	`{"items":[{"id":"a","position":01}]}`,
	`{"ıtems":[{"id":"a"}]}`, `{"ſtems":[{"id":"a"}]}`,
	`{"items":[{"ıd":"a"}]}`, `{"items":[{"position":1,"categorY_id":"k"}]}`,
	" \n{\"items\":[{\"id\":\"a\",\"position\":2}]}\n",
}

func main() {
	for _, body := range bodies {
		var req struct {
			Items []models.PositionUpdate `json:"items"`
		}
		if err := json.NewDecoder(strings.NewReader(body)).Decode(&req); err != nil {
			fmt.Printf("%s\tfail\n", h(body))
			continue
		}
		var shown []string
		for _, it := range req.Items {
			cat := "nil"
			if it.CategoryID != nil {
				cat = h(*it.CategoryID)
			}
			shown = append(shown, h(it.ID)+":"+strconv.Itoa(it.Position)+":"+cat)
		}
		fmt.Printf("%s\tok\t%s\n", h(body), strings.Join(shown, ","))
	}
}
