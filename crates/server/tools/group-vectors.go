//go:build ignore

// Writes vectors for crates/server/src/groups/mod.rs.
//
//	go run ../crates/server/tools/group-vectors.go emoji > ../crates/server/tests/group_emoji_go_vectors.txt
//	go run ../crates/server/tools/group-vectors.go hash > ../crates/server/tests/group_hash_go_vectors.txt
//
// emoji: models.ParseReactionEmoji's verdict per input.
// hash: groupSendRequestHash (handlers/group_dm_send_operation.go) of a JSON
// send without files: SHA-256 of json.Marshal({Request, Files: []}).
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

func main() {
	if len(os.Args) > 1 && os.Args[1] == "hash" {
		type fingerprint struct {
			Filename    string
			Size        int64
			ContentType string
			Digest      string
		}
		bodies := []string{
			`{"ciphertext":"c","sender_device_id":"d","key_epoch":1}`,
			`{"client_request_id":"abcdefghijklmnop","ciphertext":"c","sender_device_id":"d","key_epoch":2}`,
			`{"client_request_id":"abcdefghijklmnop","content":"x<y>&z","ciphertext":"<c>","sender_device_id":"d","e2ee_metadata":"{\"a\":1}","key_epoch":3,"reply_to_id":"r"}`,
			`{"client_request_id":"A_b-0123456789abcdef","ciphertext":"\u2028é漢\t\n\"\\","sender_device_id":"\u0001","e2ee_metadata":null,"key_epoch":9007199254740993,"reply_to_id":null}`,
			`{"client_request_id":"abcdefghijklmnop","content":"","ciphertext":"","sender_device_id":"","key_epoch":0}`,
			`{"ciphertext":"c","sender_device_id":"d","e2ee_metadata":"","key_epoch":-5,"reply_to_id":""}`,
			"{\"ciphertext\":\"\xff\xfe\",\"sender_device_id\":\"d\",\"key_epoch\":1}",
		}
		for _, body := range bodies {
			var req models.CreateGroupDMMessageRequest
			if err := json.Unmarshal([]byte(body), &req); err != nil {
				panic(err)
			}
			encoded, _ := json.Marshal(struct {
				Request *models.CreateGroupDMMessageRequest
				Files   []fingerprint
			}{&req, make([]fingerprint, 0)})
			digest := sha256.Sum256(encoded)
			fmt.Printf("%s\t%s\n", hex.EncodeToString([]byte(body)), hex.EncodeToString(digest[:]))
		}
		return
	}
	inputs := []string{
		"", " ", "\t\n", "👍", " 👍 ", "a", "<:0123456789abcdef>", "<a:0123456789abcdef>", " <:0123456789abcdef> ",
		"<:0123456789ABCDEF>", "<:0123456789abcde>", "<:0123456789abcdef0>", "<b:0123456789abcdef>", "<:0123456789abcdef",
		"<", "<3", "x<", strings.Repeat("a", 32), strings.Repeat("a", 33), strings.Repeat("é", 32), strings.Repeat("é", 33),
		"a\u0007", "a\u007f", "a\u0085", "a\u200e", "a\u200f", "a\u061c", "a\u202a", "a\u202e", "a\u2066", "a\u2069",
		"a\u200d", "a\ufe0f", "a\u200b", "a\u2028", "👨\u200d👩\u200d👧", "\u00a0x\u00a0", "\u3000x", "x\u0085",
		"<a:0123456789abcdef>\n", "<:0123456789abcdef>\x00",
	}
	for _, s := range inputs {
		custom, _, _, err := models.ParseReactionEmoji(s)
		verdict := "unicode"
		if err != nil {
			verdict = err.Error()
		} else if custom {
			verdict = "custom"
		}
		fmt.Printf("%s\t%s\n", hex.EncodeToString([]byte(s)), verdict)
	}
}
