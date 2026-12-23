//go:build ignore

// Writes how Go reads the header and claims of signed tokens, for
// crates/server/src/jwt.rs. The texts are signed by the test itself, so a line
// holds them and not the token; "@200@" stands for 200 arrays in each other.
//
//	access <header> <claims> <ok|refused> <sid> <user_id> <username> <tv> <scope> <iss> <exp> <iat>
//
// is services.ValidateAccessToken's reading at the time `now`, and
//
//	livekit <header> <claims> <issuer|refused> <sha256|refused>
//
// what livekit/protocol's ParseAPIToken and then Verify take from it.
//
//	segment <text, quoted> <hex|refused>
//
// is how a token's base64 is read.
//
//	cd server && GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/jwt-claims-vectors.go > ../crates/server/tests/jwt_claims_go_vectors.txt
package main

import (
	"crypto/hmac"
	"crypto/sha256"
	"crypto/sha512"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"hash"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/golang-jwt/jwt/v5"
	"github.com/livekit/protocol/auth"
)

const now = 1_900_000_000

var secret = []byte("k")

func expand(text string) string {
	return regexp.MustCompile("@[0-9]+@").ReplaceAllStringFunc(text, func(m string) string {
		n, _ := strconv.Atoi(strings.Trim(m, "@"))
		return strings.Repeat("[", n) + strings.Repeat("]", n)
	})
}

func sign(header, claims string) string {
	b64 := base64.RawURLEncoding
	input := b64.EncodeToString([]byte(expand(header))) + "." + b64.EncodeToString([]byte(expand(claims)))
	alg := map[bool]func() hash.Hash{true: sha512.New, false: sha256.New}[strings.Contains(header, "HS512")]
	mac := hmac.New(alg, secret)
	mac.Write([]byte(input))
	return input + "." + b64.EncodeToString(mac.Sum(nil))
}

func date(d *jwt.NumericDate) string {
	if d == nil {
		return "nil"
	}
	return strconv.FormatInt(d.Unix(), 10)
}

func main() {
	const plain = `{"alg":"HS256","typ":"JWT"}`
	headers := []string{
		plain,
		`{"alg":"HS512"}`,
		`{"alg":"none"}`,
		`{"alg":"HS256","zz":@126@}`,
		`{"alg":"HS256","zz":@127@}`,
		`{"alg":"HS256","zz":@200@}`,
		`{"alg":"HS256","zz":@9999@}`,
		`{"alg":"HS256","zz":@10000@}`,
		`{"alg":"HS256","zz":@10001@}`,
		`{"alg":"HS384","alg":"HS256"}`,
		`{"alg":"HS256","alg":null}`,
		`{"alg":"HS256","alg":[]}`,
		`{"ALG":"HS256"}`,
		`{"alg":"HS256","zz":1e400}`,
		`{"alg":"HS256","zz":[{"a":-1e400}]}`,
		`{"alg":"HS256","zz":1e-400}`,
		`{"alg":"HS256"} `,
		`{"alg":"HS256"} x`,
		`{"alg":"HS256"`,
		`null`,
		`[]`,
		`{}`,
	}
	claims := []string{
		`{"sid":"s","user_id":"u","username":"n","tv":3,"scope":"media","iss":"mqvi","exp":2000000000,"iat":1800000000,"sub":"x","jti":"j"}`,
		`{"user_id":"u","zz":@126@}`,
		`{"user_id":"u","zz":@127@}`,
		`{"user_id":"u","zz":@200@}`,
		`{"user_id":"u","zz":@9999@}`,
		`{"user_id":"u","zz":@10000@}`,
		`{"user_id":"u","zz":@10001@}`,
		`{"user_id":"u","zz":1e400}`,
		`{"user_id":@1@}`,
		`{"user_id":@200@}`,
		`{"exp":@200@}`,
		`{"exp":{}}`,
		`{"tv":@1@}`,
		`{"aud":@1@}`,
		`{"aud":@2@}`,
		`{"aud":@200@}`,
		`{"aud":"a"}`,
		`{"aud":["a","b"]}`,
		`{"aud":["a",null]}`,
		`{"aud":["a",1]}`,
		`{"aud":{}}`,
		`{"aud":5}`,
		`{"aud":null}`,
		`{"aud":1e400}`,
		`{"user_id":"a","user_id":"b"}`,
		`{"user_id":"a","USER_ID":"b"}`,
		`{"User_Id":"a","user_id":null}`,
		`{"uſer_id":"a","ſid":"b"}`,
		`{"user_id":"\ud800\u00e9<"}`,
		`{"user_id":7}`,
		`{"username":true}`,
		`{"sub":1}`,
		`{"jti":1}`,
		`{"jti":null,"sub":null,"iss":null}`,
		`{"iss":1}`,
		`{"tv":1.5}`,
		`{"tv":1.0}`,
		`{"tv":-4}`,
		`{"tv":null}`,
		`{"tv":"4"}`,
		`{"tv":9223372036854775807}`,
		`{"tv":9223372036854775808}`,
		`null`,
		`[]`,
		`"x"`,
		`7`,
		``,
		` {} `,
		`{} {}`,
		`{"user_id":"u"`,
	}
	for _, name := range []string{"exp", "nbf", "iat"} {
		for _, v := range []string{
			`null`, `""`, `"4000000000"`, `" 4000000000"`, `"x"`, `true`, `[]`, `0`, `-1`, `-0.5`,
			`1899999999.9`, `1900000000`, `1900000000.0`, `1900000000.5`, `1900000001`, `1900000001.5`, `19e8`, `4e9`, `4000000000.7`,
			`1e18`, `9.2233720368547e18`, `1e19`, `1e300`, `-1e300`, `1e400`, `"1e400"`, `1e-400`,
		} {
			claims = append(claims, fmt.Sprintf(`{"user_id":"u","%s":%s}`, name, v))
		}
	}
	claims = append(claims, `{"exp":4000000000,"exp":null}`, `{"exp":1,"EXP":4000000000}`)

	access := func(header, body string) {
		fmt.Printf("access\t%s\t%s\t", header, body)
		token, err := jwt.ParseWithClaims(sign(header, body), &models.TokenClaims{}, func(token *jwt.Token) (any, error) {
			if _, ok := token.Method.(*jwt.SigningMethodHMAC); !ok {
				return nil, fmt.Errorf("unexpected signing method: %v", token.Header["alg"])
			}
			return secret, nil
		}, jwt.WithTimeFunc(func() time.Time { return time.Unix(now, 0) }))
		if err != nil {
			fmt.Println("refused")
			return
		}
		c := token.Claims.(*models.TokenClaims)
		fmt.Printf("ok\t%s\t%q\t%s\t%d\t%s\t%s\t%s\t%s\n", c.SessionID, c.UserID, c.Username, c.TokenVersion, c.Scope, c.Issuer, date(c.ExpiresAt), date(c.IssuedAt))
	}
	for _, h := range headers {
		access(h, `{"user_id":"u"}`)
	}
	for _, c := range claims {
		access(plain, c)
	}

	// Verify reads the clock itself, so no date here is near one.
	livekit := func(header, body string) {
		fmt.Printf("livekit\t%s\t%s\t", header, body)
		v, err := auth.ParseAPIToken(sign(header, body))
		if err != nil {
			fmt.Println("refused\trefused")
			return
		}
		_, grants, err := v.Verify(string(secret))
		if err != nil {
			fmt.Printf("%q\trefused\n", v.APIKey())
			return
		}
		fmt.Printf("%q\t%q\n", v.APIKey(), grants.Sha256)
	}
	for _, h := range headers {
		livekit(h, `{"iss":"key","exp":4000000000,"sha256":"h"}`)
	}
	for _, more := range []string{
		``, `,"zz":@126@`, `,"zz":@127@`, `,"zz":@200@`, `,"zz":@9999@`, `,"zz":@10000@`, `,"zz":1e400`,
		`,"sha256":null`, `,"sha256":5`, `,"SHA256":"g"`, `,"sha256":@200@`,
		`,"exp":null`, `,"exp":1`, `,"exp":"4000000000"`, `,"exp":@1@`, `,"exp":1e300`,
		`,"nbf":1`, `,"nbf":4000000000`, `,"nbf":null`, `,"nbf":""`, `,"iat":4000000000`, `,"iat":"x"`,
		`,"iss":null`, `,"iss":1`, `,"ISS":"other"`, `,"iss":""`,
		`,"sub":"s"`, `,"sub":1`, `,"jti":[]`, `,"aud":"a"`, `,"aud":@1@`, `,"aud":@2@`,
		`,"name":1`, `,"kind":@1@`, `,"metadata":5`, `,"roomPreset":{}`, `,"identity":7`, `,"name":"n","identity":"i"`,
	} {
		livekit(plain, `{"iss":"key","exp":4000000000,"sha256":"h"`+more+`}`)
	}
	livekit(plain, `{"exp":4000000000,"sha256":"h"}`)
	livekit(plain, `null`)

	for _, s := range []string{"", "e30", "e31", "e3", "e", "e30=", "e3\n0", "\r\ne30\n", "e 30", "-_8", "+/8", "e30x", "e30.", "e3\x00"} {
		out := "refused"
		if b, err := jwt.NewParser().DecodeSegment(s); err == nil {
			out = hex.EncodeToString(b)
		}
		fmt.Printf("segment\t%q\t%s\n", s, out)
	}
}
