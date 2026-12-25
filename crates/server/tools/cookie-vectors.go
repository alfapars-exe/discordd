//go:build ignore

// Writes the Set-Cookie values handlers/auth.go produces (refresh and media
// cookies, set and clear) for crates/server/src/cookies.rs.
//
//	cd server && go run ../crates/server/tools/cookie-vectors.go > ../crates/server/tests/cookie_go_vectors.txt
package main

import (
	"fmt"
	"net/http"
	"time"
)

func main() {
	c := []*http.Cookie{
		{Name: "hichat_refresh", Value: "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0", Path: "/api/auth", MaxAge: int((30 * 24 * time.Hour).Seconds()), HttpOnly: true, Secure: true, SameSite: http.SameSiteStrictMode},
		{Name: "hichat_refresh", Value: "abc", Path: "/api/auth", MaxAge: int((30 * 24 * time.Hour).Seconds()), HttpOnly: true, Secure: true, SameSite: http.SameSiteNoneMode},
		{Name: "hichat_refresh", Value: "", Path: "/api/auth", MaxAge: -1, HttpOnly: true, Secure: true, SameSite: http.SameSiteNoneMode},
		{Name: "hichat_refresh", Value: "", Path: "/api/auth", MaxAge: -1, HttpOnly: true, Secure: true, SameSite: http.SameSiteStrictMode},
		{Name: "hichat_media", Value: "eyJhbGciOiJIUzI1NiJ9.e30.sig-_", Path: "/api/uploads", MaxAge: int((7 * 24 * time.Hour).Seconds()), HttpOnly: true, Secure: true, SameSite: http.SameSiteNoneMode},
		{Name: "hichat_media", Value: "", Path: "/api/uploads", MaxAge: -1, HttpOnly: true, Secure: true, SameSite: http.SameSiteNoneMode},
	}
	for _, k := range c {
		fmt.Println(k.String())
	}
}
