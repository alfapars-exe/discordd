//go:build ignore

// Writes vectors from server/pkg/crypto (AES-GCM secrets, E2EE backup HMAC,
// TOTP) for crates/server/src/gocrypto.rs.
//
//	cd server && go run ../crates/server/tools/gocrypto-vectors.go > ../crates/server/tests/gocrypto_go_vectors.txt
package main

import (
	"crypto/aes"
	"crypto/cipher"
	"encoding/base64"
	"encoding/hex"
	"fmt"

	hc "github.com/argeinfina/hichat/pkg/crypto"
)

func main() {
	keyHex := "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
	key, _ := hc.DeriveKey(keyHex)
	for _, pt := range []string{"", "livekit-secret", "Şifre ✓ 🔑", string(make([]byte, 300))} {
		ct, err := hc.Encrypt(pt, key)
		if err != nil {
			panic(err)
		}
		fmt.Printf("aes-open\t%s\t%s\t%s\n", keyHex, ct, hex.EncodeToString([]byte(pt)))
	}
	// Deterministic seal with a fixed nonce, the layout Encrypt produces.
	block, _ := aes.NewCipher(key)
	gcm, _ := cipher.NewGCM(block)
	nonce := []byte("fixed-nonce!")
	fmt.Printf("aes-seal\t%s\t%s\t%s\t%s\n", keyHex, hex.EncodeToString(nonce), hex.EncodeToString([]byte("hello")), base64.StdEncoding.EncodeToString(gcm.Seal(nonce, nonce, []byte("hello"), nil)))
	// What Decrypt says of a stored secret it cannot open: the text reaches
	// app_logs through the music bot and the LiveKit webhook.
	sealed, _ := hc.Encrypt("livekit-secret", key)
	bad := []string{"", "AAAA", "AAAAAAAAAAAAAAAA", "not base64", "Şifre", sealed[:len(sealed)-4], "B" + sealed[1:], sealed + "A", "AA\r\n=", "AAAA\nA", "AA=\n", "AA=\r=\n", "A\nA=A", "AAA=\nA", "AA=\n=\nA"}
	// Every string of up to five of these.
	var grow func(string)
	grow = func(s string) {
		if _, err := base64.StdEncoding.DecodeString(s); err != nil {
			bad = append(bad, s)
		}
		if len(s) < 5 {
			for _, c := range "A=\n*" {
				grow(s + string(c))
			}
		}
	}
	grow("")
	for _, s := range bad {
		if _, err := hc.Decrypt(s, key); err != nil {
			fmt.Printf("aes-bad\t%s\t%s\n", hex.EncodeToString([]byte(s)), err)
		}
	}
	for _, master := range []string{"master-key-material", ""} {
		hk := hc.DeriveBackupHMACKey([]byte(master))
		for _, v := range []int{0, 3, -5} {
			fmt.Printf("hmac\t%s\t%d\t%s\n", hex.EncodeToString([]byte(master)), v, hc.BackupHMAC(hk, "user-1", v, "aes-256-gcm", "ZGF0YQ==", "bm9uY2U=", "c2FsdA=="))
		}
	}
	secret := "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"
	for _, step := range []int64{0, 1, 59 / 30, 1111111109 / 30, 1234567890 / 30, 2000000000 / 30, 20000000000 / 30} {
		for _, digits := range []int{6, 8} {
			code, err := hc.TOTP(secret, step, digits)
			if err != nil {
				panic(err)
			}
			fmt.Printf("totp\t%s\t%d\t%d\t%s\n", secret, step, digits, code)
		}
	}
	for _, bad := range []string{"JBSWY3DPEHPK3PXP", "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PX=", "jbswy3dpehpk3pxpjbswy3dpehpk3pxp"} {
		_, err := hc.TOTP(bad, 1, 6)
		fmt.Printf("totp-bad\t%s\t%v\n", bad, err != nil)
	}
}
