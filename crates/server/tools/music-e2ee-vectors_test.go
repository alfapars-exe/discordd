// Writes the vectors for crates/server/src/music/lk/e2ee.rs (the music bot's
// per-frame E2EE) from Go's own code:
//   - golang.org/x/crypto/pbkdf2.Key, lksdk.DeriveKeyFromString;
//   - lksdk.EncryptGCMAudioSample / DecryptGCMAudioSample /
//     DecryptGCMAudioSampleCustomCipher (server-sdk-go v2.19.0 encryption.go);
//   - lksdk.NewFrameEncryptor / NewFrameDecryptor (e2ee/frameencryptor.go);
//   - the server's musicRoomKeyProvider (services/music_bot_e2ee.go) and
//     musicBotService.prepareMusicFrameEncryptor
//     (services/music_bot_connection_setup.go).
//
// musicRoomKeyProvider is unexported, so this file is compiled into the
// services package through an overlay; nothing is added to server/. From
// server/ (Git Bash; the test runs in server/services, so the output path
// is absolute):
//
//	OVERLAY=$(mktemp); printf '{"Replace":{"%s/services/zz_music_e2ee_vectors_test.go":"%s/../crates/server/tools/music-e2ee-vectors_test.go"}}' "$(pwd -W)" "$(pwd -W)" > "$OVERLAY"
//	MUSIC_E2EE_VECTORS="$(pwd -W)/../crates/server/tests/music_e2ee_go_vectors.txt" \
//	  GOFLAGS=-mod=mod GOPROXY=off go test -overlay "$OVERLAY" -run TestMusicE2EEVectors -count=1 ./services/
//
// Every line is tab-separated; byte strings are hex. The encryptions use
// Go's random IVs: the Rust test takes the IV back out of each frame
// (bytes len-14..len-2) and must then produce the same bytes.
//
// Line kinds:
//
//	pbkdf2  <password> <salt> <iterations> <keyLen> <out>
//	derive  <passphrase> <key>                         (the provider's key, = DeriveKeyFromString when not empty)
//	seal    <key> <kid> <plain> <frame> <opened>      (EncryptGCMAudioSample, then DecryptGCMAudioSample(nil trailer))
//	open    <key> <trailer> <sample> <result>         (DecryptGCMAudioSampleCustomCipher; sample "nil" is a nil slice)
//	openkey <key> <trailer> <sample> <result>         (DecryptGCMAudioSample)
//	script  <name> <op> <arg> <result> <reads>        (one step of a scripted scenario)
//	gcmj0   <key> <iv> <j0>                           (a 16-byte IV whose GCM J0 ends in fffffffe/ffffffff: the CTR counter wraps)
//	randfatal <exit code> <first stderr line>         (crypto/rand failing inside EncryptGCMAudioSample, in a child process)
//
// <trailer> is "nil", "empty" or hex. <result> is "ok:<hex>", "nil" (a
// dropped server-injected frame), "err:<text>" or "panic:<text>" (Go
// crashed; the Rust port returns an error instead). Error texts have \n
// written as \\n. <reads> counts MusicRoomKey calls made by that step.
package services

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"testing"

	lksdk "github.com/livekit/server-sdk-go/v2"
	e2eetypes "github.com/livekit/server-sdk-go/v2/e2ee/types"
	"golang.org/x/crypto/pbkdf2"
)

type e2eeVecAnswer struct {
	passphrase string
	epoch      uint32
	err        error
}

// e2eeVecSource answers MusicRoomKey from a one-shot queue first, then from
// a standing answer, and counts the calls.
type e2eeVecSource struct {
	mu       sync.Mutex
	queue    []e2eeVecAnswer
	standing e2eeVecAnswer
	reads    int
}

func (s *e2eeVecSource) MusicRoomKey(string) (string, uint32, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.reads++
	a := s.standing
	if len(s.queue) > 0 {
		a = s.queue[0]
		s.queue = s.queue[1:]
	}
	return a.passphrase, a.epoch, a.err
}

func e2eeVecText(s string) string { return strings.ReplaceAll(s, "\n", `\n`) }

func e2eeVecResult(out []byte, err error) string {
	if err != nil {
		return "err:" + e2eeVecText(err.Error())
	}
	if out == nil {
		return "nil"
	}
	return "ok:" + hex.EncodeToString(out)
}

func e2eeVecCatch(f func() ([]byte, error)) (res string) {
	defer func() {
		if r := recover(); r != nil {
			res = "panic:" + e2eeVecText(fmt.Sprint(r))
		}
	}()
	return e2eeVecResult(f())
}

// e2eeVecSample writes a nil sample as "nil" and an empty one as "".
func e2eeVecSample(b []byte) string {
	if b == nil {
		return "nil"
	}
	return hex.EncodeToString(b)
}

func e2eeVecTrailer(t []byte) string {
	if t == nil {
		return "nil"
	}
	if len(t) == 0 {
		return "empty"
	}
	return hex.EncodeToString(t)
}

// e2eeVecBytes is a fixed, readable byte pattern.
func e2eeVecBytes(n int, seed byte) []byte {
	b := make([]byte, n)
	for i := range b {
		b[i] = seed + byte(i*7)
	}
	return b
}

// e2eeVecFrame lays out an audio frame by hand with any nonce size, using
// Go's GCM: header(1) | Seal(iv, frame[1:], aad=header) | iv | ivLen | kid.
func e2eeVecFrame(key, iv []byte, kid byte, frame []byte) []byte {
	block, err := aes.NewCipher(key)
	if err != nil {
		panic(err)
	}
	g, err := cipher.NewGCMWithNonceSize(block, len(iv))
	if err != nil {
		panic(err)
	}
	ct := g.Seal(nil, iv, frame[1:], frame[:1])
	out := append([]byte{frame[0]}, ct...)
	out = append(out, iv...)
	return append(out, byte(len(iv)), kid)
}

// e2eeVecGF is an element of GF(2^128) in GCM's bit order (hi holds the
// first 8 bytes, big-endian). It is used only to pick IVs; the frames are
// sealed by Go's GCM, and each picked IV is checked against Go's GCM output.
type e2eeVecGF struct{ hi, lo uint64 }

func e2eeVecGFMul(x, y e2eeVecGF) e2eeVecGF {
	var z e2eeVecGF
	v := y
	for i := 0; i < 128; i++ {
		var bit uint64
		if i < 64 {
			bit = x.hi >> (63 - i) & 1
		} else {
			bit = x.lo >> (127 - i) & 1
		}
		if bit == 1 {
			z.hi ^= v.hi
			z.lo ^= v.lo
		}
		lsb := v.lo & 1
		v.lo = v.lo>>1 | v.hi<<63
		v.hi >>= 1
		if lsb == 1 {
			v.hi ^= 0xe1 << 56
		}
	}
	return z
}

func (x e2eeVecGF) bytes() []byte {
	out := make([]byte, 16)
	binary.BigEndian.PutUint64(out[:8], x.hi)
	binary.BigEndian.PutUint64(out[8:], x.lo)
	return out
}

// e2eeVecWrapIV returns the 16-byte IV whose GCM pre-counter block J0 is
// j0. For a 16-byte IV, J0 = GHASH_H(IV) = IV*H^2 + L*H with L the length
// block (0, 128), so IV = (J0 + L*H) * H^-2, and H^-1 = H^(2^128-2).
// It then proves with Go's own GCM (cipher.NewGCMWithNonceSize) that the
// keystream follows that J0 with a 32-bit counter: block i is
// AES(J0[:12] || uint32(low word + 1 + i)), and the low word wraps inside
// the sealed message.
func e2eeVecWrapIV(t *testing.T, key []byte, j0 e2eeVecGF) []byte {
	block, err := aes.NewCipher(key)
	if err != nil {
		t.Fatal(err)
	}
	hb := make([]byte, 16)
	block.Encrypt(hb, hb)
	h := e2eeVecGF{binary.BigEndian.Uint64(hb[:8]), binary.BigEndian.Uint64(hb[8:])}
	one := e2eeVecGF{hi: 1 << 63}
	inv, sq := one, h
	for i := 1; i < 128; i++ {
		sq = e2eeVecGFMul(sq, sq)
		inv = e2eeVecGFMul(inv, sq)
	}
	if e2eeVecGFMul(inv, h) != one {
		t.Fatal("H^-1 is wrong")
	}
	lh := e2eeVecGFMul(e2eeVecGF{lo: 128}, h)
	iv := e2eeVecGFMul(e2eeVecGFMul(e2eeVecGF{j0.hi ^ lh.hi, j0.lo ^ lh.lo}, inv), inv).bytes()

	g, err := cipher.NewGCMWithNonceSize(block, len(iv))
	if err != nil {
		t.Fatal(err)
	}
	const blocks = 5
	stream := g.Seal(nil, iv, make([]byte, 16*blocks), nil)[:16*blocks]
	wrapped := false
	j0b := j0.bytes()
	low := binary.BigEndian.Uint32(j0b[12:])
	for i := 0; i < blocks; i++ {
		ctr := append([]byte(nil), j0b...)
		n := low + 1 + uint32(i)
		if n < low {
			wrapped = true
		}
		binary.BigEndian.PutUint32(ctr[12:], n)
		want := make([]byte, 16)
		block.Encrypt(want, ctr)
		if !bytes.Equal(stream[16*i:16*i+16], want) {
			t.Fatalf("Go's GCM keystream block %d does not follow J0 %x with a 32-bit counter", i, j0b)
		}
	}
	if !wrapped {
		t.Fatalf("J0 %x does not wrap within %d blocks", j0b, blocks)
	}
	return iv
}

type e2eeVecFailReader struct{}

func (e2eeVecFailReader) Read([]byte) (int, error) {
	return 0, errors.New("injected entropy failure")
}

// TestMusicE2EERandFatalChild runs only as TestMusicE2EEVectors' child: it
// makes crypto/rand fail and calls EncryptGCMAudioSample, which then ends
// the process (crypto/rand.Read calls runtime fatal).
func TestMusicE2EERandFatalChild(t *testing.T) {
	if os.Getenv("MUSIC_E2EE_RAND_FATAL_CHILD") != "1" {
		t.Skip("child of TestMusicE2EEVectors")
	}
	rand.Reader = e2eeVecFailReader{}
	out, err := lksdk.EncryptGCMAudioSample([]byte{0xf8, 1, 2}, make([]byte, 16), 0)
	t.Fatalf("EncryptGCMAudioSample returned %x, %v", out, err)
}

func TestMusicE2EEVectors(t *testing.T) {
	path := os.Getenv("MUSIC_E2EE_VECTORS")
	if path == "" {
		t.Skip("MUSIC_E2EE_VECTORS not set")
	}
	var b strings.Builder
	line := func(fields ...string) { b.WriteString(strings.Join(fields, "\t") + "\n") }

	// PBKDF2-HMAC-SHA256 itself, including more than one output block.
	for _, c := range []struct {
		pass, salt string
		iter, n    int
	}{
		{"password", "salt", 1, 32},
		{"password", "salt", 2, 32},
		{"password", "salt", 4096, 20},
		{"passwordPASSWORDpassword", "saltSALTsaltSALTsaltSALTsaltSALTsalt", 4096, 40},
		{"", "LKFrameEncryptionKey", 3, 16},
		{"k", "", 5, 70},
		{"hichat-cross-sdk-v1", e2eetypes.SDKSalt, e2eetypes.PBKDFIterations, e2eetypes.KeySizeBytes},
	} {
		out := pbkdf2.Key([]byte(c.pass), []byte(c.salt), c.iter, c.n, sha256.New)
		line("pbkdf2", hex.EncodeToString([]byte(c.pass)), hex.EncodeToString([]byte(c.salt)), strconv.Itoa(c.iter), strconv.Itoa(c.n), hex.EncodeToString(out))
	}

	// The room key: the provider's GetKey at epoch 0, which is what the bot
	// and every client derive from the voice passphrase.
	passphrases := []string{
		"hichat-cross-sdk-v1",
		"",
		"Q2hhbmdlZC1yb29tLWtleS0wMDAwMDAwMDAwMDAwMDA", // 43 chars, the voice passphrase's shape
		"şifre ✓ 🔑 ünïcödé",
		strings.Repeat("long-passphrase-", 9), // longer than the SHA-256 block
	}
	keys := map[string][]byte{}
	for _, p := range passphrases {
		src := &e2eeVecSource{standing: e2eeVecAnswer{passphrase: p}}
		kp := &musicRoomKeyProvider{source: src, roomName: "srv:voice"}
		key, err := kp.GetKey(kp.CurrentKeyIndex())
		if err != nil {
			t.Fatal(err)
		}
		if p != "" {
			sdk, err := lksdk.DeriveKeyFromString(p)
			if err != nil || hex.EncodeToString(sdk) != hex.EncodeToString(key) {
				t.Fatalf("provider key differs from DeriveKeyFromString for %q", p)
			}
		}
		keys[p] = key
		line("derive", hex.EncodeToString([]byte(p)), hex.EncodeToString(key))
	}

	// EncryptGCMAudioSample over Opus-shaped frames, and back.
	key := keys["hichat-cross-sdk-v1"]
	multi := append([]byte{0xfb, 0x83, 40, 60}, e2eeVecBytes(150, 0x11)...) // code 3, VBR, 3 frames
	frames := [][]byte{
		{0xf8},                   // TOC only: nothing after the TOC
		{0xf8, 0xff},             // 1 byte after the TOC
		{0xf8, 0xff, 0xfe},       // the Go setup test's frame
		e2eeVecBytes(160, 0x78),  // a typical 128 kbit/s 20 ms frame
		e2eeVecBytes(1170, 0xfc), // encrypts to 1200
		e2eeVecBytes(1200, 0x7c), // 1200 bytes of Opus
		multi,                    // a multi-frame packet
		append([]byte{0x00}, make([]byte, 31)...),
	}
	for _, kid := range []uint8{0, 1, 7, 255} {
		for _, f := range frames {
			out, err := lksdk.EncryptGCMAudioSample(f, key, kid)
			if err != nil {
				t.Fatal(err)
			}
			opened, err := lksdk.DecryptGCMAudioSample(out, key, nil)
			line("seal", hex.EncodeToString(key), strconv.Itoa(int(kid)), hex.EncodeToString(f), hex.EncodeToString(out), e2eeVecResult(opened, err))
		}
	}
	// Another key, so a wrong key cannot pass.
	key2 := keys[passphrases[2]]
	for _, f := range frames[:4] {
		out, err := lksdk.EncryptGCMAudioSample(f, key2, 9)
		if err != nil {
			t.Fatal(err)
		}
		opened, err := lksdk.DecryptGCMAudioSample(out, key2, nil)
		line("seal", hex.EncodeToString(key2), "9", hex.EncodeToString(f), hex.EncodeToString(out), e2eeVecResult(opened, err))
	}

	// The decrypt function on everything a listener can be handed.
	block, _ := aes.NewCipher(key)
	sif := []byte{0x4c, 0x4b, 0x53, 0x49, 0x46, 0x00, 0x01, 0x02}
	good, _ := lksdk.EncryptGCMAudioSample(frames[3], key, 4)
	tagBad := append([]byte(nil), good...)
	tagBad[len(tagBad)-15] ^= 1
	headBad := append([]byte(nil), good...)
	headBad[0] ^= 0x80
	ivBad := append([]byte(nil), good...)
	ivBad[len(ivBad)-3] ^= 1
	kidOther := append([]byte(nil), good...)
	kidOther[len(kidOther)-1] = 200 // the kid is not authenticated
	// The any-length-nonce path across the 32-bit counter wrap: J0's low
	// word is fffffffe (the second block's counter wraps) and ffffffff (the
	// first block's counter wraps). The 32 bits above are all ones too, so a
	// wider increment would carry into them.
	var wrapFrames [][]byte
	for _, j0 := range []e2eeVecGF{
		{hi: 0x0123456789abcdef, lo: 0xfffffffffffffffe},
		{hi: 0xfedcba9876543210, lo: 0xffffffffffffffff},
	} {
		iv := e2eeVecWrapIV(t, key, j0)
		line("gcmj0", hex.EncodeToString(key), hex.EncodeToString(iv), hex.EncodeToString(j0.bytes()))
		wrapFrames = append(wrapFrames, e2eeVecFrame(key, iv, 3, e2eeVecBytes(81, 0x41)))
	}
	opens := [][]byte{
		nil,
		{},
		{0x01},
		{0x01, 0x00},                         // iv length 0, nothing else: Go crashes
		{0x01, 0x02, 0x00, 0x05},             // iv length 0 with a body
		{0x01, 0x0c, 0x05},                   // iv length 12, too short
		append(make([]byte, 12), 0x0c, 0x05), // exactly iv+trailer: no header room (Go crashes)
		append(make([]byte, 13), 0x0c, 0x05), // header, iv, trailer, no tag
		append(make([]byte, 20), 0x0c, 0x05), // ciphertext shorter than a tag
		good, tagBad, headBad, ivBad, kidOther,
		append(append([]byte(nil), good...), sif...), // trailing junk after a real frame
		sif,
		append([]byte{0xf8, 0x01, 0x02}, sif...),
		sif[2:],
		e2eeVecFrame(key, e2eeVecBytes(8, 0x31), 3, frames[3]),
		e2eeVecFrame(key, e2eeVecBytes(16, 0x32), 3, frames[3]),
		e2eeVecFrame(key, e2eeVecBytes(1, 0x33), 3, frames[2]),
		e2eeVecFrame(key, e2eeVecBytes(13, 0x34), 3, frames[0]),
		e2eeVecFrame(key, e2eeVecBytes(255, 0x35), 3, frames[6]),
		e2eeVecFrame(key, e2eeVecBytes(12, 0x36), 3, frames[5]),
		wrapFrames[0], wrapFrames[1],
	}
	for _, tr := range [][]byte{nil, {}, sif} {
		for _, s := range opens {
			s := s
			line("open", hex.EncodeToString(key), e2eeVecTrailer(tr), e2eeVecSample(s),
				e2eeVecCatch(func() ([]byte, error) { return lksdk.DecryptGCMAudioSampleCustomCipher(s, tr, block) }))
		}
	}
	for _, tr := range [][]byte{nil, sif} {
		for _, s := range [][]byte{good, tagBad, sif, nil} {
			s := s
			line("openkey", hex.EncodeToString(key), e2eeVecTrailer(tr), e2eeVecSample(s),
				e2eeVecCatch(func() ([]byte, error) { return lksdk.DecryptGCMAudioSample(s, key, tr) }))
		}
	}

	// Scripted scenarios over the provider, the SDK's encryptor and
	// decryptor, and the server's prepare step.
	scripts := []struct {
		name  string
		steps [][2]string
	}{
		{"index-rule", [][2]string{
			{"set", "a:0"}, {"cur", ""}, {"cur", ""}, {"get", "0"},
			{"set", "b:0"}, {"cur", ""}, {"cur", ""}, {"get", "256"}, {"get", "0"}, {"get", "1"},
			{"set", "c:0"}, {"cur", ""}, {"get", "0"},
			{"set", "d:1"}, {"cur", ""}, {"get", "1"}, {"get", "0"}, {"get", "257"},
			{"set", "e:256"}, {"cur", ""}, {"get", "256"}, {"get", "0"}, {"get", "1"},
			{"set", "f:512"}, {"cur", ""}, {"get", "512"}, {"get", "0"}, {"get", "256"},
			{"set", "g:0"}, {"cur", ""}, {"get", "0"},
			{"set", "h:0"}, {"cur", ""}, {"get", "256"}, {"get", "0"},
			{"seterr", "key source unavailable"}, {"cur", ""}, {"get", "256"},
			{"set", "h:0"}, {"cur", ""}, {"get", "256"},
		}},
		{"error-before-init", [][2]string{
			{"seterr", "context canceled"}, {"cur", ""}, {"get", "0"},
			{"set", "a:5"}, {"cur", ""}, {"get", "5"},
		}},
		{"cache-token", [][2]string{
			// GetKey's first branch: the index the provider last handed out
			// is accepted even when it is neither current nor current%256.
			{"set", "a:300"}, {"cur", ""}, {"set", "a:301"}, {"get", "300"}, {"get", "44"}, {"get", "45"},
			{"set", "a:300"}, {"get", "300"}, {"get", "44"},
		}},
		{"prepare-ok", [][2]string{
			{"set", "fixture-shared-room-key:3"}, {"prepare", ""},
			{"enc", "f8fffe"}, {"enc", "f8"}, {"enc", ""}, {"enc-empty", ""}, {"enc", "f8fffe"},
		}},
		{"prepare-source-error", [][2]string{
			{"seterr", "key unavailable"}, {"prepare", ""},
		}},
		{"prepare-race-first-get", [][2]string{
			{"set", "a:1"}, {"once", "a:1"}, {"once", "b:2"}, {"prepare", ""},
		}},
		{"prepare-race-initial-key", [][2]string{
			// prepare's own read pair passes; the encryptor's GetKey sees a
			// rotation that happened after its CurrentKeyIndex.
			{"set", "a:1"}, {"once", "a:1"}, {"once", "a:1"}, {"once", "a:1"}, {"once", "b:2"}, {"prepare", ""},
		}},
		{"prepare-initial-key-error", [][2]string{
			{"set", "a:1"}, {"once", "a:1"}, {"once", "a:1"}, {"once", "a:1"}, {"onceerr", "boom"}, {"prepare", ""},
		}},
		{"prepare-no-source", [][2]string{{"prepare-nil", ""}}},
		{"encrypt-rotation", [][2]string{
			{"set", "first-secret:0"}, {"newenc", ""}, {"enc", "f8aabb"},
			{"set", "rotated-secret:1"}, {"enc", "f8aabb"}, {"enc", "f8aabbcc"},
			// The stale race: the index read sees epoch 2, GetKey sees 3.
			{"once", "second:2"}, {"once", "third:3"}, {"enc", "f8aabb"},
			{"enc", "f8aabb"},
			// A failing source keeps the cached key and index.
			{"seterr", "key source unavailable"}, {"enc", "f8aabb"},
			// A rotation whose GetKey fails, then succeeds on the next frame.
			{"set", "fourth:4"}, {"once", "fourth:4"}, {"onceerr", "key source unavailable"}, {"enc", "f8"}, {"enc", "f8"},
			// Same epoch, new passphrase: index +256, kid unchanged.
			{"set", "fifth:4"}, {"enc", "f8"}, {"enc", "f8"},
			// The voice service deleted the room and made a fresh epoch 0.
			{"set", "recreated:0"}, {"enc", "f8"},
			{"set", "recreated-again:0"}, {"enc", "f8"}, {"cur", ""},
		}},
		{"encrypt-kids", [][2]string{
			{"set", "k:0"}, {"newenc", ""}, {"enc", "f801"},
			{"set", "k:7"}, {"enc", "f801"},
			{"set", "k:255"}, {"enc", "f801"},
			{"set", "k:256"}, {"enc", "f801"},
			{"set", "k:300"}, {"enc", "f801"},
			{"set", "k2:300"}, {"enc", "f801"},
		}},
		{"newenc-error", [][2]string{
			{"set", "a:0"}, {"cur", ""}, {"once", "b:3"}, {"once", "b:4"}, {"newenc", ""},
		}},
		{"decrypt", [][2]string{
			{"set", "room:0"}, {"newenc", ""}, {"newdec", "nil"},
			{"encdec", "f8a1a2a3"},
			{"dec", ""}, {"dec", "01"}, {"dec", "0100"},
			{"set", "room2:1"}, {"encdec", "f8b1"},
			// A frame under kid 0 now asks GetKey(0) while current is 1.
			{"dec", "f8" + strings.Repeat("00", 16) + strings.Repeat("11", 12) + "0c00"},
			{"set", "room3:257"}, {"encdec", "f8c1"},
			// Same slot, new key: the cached block must be rebuilt.
			{"set", "room4:257"}, {"encdec", "f8d1"},
			{"seterr", "key source unavailable"}, {"dec", "f80c01"},
		}},
		{"decrypt-sif", [][2]string{
			{"set", "room:0"}, {"newenc", ""}, {"newdec", hex.EncodeToString(sif)},
			{"encdec", "f8a1a2a3"},
			{"dec", hex.EncodeToString(sif)},
			{"dec", "f8" + hex.EncodeToString(sif)},
			{"dec", hex.EncodeToString(sif[7:])},
			{"dec", "f8"},
		}},
		{"decrypt-empty-sif", [][2]string{
			// Room.SifTrailer() returns a non-nil copy even when the join gave none.
			{"set", "room:0"}, {"newenc", ""}, {"newdec", "empty"},
			{"encdec", "f8a1a2a3"},
			{"dec", "0102"},
			{"dec", "01"},
		}},
	}
	for _, sc := range scripts {
		src := &e2eeVecSource{}
		kp := &musicRoomKeyProvider{source: src, roomName: "srv:voice"}
		var enc e2eetypes.FrameEncryptor
		var dec e2eetypes.FrameDecryptor
		for _, st := range sc.steps {
			op, arg := st[0], st[1]
			answer := func() e2eeVecAnswer {
				i := strings.LastIndexByte(arg, ':')
				n, err := strconv.ParseUint(arg[i+1:], 10, 32)
				if err != nil {
					t.Fatal(err)
				}
				return e2eeVecAnswer{passphrase: arg[:i], epoch: uint32(n)}
			}
			src.mu.Lock()
			src.reads = 0
			src.mu.Unlock()
			res := ""
			shown := arg
			switch op {
			case "set":
				src.mu.Lock()
				src.standing = answer()
				src.mu.Unlock()
			case "seterr":
				src.mu.Lock()
				src.standing = e2eeVecAnswer{err: errors.New(arg)}
				src.mu.Unlock()
			case "once":
				src.mu.Lock()
				src.queue = append(src.queue, answer())
				src.mu.Unlock()
			case "onceerr":
				src.mu.Lock()
				src.queue = append(src.queue, e2eeVecAnswer{err: errors.New(arg)})
				src.mu.Unlock()
			case "cur":
				res = strconv.FormatUint(uint64(kp.CurrentKeyIndex()), 10)
			case "get":
				n, _ := strconv.ParseUint(arg, 10, 32)
				res = e2eeVecResult(kp.GetKey(uint32(n)))
			case "prepare", "prepare-nil":
				s := &musicBotService{}
				if op == "prepare" {
					s.roomKeys = src
				}
				e, err := s.prepareMusicFrameEncryptor("srv:voice")
				if err != nil {
					res = "err:" + e2eeVecText(err.Error())
				} else {
					enc, res = e, "ok"
				}
			case "newenc":
				e, err := lksdk.NewFrameEncryptor(kp, lksdk.CodecOpus)
				if err != nil {
					res = "err:" + e2eeVecText(err.Error())
				} else {
					enc, res = e, "ok"
				}
			case "enc", "enc-empty":
				// "enc" with no argument passes nil (Go returns nil);
				// "enc-empty" passes a non-nil empty slice (Go crashes).
				in, _ := hex.DecodeString(arg)
				if op == "enc" && arg == "" {
					in = nil
				}
				res = e2eeVecCatch(func() ([]byte, error) { return enc.EncryptFrame(in) })
			case "newdec":
				var tr []byte
				switch arg {
				case "nil":
				case "empty":
					tr = []byte{}
				default:
					tr, _ = hex.DecodeString(arg)
				}
				d, err := lksdk.NewFrameDecryptor(kp, lksdk.CodecOpus, tr)
				if err != nil {
					t.Fatal(err)
				}
				dec, res = d, "ok"
			case "encdec":
				// Encrypt with the encryptor, then hand that frame to the
				// decryptor: two results joined by '|'.
				in, _ := hex.DecodeString(arg)
				out, err := enc.EncryptFrame(in)
				r1 := e2eeVecResult(out, err)
				src.mu.Lock()
				r1 += "|" + strconv.Itoa(src.reads)
				src.reads = 0
				src.mu.Unlock()
				res = r1 + "|" + e2eeVecCatch(func() ([]byte, error) { return dec.DecryptFrame(out) })
			case "dec":
				in, _ := hex.DecodeString(arg)
				res = e2eeVecCatch(func() ([]byte, error) { return dec.DecryptFrame(in) })
			default:
				t.Fatalf("unknown op %s", op)
			}
			src.mu.Lock()
			reads := src.reads
			src.mu.Unlock()
			if shown == "" {
				shown = "-"
			}
			line("script", sc.name, op, shown, res, strconv.Itoa(reads))
		}
	}
	// crypto/rand failing: Go 1.27's crypto/rand.Read never returns an
	// error; it ends the process through runtime fatal.
	cmd := exec.Command(os.Args[0], "-test.run=^TestMusicE2EERandFatalChild$", "-test.count=1")
	cmd.Env = append(os.Environ(), "MUSIC_E2EE_RAND_FATAL_CHILD=1", "MUSIC_E2EE_VECTORS=")
	var stderr bytes.Buffer
	cmd.Stdout = io.Discard
	cmd.Stderr = &stderr
	_ = cmd.Run()
	first, _, _ := strings.Cut(stderr.String(), "\n")
	first = strings.TrimSuffix(first, "\r")
	if !strings.HasPrefix(first, "fatal error: ") {
		t.Fatalf("child did not end in runtime fatal: %q", stderr.String())
	}
	line("randfatal", strconv.Itoa(cmd.ProcessState.ExitCode()), first)

	if err := os.WriteFile(path, []byte(b.String()), 0o644); err != nil {
		t.Fatal(err)
	}
}
