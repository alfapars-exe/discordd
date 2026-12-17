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
