//go:build ignore

// Prints the decoded friend-request and server-DM preferences and the social
// e-mail decision for the vectors in crates/server/src/social/policy.rs.
// Run from server/: go run ../crates/server/tools/social-policy-vectors.go
package main

import (
	"bytes"
	"database/sql"
	"encoding/json"
	"fmt"
	"sort"

	"github.com/argeinfina/hichat/models"
)

func rules(raw string) string {
	data, err := models.FilterDeviceLocalPreferences(json.RawMessage(raw))
	if err != nil {
		return "error"
	}
	r := struct {
		Privacy struct {
			FriendRequests *struct {
				Everyone bool `json:"everyone"`
				Mutual   bool `json:"mutual"`
				Server   bool `json:"server"`
			} `json:"friendRequests"`
		} `json:"privacy"`
	}{}
	if err := json.Unmarshal(data, &r); err != nil {
		return "error"
	}
	f := r.Privacy.FriendRequests
	if f == nil {
		return "nil"
	}
	b := func(v bool) int { if v { return 1 }; return 0 }
	return fmt.Sprintf("%d%d%d", b(f.Everyone), b(f.Mutual), b(f.Server))
}

func dm(raw string) string {
	data, err := models.FilterDeviceLocalPreferences(json.RawMessage(raw))
	if err != nil {
		return "error"
	}
	var p struct {
		Privacy struct {
			ServerDMDefault   *bool           `json:"serverDMDefault"`
			ServerDMOverrides map[string]*bool `json:"serverDMOverrides"`
		} `json:"privacy"`
	}
	if err := json.Unmarshal(data, &p); err != nil {
		return "error"
	}
	d := "None"
	if p.Privacy.ServerDMDefault != nil {
		d = fmt.Sprintf("Some(%v)", *p.Privacy.ServerDMDefault)
	}
	var o []string
	for k, v := range p.Privacy.ServerDMOverrides {
		if v == nil { continue }
		o = append(o, fmt.Sprintf("%s=%v", k, *v))
	}
	sort.Strings(o)
	s := ""
	for i, x := range o {
		if i > 0 { s += "," }
		s += x
	}
	return d + " " + s
}

const (
	EmailCategoryCommunication   = models.EmailCategoryCommunication
)

func validEmailDeliveryCategory(category string) bool {
	switch category {
	case models.EmailCategoryCommunication, models.EmailCategorySocial,
		models.EmailCategoryAnnouncements, models.EmailCategoryTips,
		models.EmailCategoryRecommendations:
		return true
	default:
		return false
	}
}
func emailCategoryAllowed(raw sql.NullString, category string) bool {
	if !validEmailDeliveryCategory(category) {
		return false
	}
	if !raw.Valid {
		return category != models.EmailCategoryRecommendations
	}
	var root map[string]json.RawMessage
	if err := json.Unmarshal([]byte(raw.String), &root); err != nil || root == nil {
		return false
	}
	preferences, exists := root["email_preferences"]
	values := make(map[string]json.RawMessage)
	if exists {
		if err := json.Unmarshal(preferences, &values); err != nil || values == nil {
			return false
		}
	}
	if rawUnsubscribed, exists := values["marketingUnsubscribed"]; exists {
		unsubscribed, ok := parseEmailPreferenceBool(rawUnsubscribed)
		if !ok || unsubscribed {
			return false
		}
	}
	if rawEnabled, exists := values[category]; exists {
		enabled, ok := parseEmailPreferenceBool(rawEnabled)
		if !ok || !enabled {
			return false
		}
	}
	if category == models.EmailCategoryRecommendations {
		// Personalization recommendations are consent-gated independently from
		// the email category and are disabled by default in the product service.
		privacyRaw, exists := root["privacy"]
		if !exists {
			return false
		}
		var privacy map[string]json.RawMessage
		if err := json.Unmarshal(privacyRaw, &privacy); err != nil || privacy == nil {
			return false
		}
		personalizationRaw, exists := privacy["experiencePersonalization"]
		if !exists {
			return false
		}
		personalization, ok := parseEmailPreferenceBool(personalizationRaw)
		if !ok || !personalization {
			return false
		}
	}
	return true
}
func parseEmailPreferenceBool(raw json.RawMessage) (bool, bool) {
	switch string(bytes.TrimSpace(raw)) {
	case "true":
		return true, true
	case "false":
		return false, true
	default:
		return false, false
	}
}

func main() {
	for _, raw := range []string{"{}", "null", "[]", `{"privacy":null}`, `{"privacy":1}`, `{"privacy":{"friendRequests":null}}`, `{"privacy":{"friendRequests":{}}}`, `{"privacy":{"friendRequests":{"everyone":false,"mutual":true}}}`, `{"Privacy":{"FRIENDREQUESTS":{"Server":true}}}`, `{"privacy":{"friendRequests":{"everyone":"yes"}}}`, `{"privacy":{"friendRequests":{"mutual":true}},"privacy":{"friendRequests":{"server":true}}}`, `{"Privacy":{"friendRequests":{"mutual":true}},"privacy":{"friendRequests":{"server":true}}}`, `{"Privacy":{"friendRequests":{"mutual":true}},"privacy":{"friendRequests":null}}`, `{"privacy":{"friendRequests":{"mutual":true,"mutual":null}}}`, `{"privacy":{"friendRequeſts":{"ſerver":true}}}`, `{"privacy":{"friendRequests":{"everyone":true}}} x`} {
		fmt.Printf("rules %s => %s\n", raw, rules(raw))
	}
	for _, raw := range []string{"{}", `{"privacy":{"serverDMDefault":false}}`, `{"privacy":{"serverDMDefault":false,"serverDMDefault":null}}`, `{"privacy":{"serverDMOverrides":{"a":true,"b":null}}}`, `{"Privacy":{"serverDMOverrides":{"a":true}},"privacy":{"serverDMOverrides":{"c":false}}}`, `{"Privacy":{"serverDMOverrides":{"a":true}},"privacy":{"serverDMOverrides":null}}`, `{"Privacy":{"serverDMOverrides":{"a":true,"b":true}},"privacy":{"serverDMOverrides":{"a":null}}}`, `{"privacy":{"serverdmoverrides":{"A":true}}}`, `{"privacy":{"serverDMOverrides":[]}}`, `{"privacy":{"serverDMDefault":0}}`} {
		fmt.Printf("dm %s => %s\n", raw, dm(raw))
	}
	fmt.Println("email nil =>", emailCategoryAllowed(sql.NullString{}, "social"))
	for _, raw := range []string{"{}", "null", `{"email_preferences":null}`, `{"email_preferences":{"social":false}}`, `{"email_preferences":{"social":true,"marketingUnsubscribed":false}}`, `{"email_preferences":{"marketingUnsubscribed":true}}`, `{"email_preferences":{"Social":false}}`, `{"email_preferences":{"social":null}}`, `{"email_preferences":{"social":false,"social":true}}`, `{"Email_Preferences":{"social":false}}`} {
		fmt.Printf("email %s => %v\n", raw, emailCategoryAllowed(sql.NullString{String: raw, Valid: true}, "social"))
	}
	_ = bytes.TrimSpace
}
