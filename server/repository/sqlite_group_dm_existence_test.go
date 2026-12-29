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
	testFilterExistingMessages(t, repo.(*sqliteGroupDMRepo))
}

func testFilterExistingMessages(t *testing.T, repo *sqliteGroupDMRepo) {
	t.Helper()
	ctx := context.Background()
	for _, statement := range []string{
		`INSERT INTO dm_channels(id,user1_id,user2_id) VALUES('lookup-dm','` + dmAlice + `','` + dmBob + `')`,
		`INSERT INTO dm_messages(id,dm_channel_id,user_id,content) VALUES('dm-kept','lookup-dm','` + dmAlice + `','x'),('dm-deleted','lookup-dm','` + dmAlice + `','x')`,
		`INSERT INTO group_dm_messages(id,group_id,user_id,ciphertext,sender_device_id,key_epoch) VALUES('group-kept','left','` + dmAlice + `','x','d',1),('group-deleted','left','` + dmAlice + `','x','d',1)`,
		`INSERT INTO servers(id,name,owner_id) VALUES('lookup-server','s','` + dmAlice + `')`,
		`INSERT INTO channels(id,server_id,name,type) VALUES('lookup-channel','lookup-server','c','text')`,
		`INSERT INTO messages(id,channel_id,user_id,content) VALUES('channel-kept','lookup-channel','` + dmAlice + `','x'),('channel-deleted','lookup-channel','` + dmAlice + `','x')`,
		`DELETE FROM messages WHERE id='channel-deleted'`,
		`DELETE FROM dm_messages WHERE id='dm-deleted'`,
		`DELETE FROM group_dm_messages WHERE id='group-deleted'`,
	} {
		if _, err := repo.db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	got, err := repo.FilterExistingMessages(ctx, []string{"channel-deleted", "channel-kept", "group-deleted", "group-kept", "dm-deleted", "dm-kept", "never", "left", "dm-kept"})
	slices.Sort(got)
	if err != nil || !slices.Equal(got, []string{"channel-kept", "dm-kept", "group-kept"}) {
		t.Fatalf("existing=%v err=%v", got, err)
	}
	if got, err := repo.FilterExistingMessages(ctx, nil); err != nil || got == nil || len(got) != 0 {
		t.Fatalf("empty lookup=%v err=%v", got, err)
	}
	expired, cancel := context.WithDeadline(ctx, time.Now().Add(-time.Second))
	defer cancel()
	if got, err := repo.FilterExistingMessages(expired, []string{"dm-kept"}); err == nil {
		t.Fatalf("a failed lookup answered %v", got)
	}
}
