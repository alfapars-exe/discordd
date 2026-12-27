package repository

import (
	"context"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/argeinfina/hichat/models"
)

func TestFilterExistingGroupsTellsDeletedFromLeft(t *testing.T) {
	db := newTestDB(t)
	seedDMUsers(t, db)
	testFilterExistingGroups(t, NewSQLiteGroupDMRepo(wrapForRepo(db)))
}

func TestFilterExistingGroupsPostgres(t *testing.T) {
	dsn := os.Getenv("HICHAT_TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("HICHAT_TEST_POSTGRES_DSN is not configured")
	}
	db, _ := newPostgresTestDB(t, dsn)
	for _, id := range []string{dmAlice, dmBob} {
		if _, err := db.Conn.Exec(`INSERT INTO users(id,username,password_hash) VALUES(?,?,'x')`, id, id); err != nil {
			t.Fatal(err)
		}
	}
	testFilterExistingGroups(t, NewSQLiteGroupDMRepo(db.Conn))
}

func testFilterExistingGroups(t *testing.T, repo GroupDMStore) {
	t.Helper()
	ctx := context.Background()
	for _, id := range []string{"left", "deleted"} {
		if err := repo.Create(ctx, &models.GroupDM{ID: id, OwnerID: dmAlice, Name: id, KeyEpoch: 1, CallRoomKey: "room-" + id}, []string{dmAlice, dmBob}); err != nil {
			t.Fatal(err)
		}
		if _, err := repo.RemoveMember(ctx, id, dmBob); err != nil {
			t.Fatal(err)
		}
	}
	if err := repo.Delete(ctx, "deleted"); err != nil {
		t.Fatal(err)
	}
	got, err := repo.FilterExisting(ctx, []string{"deleted", "left", "never", "left"})
	if err != nil || !slices.Equal(got, []string{"left"}) {
		t.Fatalf("existing=%v err=%v", got, err)
	}
	if got, err := repo.FilterExisting(ctx, nil); err != nil || got == nil || len(got) != 0 {
		t.Fatalf("empty lookup=%v err=%v", got, err)
	}
	expired, cancel := context.WithDeadline(ctx, time.Now().Add(-time.Second))
	defer cancel()
	if got, err := repo.FilterExisting(expired, []string{"left"}); err == nil {
		t.Fatalf("a failed lookup answered %v", got)
	}
}
