//go:build ignore

// Writes bcrypt test vectors from Go's golang.org/x/crypto/bcrypt, the
// implementation the Go server uses, for crates/server/src/bcrypt.rs.
//
//	cd server && go run ../crates/server/tools/bcrypt-vectors.go > ../crates/server/tests/bcrypt_go_vectors.txt
package main

import (
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"strings"

	"golang.org/x/crypto/bcrypt"
)

var enc = base64.NewEncoding("./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789").WithPadding(base64.NoPadding)

func main() {
	passwords := []string{"", "a", "password", "Şifre-ğüçöı-密码-🔑", strings.Repeat("x", 71), strings.Repeat("y", 72), "hichat-login-timing-equalizer", "tab\tand\x00nul"}
	var hashes []string
	for i, pw := range passwords {
		cost := 4 + i%2
		if i == 2 {
			cost = 10
		}
		h, err := bcrypt.GenerateFromPassword([]byte(pw), cost)
		if err != nil {
			panic(err)
		}
		salt, err := enc.DecodeString(string(h[7:29]))
		if err != nil {
			panic(err)
		}
		fmt.Printf("gen\t%s\t%s\t%d %s\n", hex.EncodeToString([]byte(pw)), hex.EncodeToString(salt), cost, h)
		hashes = append(hashes, string(h))
	}
	cmp := func(stored, pw string) {
		res := "ok"
		if err := bcrypt.CompareHashAndPassword([]byte(stored), []byte(pw)); err != nil {
			res = strings.ReplaceAll(err.Error(), "\t", " ")
		}
		fmt.Printf("cmp\t%s\t%s\t%s\n", hex.EncodeToString([]byte(pw)), stored, res)
	}
	for i, h := range hashes {
		cmp(h, passwords[i])
		cmp(h, passwords[i]+"!")
	}
	long := hashes[5] // 72 x "y"
	cmp(long, strings.Repeat("y", 72)+"extra bytes are ignored")
	cmp(long, strings.Repeat("y", 71))
	// Other prefixes and malformed hashes.
	h := hashes[1]
	for _, v := range []string{"$2b$", "$2y$", "$2x$", "$3a$", "$1a$", "x2a$"} {
		cmp(v+h[4:], passwords[1])
	}
	cmp("$2$"+h[4:], passwords[1])
	cmp(h[:58], passwords[1])
	cmp(h+"trailing", passwords[1])
	cmp(strings.Replace(h, "$05$", "$03$", 1), passwords[1])
	cmp(strings.Replace(h, "$05$", "$x5$", 1), passwords[1])
	cmp(strings.Replace(h, "$05$", "$+5$", 1), passwords[1])
	cmp(h[:7]+"!"+h[8:], passwords[1])
	// Published OpenBSD vector.
	cmp("$2a$05$CCCCCCCCCCCCCCCCCCCCC.E5YPO9kmyuRGyh0XouQYb4YMJKvyOeW", "U*U")
}
