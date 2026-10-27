package repository

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/pkg"
)

func TestDataExportReadyAvailabilityIsLocalAndDoesNotMutateSharedLedger(t *testing.T) {
	db := newTestDB(t)
	ctx := context.Background()
	root := t.TempDir()
	uploads, presentDir, absentDir := filepath.Join(root, "uploads"), filepath.Join(root, "instance-a"), filepath.Join(root, "instance-b")
	if err := os.MkdirAll(uploads, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(uploads, "opaque.bin"), []byte{0, 255, 128, 1}, 0600); err != nil {
		t.Fatal(err)
	}
	execSeed(t, db, []seedStmt{
		{q: `INSERT INTO users(id,username,password_hash) VALUES('local-export-owner','localexportowner','x'),('local-export-peer','localexportpeer','x')`},
		{q: `INSERT INTO dm_channels(id,user1_id,user2_id,e2ee_enabled) VALUES('local-export-dm','local-export-owner','local-export-peer',1)`},
		{q: `INSERT INTO dm_messages(id,dm_channel_id,user_id,content,encryption_version,ciphertext) VALUES('local-export-message','local-export-dm','local-export-owner',NULL,1,'opaque-ciphertext')`},
		{q: `INSERT INTO dm_attachments(id,dm_message_id,filename,file_url,file_size,mime_type) VALUES('local-export-file','local-export-message','opaque.bin','/api/uploads/opaque.bin',4,'application/octet-stream')`},
	})
	newRepo := func(dir string) DataExportRepository {
		return NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{UploadDir: uploads, ArchiveDir: dir, MaxArchiveBytes: 1 << 20, MaxTotalArchiveBytes: 4 << 20})
	}
	present, absent := newRepo(presentDir), newRepo(absentDir)
	t.Cleanup(func() {
		c, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = present.StopArchiveWorker(c)
		_ = absent.StopArchiveWorker(c)
	})
	job, err := present.Create(ctx, &models.User{ID: "local-export-owner"})
	if err != nil {
		t.Fatal(err)
	}
	job = waitForArchiveStatus(t, present, "local-export-owner", job.ID, "ready")
	if !job.AttachmentsReady {
		t.Fatal("present ZIP not available")
	}
	ownerInstanceID := present.(*sqliteDataExportRepo).archiveInstanceID
	otherInstanceID, err := absent.(*sqliteDataExportRepo).ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if ownerInstanceID == "" || otherInstanceID == "" || ownerInstanceID == otherInstanceID {
		t.Fatalf("separate local archive dirs have non-distinct identities: %q / %q", ownerInstanceID, otherInstanceID)
	}
	var jobOwnerID, ownerToken, reservationOwnerID string
	if err := db.Conn.QueryRow(`SELECT e.archive_instance_id,e.archive_owner_token,r.instance_id FROM data_exports e JOIN data_export_archive_reservations r ON r.job_id=e.id WHERE e.id=?`, job.ID).Scan(&jobOwnerID, &ownerToken, &reservationOwnerID); err != nil {
		t.Fatal(err)
	}
	if jobOwnerID != ownerInstanceID || ownerToken != ownerInstanceID+":"+job.ID || reservationOwnerID != ownerInstanceID {
		t.Fatalf("persisted job/token/reservation owner = %q/%q/%q, want %q", jobOwnerID, ownerToken, reservationOwnerID, ownerInstanceID)
	}
	snapshot := func() string {
		var status, code, state string
		var budget, amount int64
		if err := db.Conn.QueryRow(`SELECT e.attachment_status,COALESCE(e.attachment_error,''),r.state,r.reserved_bytes,b.reserved_bytes FROM data_exports e JOIN data_export_archive_reservations r ON r.job_id=e.id CROSS JOIN data_export_archive_budget b WHERE e.id=? AND b.id=1`, job.ID).Scan(&status, &code, &state, &amount, &budget); err != nil {
			t.Fatal(err)
		}
		return status + "|" + code + "|" + state + "|" + fmt.Sprint(amount, budget)
	}
	before := snapshot()
	missing, err := absent.Get(ctx, "local-export-owner", job.ID)
	if err != nil {
		t.Fatal(err)
	}
	if missing.AttachmentsStatus != "ready" || missing.AttachmentsReady || missing.AttachmentsError == nil || *missing.AttachmentsError != "archive_file_unavailable" {
		t.Fatalf("missing local ZIP projected as available: %+v", missing)
	}
	if _, err := absent.Download(ctx, "local-export-owner", job.ID); err != nil {
		t.Fatalf("JSON export lost: %v", err)
	}
	if _, _, err := absent.DownloadAttachments(ctx, "local-export-owner", job.ID); !errors.Is(err, pkg.ErrNotFound) {
		t.Fatalf("missing ZIP download: %v", err)
	}
	// A cleanup pass running on instance B must not abandon instance A's
	// reservation simply because B has no file in its local directory.
	absent.(*sqliteDataExportRepo).cleanupSupersededArchive(ctx, job.ID)
	var state string
	if err := db.Conn.QueryRow(`SELECT state FROM data_export_archive_reservations WHERE job_id=?`, job.ID).Scan(&state); err != nil {
		t.Fatal(err)
	}
	if state != "ready" {
		t.Fatalf("non-owner cleanup changed reservation state to %q", state)
	}
	restartedOwner := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{UploadDir: uploads, ArchiveDir: presentDir}).(*sqliteDataExportRepo)
	restartedOwnerID, err := restartedOwner.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if restartedOwnerID != ownerInstanceID {
		t.Fatalf("same persistent archive directory changed identity after repo restart: %q -> %q", ownerInstanceID, restartedOwnerID)
	}
	if _, err := absent.Get(ctx, "local-export-peer", job.ID); !errors.Is(err, pkg.ErrNotFound) {
		t.Fatalf("peer status access: %v", err)
	}
	// A second instance still has the immutable ZIP. A local observation must
	// neither poison that instance's response nor release its reserved bytes.
	stillReady, err := present.Get(ctx, "local-export-owner", job.ID)
	if err != nil || !stillReady.AttachmentsReady || stillReady.AttachmentsError != nil {
		t.Fatalf("other instance availability changed: %+v %v", stillReady, err)
	}
	if after := snapshot(); before != after {
		t.Fatalf("local status read changed global ledger: %s -> %s", before, after)
	}
	// A copied ZIP filename is not sufficient to claim another instance's
	// reservation. Copying a store requires an explicit identity/ownership
	// migration rather than silently serving a potentially divergent snapshot.
	entries, err := os.ReadDir(presentDir)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(absentDir, 0700); err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if filepath.Ext(entry.Name()) != ".zip" {
			continue
		}
		data, e := os.ReadFile(filepath.Join(presentDir, entry.Name()))
		if e != nil {
			t.Fatal(e)
		}
		if e = os.WriteFile(filepath.Join(absentDir, entry.Name()), data, 0600); e != nil {
			t.Fatal(e)
		}
	}
	restored, err := absent.Get(ctx, "local-export-owner", job.ID)
	if err != nil || restored.AttachmentsReady || restored.AttachmentsError == nil || *restored.AttachmentsError != "archive_file_unavailable" {
		t.Fatalf("copied foreign ZIP was incorrectly claimed by this instance: %+v %v", restored, err)
	}
	if after := snapshot(); before != after {
		t.Fatal("storage restoration changed global ledger")
	}
	if _, err := db.Conn.Exec(`UPDATE users SET is_platform_banned=1 WHERE id='local-export-owner'`); err != nil {
		t.Fatal(err)
	}
	if _, err := present.Get(ctx, "local-export-owner", job.ID); !errors.Is(err, pkg.ErrNotFound) {
		t.Fatalf("revoked owner read: %v", err)
	}
	// Losing the local marker must not cause this store to adopt a foreign
	// reservation by filename or delete its bytes during cleanup.
	if err := os.Remove(filepath.Join(presentDir, ".instance-id")); err != nil {
		t.Fatal(err)
	}
	lostIdentity := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{UploadDir: uploads, ArchiveDir: presentDir}).(*sqliteDataExportRepo)
	lostIdentityID, err := lostIdentity.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if lostIdentityID == ownerInstanceID {
		t.Fatal("deleted persistent marker unexpectedly retained its identity")
	}
	if err := lostIdentity.removeStaleArchives(ctx); err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if filepath.Ext(entry.Name()) == ".zip" {
			if _, err := os.Stat(filepath.Join(presentDir, entry.Name())); err != nil {
				t.Fatalf("cleanup removed bytes owned by the lost identity: %v", err)
			}
		}
	}
}

func TestDataExportStaleLeaseRecoveryIsOwnedByArchiveInstance(t *testing.T) {
	db := newTestDB(t)
	root := t.TempDir()
	ownerDir, otherDir := filepath.Join(root, "owner"), filepath.Join(root, "other")
	owner := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: ownerDir}).(*sqliteDataExportRepo)
	other := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: otherDir}).(*sqliteDataExportRepo)
	ownerID, err := owner.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	otherID, err := other.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if ownerID == otherID {
		t.Fatal("separate archive directories share an instance identity")
	}
	jobID, generation := strings.Repeat("c", 48), strings.Repeat("d", 48)
	expires := time.Now().UTC().Add(time.Hour)
	execSeed(t, db, []seedStmt{{q: `INSERT INTO users(id,username,password_hash) VALUES('archive-instance-owner','archiveinstanceowner','x')`}})
	if _, err := db.Conn.Exec(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,archive_instance_id,archive_owner_token) VALUES(?,?,'ready','{}',?,'building',?,?)`, jobID, "archive-instance-owner", expires, ownerID, ownerID+":"+jobID); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Conn.Exec(`INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until,instance_id) VALUES(?,?,17,'building',?,?,datetime('now','-1 minute'),?)`, jobID, "archive-instance-owner", expires, generation, ownerID); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Conn.Exec(`UPDATE data_export_archive_budget SET reserved_bytes=17 WHERE id=1`); err != nil {
		t.Fatal(err)
	}
	tempPath := filepath.Join(ownerDir, ".tmp-"+jobID+"-"+generation+"-partial.zip")
	if err := os.WriteFile(tempPath, []byte("owner-only partial bytes"), 0o600); err != nil {
		t.Fatal(err)
	}

	if err := other.recoverExpiredArchiveLeases(context.Background()); err != nil {
		t.Fatal(err)
	}
	var status, state, storedOwner string
	var budget int64
	if err := db.Conn.QueryRow(`SELECT attachment_status FROM data_exports WHERE id=?`, jobID).Scan(&status); err != nil {
		t.Fatal(err)
	}
	if err := db.Conn.QueryRow(`SELECT state,instance_id FROM data_export_archive_reservations WHERE job_id=?`, jobID).Scan(&state, &storedOwner); err != nil {
		t.Fatal(err)
	}
	if err := db.Conn.QueryRow(`SELECT reserved_bytes FROM data_export_archive_budget WHERE id=1`).Scan(&budget); err != nil {
		t.Fatal(err)
	}
	if status != "failed" || state != "abandoned" || storedOwner != ownerID || budget != 17 {
		t.Fatalf("foreign stale lease status/state/owner/budget = %q/%q/%q/%d", status, state, storedOwner, budget)
	}
	if _, err := os.Stat(tempPath); err != nil {
		t.Fatalf("non-owner recovery touched owner-local partial file: %v", err)
	}

	// The same durable owner can clean its own abandoned bytes after the grace
	// period; no node needs to guess where another node's files live.
	if _, err := db.Conn.Exec(`UPDATE data_export_archive_reservations SET expires_at=datetime('now','-1 second') WHERE job_id=?`, jobID); err != nil {
		t.Fatal(err)
	}
	if err := owner.removeStaleArchives(context.Background()); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(tempPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("owner cleanup retained expired partial file: %v", err)
	}
	if err := db.Conn.QueryRow(`SELECT COUNT(*) FROM data_export_archive_reservations WHERE job_id=?`, jobID).Scan(&budget); err != nil {
		t.Fatal(err)
	}
	if budget != 0 {
		t.Fatalf("owner cleanup retained abandoned reservation: %d", budget)
	}
}

func TestDataExportPendingArchiveIsClaimedOnlyByCreatingInstance(t *testing.T) {
	db := newTestDB(t)
	root := t.TempDir()
	owner := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: filepath.Join(root, "owner")}).(*sqliteDataExportRepo)
	other := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: filepath.Join(root, "other")}).(*sqliteDataExportRepo)
	ownerID, err := owner.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := other.ensureArchiveInstanceID(); err != nil {
		t.Fatal(err)
	}
	jobID := strings.Repeat("8", 48)
	expires := time.Now().UTC().Add(time.Hour)
	execSeed(t, db, []seedStmt{{q: `INSERT INTO users(id,username,password_hash) VALUES('pending-instance-owner','pendinginstanceowner','x')`}})
	if _, err := db.Conn.Exec(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,attachment_payload,archive_instance_id,archive_owner_token) VALUES(?,?,'ready','{}',?,'pending','[]',?,?)`, jobID, "pending-instance-owner", expires, ownerID, ownerID+":"+jobID); err != nil {
		t.Fatal(err)
	}
	if job, err := other.claimPendingArchive(context.Background()); err != nil || job != nil {
		t.Fatalf("different instance claimed local-upload work: %#v %v", job, err)
	}

	restartedOwner := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: filepath.Join(root, "owner")}).(*sqliteDataExportRepo)
	restartedID, err := restartedOwner.ensureArchiveInstanceID()
	if err != nil {
		t.Fatal(err)
	}
	if restartedID != ownerID {
		t.Fatalf("owner did not recover persistent identity: %q -> %q", ownerID, restartedID)
	}
	job, err := restartedOwner.claimPendingArchive(context.Background())
	if err != nil || job == nil || job.id != jobID {
		t.Fatalf("same instance did not claim its pending archive: %#v %v", job, err)
	}
	var reservationOwner string
	if err := db.Conn.QueryRow(`SELECT instance_id FROM data_export_archive_reservations WHERE job_id=?`, jobID).Scan(&reservationOwner); err != nil {
		t.Fatal(err)
	}
	if reservationOwner != ownerID {
		t.Fatalf("reservation owner = %q, want %q", reservationOwner, ownerID)
	}
}

func TestDataExportArchiveIdentityPublishesAtomicallyAndFailsClosed(t *testing.T) {
	db := newTestDB(t)
	root := t.TempDir()
	sharedLocalDir := filepath.Join(root, "archives")
	if err := os.MkdirAll(sharedLocalDir, 0o700); err != nil {
		t.Fatal(err)
	}
	// Model a crash before marker publication: an unlinked temporary write is
	// ignored and concurrent processes atomically converge on one durable ID.
	if err := os.WriteFile(filepath.Join(sharedLocalDir, ".instance-id-tmp-crashed"), []byte(strings.Repeat("x", 20)), 0o600); err != nil {
		t.Fatal(err)
	}
	const workers = 12
	ids := make(chan string, workers)
	errs := make(chan error, workers)
	for i := 0; i < workers; i++ {
		repo := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: sharedLocalDir}).(*sqliteDataExportRepo)
		go func() {
			id, err := repo.ensureArchiveInstanceID()
			ids <- id
			errs <- err
		}()
	}
	want := ""
	for i := 0; i < workers; i++ {
		id, err := <-ids, <-errs
		if err != nil {
			t.Fatal(err)
		}
		if want == "" {
			want = id
		}
		if id != want || !exportIDPattern.MatchString(id) {
			t.Fatalf("concurrent initializers returned different/invalid IDs: %q and %q", want, id)
		}
	}
	data, err := os.ReadFile(filepath.Join(sharedLocalDir, ".instance-id"))
	if err != nil || strings.TrimSpace(string(data)) != want {
		t.Fatalf("published marker = %q, %v; want %q", data, err, want)
	}

	corruptDir := filepath.Join(root, "corrupt")
	if err := os.MkdirAll(corruptDir, 0o700); err != nil {
		t.Fatal(err)
	}
	corruptMarker := filepath.Join(corruptDir, ".instance-id")
	if err := os.WriteFile(corruptMarker, []byte("partial"), 0o600); err != nil {
		t.Fatal(err)
	}
	corruptRepo := NewSQLiteDataExportRepo(wrapForRepo(db), DataExportStorageOptions{ArchiveDir: corruptDir}).(*sqliteDataExportRepo)
	if _, err := corruptRepo.ensureArchiveInstanceID(); err == nil {
		t.Fatal("corrupt published marker was silently replaced")
	}
	data, err = os.ReadFile(corruptMarker)
	if err != nil || string(data) != "partial" {
		t.Fatalf("corrupt marker was modified during failed recovery: %q %v", data, err)
	}
}

func TestDataExportArchiveMigrationFencesLegacyWriters(t *testing.T) {
	db := newTestDB(t)
	expires := time.Now().UTC().Add(time.Hour)
	execSeed(t, db, []seedStmt{{q: `INSERT INTO users(id,username,password_hash) VALUES('legacy-writer-owner','legacywriterowner','x'),('legacy-writer-other','legacywriterother','x')`}})
	if _, err := db.Conn.Exec(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status) VALUES(?,?,'ready','{}',?,'pending')`, strings.Repeat("a", 48), "legacy-writer-owner", expires); err == nil {
		t.Fatal("legacy writer created an unowned pending export after migration")
	}
	if _, err := db.Conn.Exec(`INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until) VALUES(?,?,1,'building',?,?,?)`, strings.Repeat("b", 48), "legacy-writer-owner", expires, strings.Repeat("c", 48), expires); err == nil {
		t.Fatal("legacy worker created an unowned building reservation after migration")
	}
	jobID := strings.Repeat("d", 48)
	if _, err := db.Conn.Exec(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,attachment_error) VALUES(?,?,'ready','{}',?,'failed','instance_owner_unknown')`, jobID, "legacy-writer-owner", expires); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Conn.Exec(`UPDATE data_exports SET attachment_status='pending' WHERE id=?`, jobID); err == nil {
		t.Fatal("legacy writer requeued an unowned archive after migration")
	}
	oldID, newID := strings.Repeat("e", 48), strings.Repeat("f", 48)
	instanceID := strings.Repeat("1", 48)
	if _, err := db.Conn.Exec(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,archive_instance_id,archive_owner_token) VALUES(?,?,'ready','{}',?,'failed',?,?)`, oldID, "legacy-writer-other", expires, instanceID, instanceID+":"+oldID); err != nil {
		t.Fatal(err)
	}
	// An old ON CONFLICT update omits the new ownership columns, so they would
	// otherwise remain copied from the prior job even as its ID changes.
	if _, err := db.Conn.Exec(`UPDATE data_exports SET id=?,attachment_status='pending' WHERE id=?`, newID, oldID); err == nil {
		t.Fatal("legacy upsert reused a previous export's ownership token")
	}
}
