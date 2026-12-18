//go:build ignore

// Writes vectors for crates/server/src/servers/role_ids.rs: request bodies
// run through MemberHandler.ModifyRoles' json.NewDecoder(r.Body).Decode(&req)
// into models.RoleModifyRequest, with the role ids Go filled in.
// Run from server/: go run ../crates/server/tools/roleids-vectors.go > ../crates/server/tests/roleids_go_vectors.txt
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func h(s string) string { return hex.EncodeToString([]byte(s)) }

var bodies = []string{
	``, `  `, `null`, `{}`, `[]`, `"x"`, `1`, `true`, `{`, `{"role_ids":`,
	`{"role_ids":null}`, `{"role_ids":[]}`, `{"role_ids":{}}`, `{"role_ids":"x"}`, `{"role_ids":1}`,
	`{"role_ids":["a"]}`, `{"role_ids":["a","b","a"]}`, `{"role_ids":[""]}`,
	`{"role_ids":["a"]} trailing garbage`, `{"role_ids":["a"]}{"role_ids":[]}`,
	`{"role_ids":[1]}`, `{"role_ids":["a",1,"b"]}`, `{"role_ids":[true]}`, `{"role_ids":[[]]}`, `{"role_ids":[{}]}`,
	`{"role_ids":[null]}`, `{"role_ids":[null,"b"]}`, `{"role_ids":["a",null]}`,
	`{"role_ids":["a","b"],"role_ids":[null]}`,
	`{"role_ids":["a","b"],"role_ids":[null,null,null]}`,
	`{"role_ids":["a"],"role_ids":["x",null]}`,
	`{"role_ids":["a","b","c"],"role_ids":["x"],"role_ids":[null,null,null]}`,
	`{"role_ids":["a","b"],"role_ids":[],"role_ids":[null]}`,
	`{"role_ids":["a","b"],"role_ids":null,"role_ids":[null,null]}`,
	`{"role_ids":["a"],"role_ids":5}`, `{"role_ids":5,"role_ids":["a"]}`,
	`{"ROLE_IDS":["a"]}`, `{"Role_Ids":["a"],"role_ids":["b"]}`, `{"roleids":["a"]}`, `{"role_ıds":["a"]}`, `{"ſole_ids":["a"]}`,
	`{"role_ids":["\u00e9\ud800x"]}`, "{\"role_ids\":[\"\xff\"]}",
	`{"role_ids":["a"]`, `{"role_ids":["a",]}`, `{"other":[1,{"x":2}],"role_ids":["a"]}`,
	" \n{\"role_ids\":[\"a\"]}\n",
}

func main() {
	for _, body := range bodies {
		var req models.RoleModifyRequest
		if err := json.NewDecoder(strings.NewReader(body)).Decode(&req); err != nil {
			fmt.Printf("%s\tfail\n", h(body))
			continue
		}
		var shown []string
		for _, id := range req.RoleIDs {
			shown = append(shown, h(id))
		}
		fmt.Printf("%s\tok\t%d\t%s\n", h(body), len(req.RoleIDs), strings.Join(shown, ","))
	}
}
