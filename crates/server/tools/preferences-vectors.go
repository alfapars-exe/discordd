//go:build ignore

// Prints Go's answers for the preferences vectors that
// crates/server/src/users/prefs.rs checks (tests/preferences_go_vectors.txt).
// Run from server/:
//   go run ../crates/server/tools/preferences-vectors.go > ../crates/server/tests/preferences_go_vectors.txt
//
// decodePreferenceObject, mergePreferenceObject (repository), updatesProfileAudience,
// profileAudienceFromPreferences and validPreferenceData (services) are
// unexported, so they are copied here verbatim; the rest is called directly.
package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/argeinfina/hichat/models"
)

func decodePreferenceObject(raw []byte) (map[string]any, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var value any
	if err := decoder.Decode(&value); err != nil {
		return nil, err
	}
	object, ok := value.(map[string]any)
	if !ok {
		return nil, fmt.Errorf("preferences must be a JSON object")
	}
	return object, nil
}

func mergePreferenceObject(dst, patch map[string]any) {
	for key, value := range patch {
		if value == nil {
			delete(dst, key)
			continue
		}
		if object, ok := value.(map[string]any); ok {
			current, ok := dst[key].(map[string]any)
			if !ok {
				current = map[string]any{}
			}
			mergePreferenceObject(current, object)
			dst[key] = current
		} else {
			dst[key] = value
		}
	}
}

func updatesProfileAudience(patch json.RawMessage) bool {
	var root map[string]json.RawMessage
	if json.Unmarshal(patch, &root) != nil {
		return false
	}
	var privacy map[string]json.RawMessage
	if json.Unmarshal(root["privacy"], &privacy) != nil {
		return false
	}
	_, ok := privacy["profileAudience"]
	return ok
}

func validPreferenceData(data json.RawMessage) bool {
	if len(data) == 0 {
		return true
	}
	var value map[string]json.RawMessage
	return json.Unmarshal(data, &value) == nil && value != nil
}

func profileAudienceFromPreferences(prefs *models.UserPreferences) (string, error) {
	if prefs == nil || !validPreferenceData(prefs.Data) {
		return "", errors.New("profile audience: invalid target preferences")
	}
	audience := "all_servers"
	var data struct {
		Privacy struct {
			ProfileAudience string `json:"profileAudience"`
		} `json:"privacy"`
	}
	if len(prefs.Data) > 0 {
		if err := json.Unmarshal(prefs.Data, &data); err != nil {
			return "", err
		}
		if data.Privacy.ProfileAudience != "" {
			audience = data.Privacy.ProfileAudience
		}
	}
	switch audience {
	case "all_servers", "small_servers", "friends_only":
		return audience, nil
	default:
		return "", errors.New("profile audience: unknown target audience")
	}
}

func emit(op, input, out string) {
	fmt.Printf("%s\t%s\t%s\n", op, hex.EncodeToString([]byte(input)), out)
}

func gifDoc(url string) string {
	u, _ := json.Marshal(url)
	return `{"gif_favorites":[{"id":"a","title":"t","url":` + string(u) + `,"preview_url":"https://static.klipy.com/p","width":1,"height":2}]}`
}

func main() {
	validates := []string{
		``, `null`, `[]`, `5`, `{}`, `{"theme":"dark"}`, `{"theme":5}`, `{"THEME":"x"}`, `{"nope":1}`,
		`{"theme":null}`, `{"theme":"` + strings.Repeat("é", 128) + `"}`, `{"theme":"` + strings.Repeat("é", 129) + `"}`,
		`{"theme":"a","theme":5}`, `{"theme":5,"theme":"a"}`,
		`{"appearance":{"blurStrength":8}}`, `{"appearance":{"blurStrength":7.99}}`, `{"appearance":{"blurStrength":40.0}}`,
		`{"appearance":{"blurStrength":1e400}}`, `{"appearance":{"blurStrength":8,"blurStrength":true}}`,
		`{"appearance":{"blurStrength":true,"blurStrength":8}}`, `{"appearance":{"bogus":1}}`, `{"appearance":null}`,
		`{"appearance":[]}`, `{"accessibility":{"ttsRate":0.5}}`, `{"accessibility":{"ttsRate":0.49}}`,
		`{"accessibility":{"notificationDuration":10}}`, `{"accessibility":{"notificationDuration":10.0}}`,
		`{"accessibility":{"notificationDuration":11}}`, `{"accessibility":{"notificationDuration":1e1}}`,
		`{"voice_settings":{"screenShareFps":-1}}`, `{"voice_settings":{"screenShareFps":-0}}`,
		`{"voice_settings":{"userVolumes":{"u1":200,"u2":0}}}`, `{"voice_settings":{"userVolumes":{"u1":201}}}`,
		`{"voice_settings":{"userVolumes":{"":1}}}`, `{"voice_settings":{"userVolumes":{"__proto__":1}}}`,
		`{"voice_settings":{"userVolumes":{"` + strings.Repeat("k", 256) + `":1}}}`,
		`{"voice_settings":{"userVolumes":{"` + strings.Repeat("k", 257) + `":1}}}`,
		`{"voice_settings":{"userVolumes":{"` + strings.Repeat("é", 129) + `":1}}}`,
		`{"voice_settings":{"noiseReductionEngine":"krisp"}}`, `{"voice_settings":{"noiseReductionEngine":"KRISP"}}`,
		`{"privacy":{"profileAudience":"friends_only"}}`, `{"privacy":{"profileAudience":"x"}}`,
		`{"privacy":{"friendRequests":{"everyone":true,"mutual":false}}}`, `{"privacy":{"spamRestoredMessages":{"m":"` + strings.Repeat("x", 64) + `"}}}`,
		`{"privacy":{"spamRestoredMessages":{"m":"` + strings.Repeat("x", 65) + `"}}}`,
		`{"privacy":{"sensitiveMedia":{"friendDMs":"blur","channels":"block"}}}`,
		`{"privacy":{"serverDMOverrides":{"s1":true,"s2":false}}}`, `{"privacy":{"serverDMOverrides":{"s1":null}}}`,
		`{"privacy":{"serverDMOverrides":{"s1":null,"s2":"yes"}}}`, `{"privacy":{"serverDMOverrides":{"":null}}}`,
		`{"privacy":{"serverDMOverrides":null}}`, `{"privacy":{"serverDMDefault":null}}`,
		`{"privacy":{"ignoredUsers":{"u1":null}}}`, `{"privacy":{"gameActivityServerOverrides":{"s1":null}}}`,
		`{"gif_favorites":[]}`, `{"gif_favorites":null}`, `{"gif_favorites":[{}]}`,
		`{"theme":"a"} `, `{"theme":"a"}x`, `{"theme":"\ud800"}`, "{\"theme\":\"\xff\"}",
		`{"sidebar_sections":{"a":true,"b":false}}`, `{"sidebar_expanded":1}`,
		gifDoc("https://static.klipy.com/x.gif"),
	}
	for _, v := range validates {
		err := (&models.UpdatePreferencesRequest{Data: json.RawMessage(v)}).Validate()
		emit("validate", v, fmt.Sprint(err == nil))
	}
	// A whole gif list at the limit and past it.
	item := `{"id":"a","title":"t","url":"https://static.klipy.com/x","preview_url":"https://static.klipy.com/p","width":1,"height":2}`
	for _, n := range []int{50, 51} {
		v := `{"gif_favorites":[` + strings.TrimSuffix(strings.Repeat(item+",", n), ",") + `]}`
		emit("validate", v, fmt.Sprint((&models.UpdatePreferencesRequest{Data: json.RawMessage(v)}).Validate() == nil))
	}
	for _, v := range []string{
		`{"gif_favorites":[{"id":"","title":"t","url":"https://static.klipy.com/x","preview_url":"https://static.klipy.com/p","width":1,"height":2}]}`,
		`{"gif_favorites":[{"id":"a","url":"https://static.klipy.com/x","preview_url":"https://static.klipy.com/p","width":1,"height":2}]}`,
		`{"gif_favorites":[{"id":"a","title":"t","url":"https://static.klipy.com/x","preview_url":"https://static.klipy.com/p","width":1,"height":2,"x":1}]}`,
		`{"gif_favorites":[{"id":"a","title":"t","url":"https://static.klipy.com/x","preview_url":"https://static.klipy.com/p","width":16385,"height":2}]}`,
	} {
		emit("validate", v, fmt.Sprint((&models.UpdatePreferencesRequest{Data: json.RawMessage(v)}).Validate() == nil))
	}

	for _, u := range []string{
		"https://static.klipy.com/x.gif", "http://static.klipy.com/x", "HTTPS://STATIC.KLIPY.COM/x", "ftp://static.klipy.com/x",
		"https://static.klipy.com/", "https://static.klipy.com", "https://static.klipy.com:443/x", "https://user@static.klipy.com/x",
		"https://static.klipy.com/%41", "https://static.klipy.com/%4", "https://static.klipy.com/%zz", "https://static.klipy.com/x?%zz",
		"https://static.klipy.com/x#%zz", "https://static.klipy.com/x#ok", "https://static.klipy.com/a b", "https://static.klipy.com/a\x7f",
		"https:static.klipy.com/x", "//static.klipy.com/x", "https://static.klipy.com.evil/x", "https://evil.com/static.klipy.com/x",
		"https://static.klipy.com/?q", "https://static.klipy.com/%2F", "1https://static.klipy.com/x", "ht-tp://static.klipy.com/x",
		"https://static.klipy.com/x/%E2%82%AC", "https://static.klipy.com/é", "https://static.klipy.com:/x", "https://[::1]/x",
	} {
		emit("gif", u, fmt.Sprint((&models.UpdatePreferencesRequest{Data: json.RawMessage(gifDoc(u))}).Validate() == nil))
	}

	filters := []string{
		``, `null`, `[]`, `"x"`, `{}`, `{"b":1,"a":2}`, `{"a":1,"a":2}`, `{"a":{"z":1,"y":2,"z":3}}`,
		`{"a" : [ 1 , 2 ] , "b" : { "c" : "d" } }`, `{"t":"<>&\u2028\u2029"}`, "{\"t\":\"\u2028<\"}", `{"t":"\u00e9\/x"}`,
		`{"n":1.50,"m":1E1,"o":-0}`, `{"voice_settings":{"inputDevice":"x","outputDevice":"y","cameraDevice":"z","muteHotkeyGlobal":true,"b":1,"a":2}}`,
		`{"voice_settings":{"noiseReductionEngine":"krisp"}}`, `{"voice_settings":{"noiseReductionEngine":"dpdfnet"}}`,
		`{"voice_settings":{"noiseReductionEngine":"kr\u0069sp"}}`, `{"voice_settings":{"noiseReductionEngine":5}}`,
		`{"voice_settings":{"noiseReductionEngine":null}}`, `{"voice_settings":null}`, `{"voice_settings":[1]}`, `{"voice_settings":"x"}`,
		`{"voice_settings":{"x":{"b":1,"a":2}}}`, `{"x":1} `, `{"x":1}x`, `{"\u00e9":1,"e":2,"E":3}`, `{"<k>":"v"}`,
		`{"x":{"y":[{"b":1,"a":"<"}]}}`, `{"voice_settings":{"inputDevice":1,"inputDevice":2}}`,
	}
	for _, v := range filters {
		out, err := models.FilterDeviceLocalPreferences(json.RawMessage(v))
		s := string(out)
		if err != nil {
			s = "ERR"
		}
		emit("filter", v, s)
	}

	audiences := []string{
		``, `{}`, `null`, `[]`, `{"privacy":{"profileAudience":"friends_only"}}`, `{"privacy":{"profileAudience":""}}`,
		`{"privacy":{"profileAudience":"x"}}`, `{"privacy":{"profileAudience":5}}`, `{"privacy":5}`, `{"privacy":null}`,
		`{"PRIVACY":{"PROFILEAUDIENCE":"small_servers"}}`, `{"privacy":{"profileAudience":"small_servers"},"privacy":{"x":1}}`,
		`{"privacy":{"profileAudience":"small_servers"},"privacy":{"profileAudience":null}}`,
		`{"privacy":{"profileAudience":5,"profileAudience":"friends_only"}}`, `{"x":[1,2]}`,
	}
	for _, v := range audiences {
		a, err := profileAudienceFromPreferences(&models.UserPreferences{Data: json.RawMessage(v)})
		if err != nil {
			a = "ERR"
		}
		emit("audience", v, a)
	}

	for _, v := range []string{
		`{}`, `{"privacy":{"profileAudience":"x"}}`, `{"privacy":{"x":1}}`, `{"privacy":null}`, `{"privacy":5}`,
		`{"PRIVACY":{"profileAudience":"x"}}`, `{"privacy":{"ProfileAudience":"x"}}`, `{"privacy":{"profileAudience":null}}`,
	} {
		emit("updates", v, fmt.Sprint(updatesProfileAudience(json.RawMessage(v))))
	}

	merges := [][2]string{
		{`{}`, `{"a":1}`}, {`{"a":{"b":1,"c":2}}`, `{"a":{"b":3}}`}, {`{"a":1}`, `{"a":{"b":2}}`}, {`{"a":{"b":1}}`, `{"a":5}`},
		{`{"a":1,"b":2}`, `{"a":null}`}, {`{"a":{"b":1}}`, `{"a":{"b":null,"c":null}}`}, {`{"z":[1,{"b":2,"a":1}]}`, `{"y":"<&>"}`},
		{`{"n":1.50}`, `{"m":-0,"o":1E+2}`}, {`{"a":1}x`, `{}`}, {`{"a":1} {`, `{}`}, {`[]`, `{}`}, {`null`, `{}`}, {``, `{}`},
		{`{"privacy":{"serverDMOverrides":{"s1":false,"s2":true}}}`, `{"privacy":{"serverDMOverrides":{"s1":null}}}`},
		{`{}`, `{"privacy":{"serverDMOverrides":{"s1":null}}}`},
		{`{"a":1,"a":2}`, `{"b":{"c":1,"c":2}}`}, {"{\"s\":\"\\ud800x\"}", `{}`},
	}
	for _, m := range merges {
		dst, err1 := decodePreferenceObject([]byte(m[0]))
		patch, err2 := decodePreferenceObject([]byte(m[1]))
		out := "ERR"
		if err1 == nil && err2 == nil {
			mergePreferenceObject(dst, patch)
			b, err := json.Marshal(dst)
			if err == nil {
				out = string(b)
			}
		}
		emit("merge", m[0]+"\x01"+m[1], out)
	}
}
