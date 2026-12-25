//go:build ignore

// Writes vectors for crates/server/src/devices/mod.rs.
//
//	go run ../crates/server/tools/device-decode-vectors.go decode > ../crates/server/tests/device_decode_go_vectors.txt
//	go run ../crates/server/tools/device-decode-vectors.go roster > ../crates/server/tests/device_roster_go_vectors.txt
//
// decode: request bodies through DeviceHandler's
// json.NewDecoder(r.Body).Decode(&req) into models.RegisterDeviceRequest and
// models.UploadPrekeysRequest, with the fields Go filled in.
// roster: readDeviceRoster's key revision for some device rows.
// Run from server/.
package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func h(s string) string { return hex.EncodeToString([]byte(s)) }

func keys(list []models.OTPKey) string {
	var out []string
	for _, k := range list {
		out = append(out, fmt.Sprintf("%d:%s", k.PrekeyID, h(k.PublicKey)))
	}
	return strings.Join(out, ",")
}

var register = []string{
	``, ` `, `null`, `{}`, `[]`, `"x"`, `{`, `{"device_id":"d"} trailing`, `{"device_id":"d"}{"x":1}`,
	`{"device_id":"d","display_name":"n","identity_key":"i","signing_key":"s","signed_prekey":"p","signed_prekey_id":7,"signed_prekey_signature":"g","registration_id":42}`,
	`{"device_id":1}`, `{"signed_prekey_id":"7"}`, `{"signed_prekey_id":7.0}`, `{"signed_prekey_id":1e2}`,
	`{"signed_prekey_id":9223372036854775807}`, `{"signed_prekey_id":9223372036854775808}`, `{"registration_id":-1}`,
	`{"signed_prekey_id":null,"device_id":null}`, `{"DEVICE_ID":"a","Device_Id":"b"}`, `{"device_id":"a","device_id":"b"}`,
	`{"unknown":1,"device_id":"x"}`, `{"device_id":"\u00e9\ud800x"}`, "{\"device_id\":\"\xff\"}",
	`{"one_time_prekeys":null}`, `{"one_time_prekeys":[]}`, `{"one_time_prekeys":{}}`, `{"one_time_prekeys":"x"}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"},{"prekey_id":2,"public_key":"b"}]}`,
	`{"one_time_prekeys":[null]}`, `{"one_time_prekeys":[1]}`, `{"one_time_prekeys":[{"prekey_id":"1"}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}],"one_time_prekeys":[{"prekey_id":2}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"},{"prekey_id":2,"public_key":"b"}],"one_time_prekeys":[{"public_key":"c"}],"one_time_prekeys":[null,null]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}],"one_time_prekeys":[],"one_time_prekeys":[{}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}],"one_time_prekeys":null,"one_time_prekeys":[{}]}`,
	`{"one_time_prekeys":[{"PREKEY_ID":5,"Public_Key":"z","extra":[1]}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}]`,
}

var upload = []string{
	``, `null`, `{}`, `[]`, `{"one_time_prekeys":[]}`, `{"one_time_prekeys":null}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}]}`, `{"one_time_prekeys":[{"prekey_id":1,"public_key":" "}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}],"ONE_TIME_PREKEYS":[{"prekey_id":2}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"},{"prekey_id":2,"public_key":"b"}],"one_time_prekeys":[null]}`,
	`{"one_time_prekeys":[{"prekey_id":1.5,"public_key":"a"}]}`, `{"one_time_prekeys":[{"prekey_id":1,"public_key":2}]}`,
	`{"one_time_prekeys":[{"prekey_id":1,"public_key":"a"}]} {"one_time_prekeys":[]}`,
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "roster" {
		rows := []struct {
			identity string
			signing  *string
			reg      int
		}{
			{"id", nil, 0}, {"id", ptr("sig"), 42}, {"<a&b>", ptr(""), -7}, {"\u2028x\"\\", nil, 9007199254740993},
			{"tab\tnl\n", ptr("ctl\x01\x7f"), 1}, {"é漢字", ptr("é"), 2147483648},
		}
		for _, r := range rows {
			encoded, _ := json.Marshal([]any{r.identity, r.signing, r.reg})
			digest := sha256.Sum256(append([]byte("hichat-device-roster-v1\x00"), encoded...))
			s := "nil"
			if r.signing != nil {
				s = h(*r.signing)
			}
			fmt.Printf("%s\t%s\t%d\t%s\n", h(r.identity), s, r.reg, hex.EncodeToString(digest[:]))
		}
		return
	}
	for _, body := range register {
		var req models.RegisterDeviceRequest
		if err := json.NewDecoder(strings.NewReader(body)).Decode(&req); err != nil {
			fmt.Printf("register\t%s\tfail\n", h(body))
			continue
		}
		fmt.Printf("register\t%s\tok\t%s|%s|%s|%s|%s|%d|%s|%d|%s\n", h(body), h(req.DeviceID), h(req.DisplayName),
			h(req.IdentityKey), h(req.SigningKey), h(req.SignedPrekey), req.SignedPrekeyID, h(req.SignedPrekeySig),
			req.RegistrationID, keys(req.OneTimePrekeys))
	}
	for _, body := range upload {
		var req models.UploadPrekeysRequest
		if err := json.NewDecoder(strings.NewReader(body)).Decode(&req); err != nil {
			fmt.Printf("upload\t%s\tfail\n", h(body))
			continue
		}
		fmt.Printf("upload\t%s\tok\t%s\n", h(body), keys(req.OneTimePrekeys))
	}
}

func ptr(s string) *string { return &s }
