package database

import (
	"io/fs"
	"testing"

	"testing/fstest"
)

func TestMigration147_BootstrapsExistingArchiveSchemaSafely(t *testing.T) {
	db := newRunnerTestDB(t)
	mustExec(t, db, `CREATE TABLE users (id TEXT PRIMARY KEY)`)
	mustCreateSchemaMigrations(t, db)
	// This models an established database whose schema has already passed
	// migration 146 but whose schema_migrations table was lost/reset. Older
	// migrations are historical during bootstrap; 147 is additive and runs.
	mustExec(t, db, `CREATE TABLE data_exports (
		id TEXT PRIMARY KEY, user_id TEXT NOT NULL, status TEXT NOT NULL, payload TEXT,
		error_code TEXT, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, expires_at TEXT NOT NULL,
		attachment_status TEXT NOT NULL, attachment_error TEXT, attachment_payload TEXT
	)`)
	mustExec(t, db, `CREATE TABLE data_export_archive_reservations (
		job_id TEXT PRIMARY KEY, user_id TEXT NOT NULL, reserved_bytes INTEGER NOT NULL,
		state TEXT NOT NULL, expires_at TEXT NOT NULL, lease_owner TEXT, lease_until TEXT
	)`)
	mustExec(t, db, `INSERT INTO data_exports(id,user_id,attachment_status,attachment_error,status,payload,expires_at) VALUES
		('legacy-pending','u1','pending',NULL,'ready','{}','2099-01-01'),
		('legacy-building','u2','building',NULL,'ready','{}','2099-01-01'),
		('legacy-ready','u3','ready',NULL,'ready','{}','2099-01-01')`)
	mustExec(t, db, `INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until) VALUES
		('legacy-building','u2',25,'building','2099-01-01','old-worker','2099-01-01'),
		('legacy-ready','u3',50,'ready','2099-01-01','old-generation',NULL)`)

	content := readEmbeddedMigration(t, "147_data_export_archive_instances.sql")
	migrations := fstest.MapFS{
		"105_data_exports.sql":                  &fstest.MapFile{Data: []byte("CREATE INDEX IF NOT EXISTS idx_data_exports_owner_created ON data_exports(user_id, created_at DESC);")},
		"146_data_export_archives.sql":          &fstest.MapFile{Data: []byte("ALTER TABLE data_exports ADD COLUMN historical_only TEXT;")},
		"147_data_export_archive_instances.sql": &fstest.MapFile{Data: []byte(content)},
	}
	if err := db.runMigrations(migrations); err != nil {
		t.Fatalf("bootstrap archive instance migration: %v", err)
	}
	if got := count(t, db, `SELECT COUNT(*) FROM pragma_table_info('data_exports') WHERE name IN ('archive_instance_id','archive_owner_token')`); got != 2 {
		t.Fatalf("archive owner columns count = %d, want 2", got)
	}
	var status, code, reservationState string
	if err := db.Conn.QueryRow(`SELECT attachment_status,attachment_error FROM data_exports WHERE id='legacy-pending'`).Scan(&status, &code); err != nil {
		t.Fatal(err)
	}
	if status != "failed" || code != "instance_owner_unknown" {
		t.Fatalf("legacy pending status/error = %q/%q", status, code)
	}
	if err := db.Conn.QueryRow(`SELECT state FROM data_export_archive_reservations WHERE job_id='legacy-building'`).Scan(&reservationState); err != nil {
		t.Fatal(err)
	}
	if reservationState != "abandoned" {
		t.Fatalf("legacy building reservation state = %q", reservationState)
	}
	if err := db.Conn.QueryRow(`SELECT state FROM data_export_archive_reservations WHERE job_id='legacy-ready'`).Scan(&reservationState); err != nil {
		t.Fatal(err)
	}
	if reservationState != "ready" {
		t.Fatalf("legacy ready ownership was guessed during bootstrap: %q", reservationState)
	}
	if got := count(t, db, `SELECT COUNT(*) FROM schema_migrations WHERE filename IN ('146_data_export_archives.sql','147_data_export_archive_instances.sql')`); got != 2 {
		t.Fatalf("bootstrap migration history count = %d, want 2", got)
	}
	if got := count(t, db, `SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_data_exports_owner_created'`); got != 1 {
		t.Fatalf("half-applied migration 105 owner index count = %d, want 1", got)
	}
}

func TestMigration147_BootstrapsUsersOnlyLegacyDatabase(t *testing.T) {
	db := newRunnerTestDB(t)
	mustExec(t, db, `CREATE TABLE users (id TEXT PRIMARY KEY)`)
	mustCreateSchemaMigrations(t, db)
	migrations, err := fs.Sub(EmbeddedMigrations, "migrations")
	if err != nil {
		t.Fatal(err)
	}
	if err := db.runMigrations(migrations); err != nil {
		t.Fatalf("bootstrap users-only legacy database: %v", err)
	}
	for _, table := range []string{"data_exports", "data_export_archive_budget", "data_export_archive_reservations"} {
		if got := count(t, db, `SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?`, table); got != 1 {
			t.Errorf("bootstrap table %q count = %d, want 1", table, got)
		}
	}
	for _, column := range []struct{ table, name string }{
		{"data_exports", "attachment_status"},
		{"data_exports", "attachment_payload"},
		{"data_exports", "archive_instance_id"},
		{"data_exports", "archive_owner_token"},
		{"data_export_archive_reservations", "instance_id"},
	} {
		columns, err := sqliteTableColumns(db.Conn, column.table)
		if err != nil {
			t.Fatal(err)
		}
		if !columns[column.name] {
			t.Errorf("bootstrap column %s.%s missing", column.table, column.name)
		}
	}
}

func TestMigration147_MalformedCoreSchemaRollsBackWithoutLosingData(t *testing.T) {
	db := newRunnerTestDB(t)
	mustExec(t, db, `CREATE TABLE users (id TEXT PRIMARY KEY, username TEXT NOT NULL)`)
	mustExec(t, db, `INSERT INTO users(id,username) VALUES ('preserved-user','preserved')`)
	mustExec(t, db, `CREATE TABLE data_exports (
		id TEXT PRIMARY KEY, user_id TEXT NOT NULL, status TEXT NOT NULL, expires_at TEXT NOT NULL
	)`)
	mustExec(t, db, `INSERT INTO data_exports(id,user_id,status,expires_at)
		VALUES ('preserved-export','preserved-user','ready','2099-01-01')`)
	mustCreateSchemaMigrations(t, db)
	migrations, err := fs.Sub(EmbeddedMigrations, "migrations")
	if err != nil {
		t.Fatal(err)
	}
	if err := db.runMigrations(migrations); err == nil {
		t.Fatal("bootstrap accepted malformed data_exports core schema without created_at")
	}
	if got := count(t, db, `SELECT COUNT(*) FROM users WHERE id='preserved-user' AND username='preserved'`); got != 1 {
		t.Fatalf("preserved users row count = %d, want 1", got)
	}
	if got := count(t, db, `SELECT COUNT(*) FROM data_exports WHERE id='preserved-export' AND user_id='preserved-user' AND status='ready'`); got != 1 {
		t.Fatalf("preserved export row count = %d, want 1", got)
	}
	if got := count(t, db, `SELECT COUNT(*) FROM schema_migrations`); got != 0 {
		t.Fatalf("failed bootstrap left %d migration records, want 0", got)
	}
	columns, err := sqliteTableColumns(db.Conn, "data_exports")
	if err != nil {
		t.Fatal(err)
	}
	for _, column := range []string{"attachment_status", "attachment_error", "attachment_payload", "archive_instance_id", "archive_owner_token"} {
		if columns[column] {
			t.Errorf("failed bootstrap left partial data_exports.%s column", column)
		}
	}
	for _, table := range []string{"data_export_archive_budget", "data_export_archive_reservations"} {
		if got := count(t, db, `SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?`, table); got != 0 {
			t.Errorf("failed bootstrap left %d partial %s table(s)", got, table)
		}
	}
}
