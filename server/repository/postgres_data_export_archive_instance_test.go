package repository

import (
	"context"
	"os"
	"testing"
)

func TestPostgresDataExportArchiveInstanceTriggers(t *testing.T) {
	dsn := os.Getenv("HICHAT_TEST_POSTGRES_DSN")
	if dsn == "" {
		t.Skip("requires the disposable loopback PostgreSQL test database")
	}
	db := newTestDB(t)
	ctx := context.Background()
	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO users(id,username,password_hash) VALUES
		('archive-legacy-insert','archive-legacy-insert','x'),
		('archive-legacy-update','archive-legacy-update','x'),
		('archive-legacy-upsert','archive-legacy-upsert','x'),
		('archive-valid','archive-valid','x')`); err != nil {
		t.Fatal(err)
	}

	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_exports
		(id,user_id,status,expires_at,attachment_status)
		VALUES ('legacy-insert','archive-legacy-insert','ready','2099-01-01','pending')`); err == nil {
		t.Fatal("PostgreSQL trigger accepted legacy pending INSERT without an owner")
	}
	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_exports
		(id,user_id,status,expires_at,attachment_status)
		VALUES ('legacy-update','archive-legacy-update','ready','2099-01-01','ready'),
		('legacy-upsert','archive-legacy-upsert','ready','2099-01-01','ready')`); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Conn.ExecContext(ctx, `UPDATE data_exports SET attachment_status='building'
		WHERE id='legacy-update'`); err == nil {
		t.Fatal("PostgreSQL trigger accepted legacy UPDATE into building without an owner")
	}

	// Mimic the pre-instance repository upsert: its INSERT candidate is
	// harmlessly "ready", but the ON CONFLICT branch transitions the existing
	// export to building without supplying owner metadata. The UPDATE trigger
	// must reject that path as well.
	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_exports
		(id,user_id,status,expires_at,attachment_status)
		VALUES ('legacy-upsert-candidate','archive-legacy-upsert','ready','2099-01-01','ready')
		ON CONFLICT(user_id) DO UPDATE SET id=EXCLUDED.id, status='ready', expires_at=EXCLUDED.expires_at,
		attachment_status='building'`); err == nil {
		t.Fatal("PostgreSQL trigger accepted legacy ON CONFLICT update without an owner")
	}

	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_exports
		(id,user_id,status,expires_at,attachment_status,archive_instance_id,archive_owner_token)
		VALUES ('valid-export','archive-valid','ready','2099-01-01','building','instance-a','instance-a:valid-export')`); err != nil {
		t.Fatalf("valid owner INSERT rejected: %v", err)
	}
	if _, err := db.Conn.ExecContext(ctx, `UPDATE data_exports SET attachment_status='ready'
		WHERE id='valid-export'`); err != nil {
		t.Fatalf("valid owner publication rejected: %v", err)
	}
	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_export_archive_reservations
		(job_id,user_id,reserved_bytes,state,expires_at,instance_id)
		VALUES ('valid-reservation','archive-valid',8,'building','2099-01-01','instance-a')`); err != nil {
		t.Fatalf("valid reservation owner INSERT rejected: %v", err)
	}
	if _, err := db.Conn.ExecContext(ctx, `INSERT INTO data_export_archive_reservations
		(job_id,user_id,reserved_bytes,state,expires_at)
		VALUES ('legacy-reservation','archive-valid',8,'building','2099-01-01')`); err == nil {
		t.Fatal("PostgreSQL trigger accepted building reservation without an owner")
	}
}
