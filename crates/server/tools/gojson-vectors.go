//go:build ignore

// Writes vectors for crates/server/src/gojson.rs: request bodies decoded by
// encoding/json.Decoder into the Go request structs, with the error class.
// Run from server/: go run ../crates/server/tools/gojson-vectors.go > ../crates/server/tests/gojson_go_vectors.txt
package main

import (
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func class(err error) string {
	var syn *json.SyntaxError
	var typ *json.UnmarshalTypeError
	switch {
	case err == nil:
		return "ok"
	case errors.Is(err, io.EOF):
		return "eof"
	case errors.Is(err, io.ErrUnexpectedEOF):
		return "syntax"
	case errors.As(err, &syn):
		return "syntax"
	case errors.As(err, &typ):
		return "type"
	}
	return "other:" + err.Error()
}

func h(s string) string { return hex.EncodeToString([]byte(s)) }

var bodies = []string{
	``, `   `, `null`, `{}`, `[]`, `"x"`, `123`, `true`,
	`{"username":"alice","password":"pw123456","email":"a@b.cd"}`,
	`{"username":"alice"} trailing garbage`,
	`{"username":"alice"}}`,
	`{"username":"alice"`,
	`{"username":"a","username":"b"}`,
	`{"username":"a","username":null}`,
	`{"USERNAME":"upper"}`,
	`{"UserName":"mixed","username":"exact"}`,
	`{"username":"exact","UserName":"mixed"}`,
	`{"uſername":"longs"}`,
	`{"display_name":"x","DISPLAY_NAME":"y"}`,
	"{\"passworK\":\"kelvin\"}",
	"{\"username\":\"\\ud800\"}",
	"{\"username\":\"\\ud83d\\ude00\"}",
	"{\"username\":\"\\udc00\\ud800x\"}",
	"{\"username\":\"\xff\xfe\"}",
	"{\"username\":\"\xe2\x82a\"}",
	"{\"username\":\"a\tb\"}",
	`{"username":123,"password":"still-set"}`,
	`{"username":{"a":1},"password":"after-object"}`,
	`{"username":[1,2],"email":"after-array"}`,
	`{"unknown":{"deep":[1,2,{"x":null}]},"username":"u"}`,
	`{"username":"u",}`,
	`{"username":01}`,
	`{"username":-0.5e+3,"password":"p"}`,
	`{"reactivate":true,"username":"r","mfa_code":"123456"}`,
	`{"reactivate":"yes","username":"r"}`,
	`{"reactivate":1}`,
	`{"reactivate":null,"username":"n"}`,
	`{"mfa_code":"1","MFA_Code":"2"}`,
	`{"username":"\u0041\/\"\\\b\f\n\r\t"}`,
	"\ufeff{}",
	`{"username":"x"}` + "\n" + `{"username":"y"}`,
	`{"username" : "spaced" , "password" : "p" }`,
	`{"username":"İı"}`,
	"{\"\u0130nvite_code\":\"dotted\"}",
	"{\"\u0131nvite_code\":\"dotless\"}",
	`{"invite_code":"i"}`,
	`{"username":"x","password":tru}`,
	`{"username":"x" "password":"y"}`,
}

func main() {
	for _, body := range bodies {
		var c models.CreateUserRequest
		err := json.NewDecoder(strings.NewReader(body)).Decode(&c)
		fmt.Printf("create\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n", h(body), class(err), h(c.Username), h(c.Password), h(c.DisplayName), h(c.Email), h(c.InviteCode))
		var l models.LoginRequest
		err = json.NewDecoder(strings.NewReader(body)).Decode(&l)
		r := "0"
		if l.Reactivate {
			r = "1"
		}
		fmt.Printf("login\t%s\t%s\t%s\t%s\t%s\t%s\n", h(body), class(err), h(l.Username), h(l.Password), h(l.MFACode), r)
	}
}
