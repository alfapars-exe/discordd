//go:build ignore

// Writes HS256 tokens exactly as services/auth_service.go signs them
// (models.TokenClaims through golang-jwt), with fixed times, for
// crates/server/src/jwt.rs.
//
//	cd server && go run ../crates/server/tools/jwt-vectors.go > ../crates/server/tests/jwt_go_vectors.txt
package main

import (
	"fmt"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/golang-jwt/jwt/v5"
)

func main() {
	secret := []byte("hichat-playwright-e2e-secret-key-not-for-production-use")
	now := time.Unix(1_800_000_000, 0)
	cases := []models.TokenClaims{
		// signAccessToken with a bound session.
		{SessionID: "0b7f1c52-3d2a-4f7e-9a51-6f1d2c3b4a5e", UserID: "u-1", Username: "alice", TokenVersion: 3},
		// signAccessToken without a session, token version 0.
		{UserID: "u-2", Username: "<b>&co"},
		// GenerateSessionMediaToken: no username, media scope.
		{SessionID: "s-9", UserID: "u-3", Scope: models.TokenScopeMedia},
		{UserID: "u-4", Username: "Şükrü ✓ 🔑 \u2028"},
	}
	for _, c := range cases {
		c.RegisteredClaims = jwt.RegisteredClaims{
			ExpiresAt: jwt.NewNumericDate(now.Add(15 * time.Minute)),
			IssuedAt:  jwt.NewNumericDate(now),
			Issuer:    "mqvi",
		}
		signed, err := jwt.NewWithClaims(jwt.SigningMethodHS256, &c).SignedString(secret)
		if err != nil {
			panic(err)
		}
		fmt.Printf("%s\t%s\t%s\t%d\t%s\t%s\n", c.SessionID, c.UserID, c.Username, c.TokenVersion, c.Scope, signed)
	}
}
