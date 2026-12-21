//go:build ignore

// Prints the reminder stable id Go derives for a fixed user and token
// (services/reminder_service.go) for the Rust test in msgextras/reminders.rs.
// Run from server/: go run ../crates/server/tools/reminder-uuid-vector.go
package main

import (
	"fmt"

	"github.com/google/uuid"
)

func main() {
	token := uuid.MustParse("11111111-2222-3333-4444-555555555555")
	fmt.Println(uuid.NewSHA1(uuid.NameSpaceOID, []byte("hichat.reminder\x00u1\x00"+token.String())).String())
}
