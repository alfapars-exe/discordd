//go:build ignore

// Writes vectors for crates/server/src/redact.rs: inputs and
// pkg.RedactSecrets's output, both hex.
// Run from server/: go run ../crates/server/tools/redact-vectors.go > ../crates/server/tests/redact_go_vectors.txt
package main

import (
	"encoding/hex"
	"fmt"

	"github.com/argeinfina/hichat/pkg"
)

var inputs = []string{
	"", "plain id", "duplicate channel id: abc", "duplicate channel id: token=abc",
	"duplicate channel id: TOKEN=abc&x=1", "duplicate channel id: a token=x b secret=y\"z",
	"duplicate channel id: ticket=", "duplicate channel id: token=token=token=",
	"duplicate channel id: authtoken=abc", "duplicate channel id: api_key=k apikey=k",
	"password=hunter2", " password = 'quoted \\' value' rest", "sslpassword=abc def", "xpassword=abc",
	"host=db password=se\\ cret user=u", "PASSWORD='unterminated", "passw0rd=x",
	"postgres://user:pass@host/db", "HTTPS://u@h", "1x://u:p@h", "a+b.c-d://u:p@h@i",
	"authorization: Bearer abc.def", "Cookie=a=b; c=d\nnext line", "set-cookie : x\r\ny",
	"bearer    tok/+=~._-x rest", "BEARER\ttok", "bearerless", "Bearer", "bearer \u00a0tok",
	`{"password":"p\"w","token" : "t","other":"o"}`, `{"Access_Token":"x\\"}`, `"secret":"multi\nline"`,
	"duplicate channel id: ſecret=x", "duplicate channel id: \u212aey", "duplicate channel id: toKen=é&b",
	"duplicate channel id: tok\u00e9n=x", "duplicate channel id: ticket=x'y", "x=1", "?", ":", "\"",
	"duplicate channel id: bearer\u2003tok", "duplicate channel id: \u017fsl password=x",
	"duplicate channel id: http://user@host", "duplicate channel id: ftp://a b@c",
	"duplicate channel id: authorization\u00a0:x", "duplicate channel id: cookie:\u00a0x",
	"PassWord =x", "\tpassword=x\ty", "apassword=x", "ſslpaſſword=x", "Kelvin \u212a password=x",
	"duplicate channel id: \U0001F600token=\U0001F600 tail",
}

func main() {
	for _, in := range inputs {
		fmt.Printf("%s\t%s\n", hex.EncodeToString([]byte(in)), hex.EncodeToString([]byte(pkg.RedactSecrets(in))))
	}
}
