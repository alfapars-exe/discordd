package database

import (
	"context"
	"database/sql"
	"fmt"
	"io/fs"
	"net/url"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/argeinfina/hichat/pkg"
	"github.com/argeinfina/hichat/pkg/logx"

	_ "modernc.org/sqlite" // pure-Go SQLite driver for local files (registers "sqlite")
	// Remote libSQL/Turso driver is imported in database_libsql.go behind
	// `!windows && cgo` — go-libsql is a cgo package and needs a C toolchain,
	// which Windows dev machines and pure-Go Linux builds don't have. Local
	// SQLite still works via the pure-Go driver above, so tests and the
	// self-host image run cross-platform. A build without that driver that is
	// then pointed at a libsql:// DSN fails at sql.Open with "unknown driver",
	// which is the intended, legible outcome — see New below.
)

var logger = logx.Component("database")

// recoverableErrors lists error patterns that can be safely skipped
// when re-running a partially applied migration (e.g. "duplicate column name").
var recoverableErrors = []string{
	"duplicate column name",
}

type DB struct {
	Conn               *sql.DB
	remoteMigrationDSN string
}

func IsPostgresDSN(dsn string) bool {
	return strings.HasPrefix(dsn, "postgres://") || strings.HasPrefix(dsn, "postgresql://")
}

func IsRemoteDatabase(dsn string) bool { return IsPostgresDSN(dsn) || IsRemoteLibSQL(dsn) }

// IsRemoteLibSQL reports whether the DSN points to a remote libSQL/Turso server
// rather than a local SQLite file. URLs starting with libsql://, http://, https://,
// ws://, or wss:// are treated as remote.
//
// Exported so callers outside this package (e.g. backup_service) can skip
// behaviours that only make sense for a local file path — for instance,
// restore-on-boot is a no-op for remote DBs because Turso is already
// persistent and the local /data/hichat.db is never read.
func IsRemoteLibSQL(dsn string) bool {
	for _, prefix := range []string{"libsql://", "https://", "http://", "wss://", "ws://"} {
		if strings.HasPrefix(dsn, prefix) {
			return true
		}
	}
	return false
}

// RedactDSN masks the credential in a DSN — the Turso/libSQL `authToken=<jwt>`
// query parameter — so the DSN is safe to log. Connection strings routinely
// embed secrets; logging one raw leaks read-write database credentials into the
// container logs, where anyone with log access then has full DB access. Always
// pass a DSN through this before printing it.
func RedactDSN(dsn string) string {
	if IsPostgresDSN(dsn) {
		u, err := url.Parse(dsn)
		if err != nil {
			return "postgres://[redacted]"
		}
		if u.User != nil {
			u.User = url.UserPassword(u.User.Username(), "***")
		}
		q := u.Query()
		for _, key := range []string{"password", "sslpassword", "authToken"} {
			if q.Has(key) {
				q.Set(key, "***")
			}
		}
		u.RawQuery = q.Encode()
		return u.String()
	}
	i := strings.Index(dsn, "authToken=")
	if i < 0 {
		return dsn
	}
	rest := dsn[i+len("authToken="):]
	if amp := strings.IndexByte(rest, '&'); amp >= 0 {
		return dsn[:i] + "authToken=***" + rest[amp:]
	}
	return dsn[:i] + "authToken=***"
}

// New opens a database connection and runs pending migrations.
// Supports both local SQLite (file path) and remote Turso/libSQL (libsql://...).
func New(dbPath string, migrationsFS fs.FS) (*DB, error) {
	if IsPostgresDSN(dbPath) {
		ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
		defer cancel()
		conn, err := OpenPostgres(ctx, dbPath)
		if err != nil {
			return nil, err
		}
		if err := MigratePostgres(ctx, conn); err != nil {
			_ = conn.Close()
			return nil, err
		}
		logger.Info("using PostgreSQL 18 backend; native migrations applied")
		return &DB{Conn: conn}, nil
	}
	var conn *sql.DB
	var err error

	if IsRemoteLibSQL(dbPath) {
		// Turso/libSQL remote — connection-level pragmas don't apply (server manages WAL).
		conn, err = sql.Open("libsql", dbPath)
		if err != nil {
			return nil, fmt.Errorf("failed to open libsql database: %w", err)
		}
		logger.Info("using remote libSQL backend")
	} else {
		// Local SQLite file — ensure parent directory exists. 0750 keeps
		// the DB file's parent directory closed to "other" on the host so
		// a sibling user account can't enumerate or copy mqvi.db without
		// privilege escalation. (The DB file itself is created by SQLite
		// with its own restrictive perms.)
		dir := filepath.Dir(dbPath)
		if err := os.MkdirAll(dir, 0o750); err != nil {
			return nil, fmt.Errorf("failed to create database directory: %w", err)
		}

		// SQLite tuning for Discord-class workloads:
		//   - foreign_keys=on: SQLite ships with FKs disabled; we always want them on.
		//   - journal_mode=WAL: concurrent readers + single writer; massively better
		//     than default rollback journal for chat workloads.
		//   - busy_timeout=5000: writers retry for up to 5s before SQLITE_BUSY surfaces,
		//     so brief lock contention during heartbeat broadcasts doesn't fail requests.
		//   - synchronous=NORMAL: with WAL, NORMAL is the SQLite-recommended balance
		//     between durability and throughput. The full FULL mode fsyncs on every
		//     commit (slow); NORMAL fsyncs on checkpoint and keeps power-loss safety.
		//   - cache_size=-65536: 64 MiB page cache. Hot rows (recent messages, active
		//     sessions, channel index) live in memory instead of bouncing to disk.
		//     Negative value = KiB; ~5x default.
		//   - temp_store=MEMORY: spill temp tables to RAM not disk. Helps FTS5 queries.
		conn, err = sql.Open("sqlite", dbPath+
			"?_pragma=foreign_keys(1)"+
			"&_pragma=journal_mode(WAL)"+
			"&_pragma=busy_timeout(5000)"+
			"&_pragma=synchronous(NORMAL)"+
			"&_pragma=cache_size(-65536)"+
			"&_pragma=temp_store(MEMORY)")
		if err != nil {
			return nil, fmt.Errorf("failed to open sqlite database: %w", err)
		}
		logger.Info("using local SQLite", "path", dbPath)
	}

	// Connection pool settings.
	//
	// For local SQLite the old comments still apply: MaxOpenConns=4 allows
	// concurrent reads (WAL serializes writes internally), MaxIdleConns=2
	// keeps warm connections ready.
	//
	// For remote Turso/libSQL there's an additional constraint: each *sql.Conn
	// maps to a Hrana stream on the Turso side, and Turso closes idle streams
	// after ~10 seconds. If we reuse a pooled conn after the stream is gone,
	// Prepare fails with:
	//   error code = 3: Hrana: api error: status=404 Not Found,
	//   body={"error":"stream not found: ..."}
	// This bit users on mobile where network latency widens the idle window.
	//
	// Fix: ConnMaxIdleTime=5s drops idle pool entries before Turso does, and
	// ConnMaxLifetime=5m bounds total connection age as a safety net. Both
	// are also harmless for local SQLite.
	conn.SetMaxOpenConns(4)
	conn.SetMaxIdleConns(2)
	conn.SetConnMaxIdleTime(5 * time.Second)
	conn.SetConnMaxLifetime(5 * time.Minute)
	if IsRemoteLibSQL(dbPath) {
		return initializeSQLite(conn, migrationsFS, dbPath)
	}
	return initializeSQLite(conn, migrationsFS)
}

// Until initialization succeeds this function owns the pool, including every
// ping and migration failure path. The caller owns it only after success.
func initializeSQLite(conn *sql.DB, migrationsFS fs.FS, remoteDSN ...string) (*DB, error) {
	ready := false
	defer func() {
		if !ready {
			_ = conn.Close()
		}
	}()
	if err := conn.Ping(); err != nil {
		return nil, fmt.Errorf("failed to ping database: %w", err)
	}

	db := &DB{Conn: conn}
	if len(remoteDSN) > 0 {
		db.remoteMigrationDSN = remoteDSN[0]
	}

	if err := db.runMigrations(migrationsFS); err != nil {
		return nil, fmt.Errorf("failed to run migrations: %w", err)
	}

	logger.Info("connected and migrations applied")
	ready = true
	return db, nil
}

func (db *DB) Close() error {
	return db.Conn.Close()
}

// runMigrations applies SQL files from migrationsFS in alphabetical order.
// Uses schema_migrations table to track which files have been applied.
func (db *DB) runMigrations(migrationsFS fs.FS) error {
	if _, err := db.Conn.Exec(`
		CREATE TABLE IF NOT EXISTS schema_migrations (
			filename TEXT PRIMARY KEY,
			applied_at DATETIME DEFAULT CURRENT_TIMESTAMP
		)
	`); err != nil {
		return fmt.Errorf("failed to create schema_migrations table: %w", err)
	}

	entries, err := fs.ReadDir(migrationsFS, ".")
	if err != nil {
		return fmt.Errorf("failed to read migrations directory: %w", err)
	}

	var sqlFiles []string
	for _, entry := range entries {
		if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".sql") {
			sqlFiles = append(sqlFiles, entry.Name())
		}
	}

	sort.Strings(sqlFiles)

	applied := make(map[string]bool)
	rows, err := db.Conn.Query("SELECT filename FROM schema_migrations")
	if err != nil {
		return fmt.Errorf("failed to query schema_migrations: %w", err)
	}
	defer func() { _ = rows.Close() }() // read-side handle — nothing buffered to flush, safe to ignore
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			return fmt.Errorf("failed to scan migration row: %w", err)
		}
		applied[name] = true
	}
	if err := rows.Err(); err != nil {
		return fmt.Errorf("failed to iterate migration rows: %w", err)
	}

	// Bootstrap: if schema_migrations is empty but tables already exist,
	// mark historical migrations as applied to avoid re-running ALTER TABLE
	// etc. A migration can opt into this path only when it is independently
	// safe to apply to an unknown existing schema (for example, CREATE TABLE IF
	// NOT EXISTS for a new queue table). Apply those migrations in the same
	// transaction as the bootstrap records so a failure cannot leave a partial
	// history that causes the regular runner to replay old migrations.
	if len(applied) == 0 {
		var tableCount int
		if err := db.Conn.QueryRow(
			"SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='users'",
		).Scan(&tableCount); err != nil {
			return fmt.Errorf("failed to check existing tables: %w", err)
		}

		if tableCount > 0 {
			tx, err := db.Conn.Begin()
			if err != nil {
				return fmt.Errorf("failed to begin migration bootstrap: %w", err)
			}
			committed := false
			defer func() {
				if !committed {
					_ = tx.Rollback()
				}
			}()
			for _, file := range sqlFiles {
				content, err := fs.ReadFile(migrationsFS, file)
				if err != nil {
					return fmt.Errorf("failed to read bootstrap migration %s: %w", file, err)
				}
				if isBootstrapSafeAdditiveMigration(string(content)) {
					if err := prepareBootstrapMigration(tx, file, string(content), migrationsFS); err != nil {
						return fmt.Errorf("failed to prepare bootstrap migration %s: %w", file, err)
					}
					if err := execStatementsTx(tx, file, string(content)); err != nil {
						return fmt.Errorf("failed to apply bootstrap-safe migration %s: %w", file, err)
					}
				}
				if _, err := tx.Exec(
					"INSERT INTO schema_migrations (filename) VALUES (?)", file,
				); err != nil {
					return fmt.Errorf("failed to bootstrap migration %s: %w", file, err)
				}
				applied[file] = true
			}
			if err := tx.Commit(); err != nil {
				return fmt.Errorf("failed to commit migration bootstrap: %w", err)
			}
			committed = true
			logger.Info("bootstrapped existing migrations", "count", len(sqlFiles))
			return nil
		}
	}

	for _, file := range sqlFiles {
		if applied[file] {
			continue
		}

		content, err := fs.ReadFile(migrationsFS, file)
		if err != nil {
			return fmt.Errorf("failed to read migration %s: %w", file, err)
		}

		if err := db.applyMigrationFile(file, string(content)); err != nil {
			return err
		}

		logger.Info("migration applied", "file", file)
	}

	return nil
}

// isBootstrapSafeAdditiveMigration reports whether a migration explicitly
// opts into execution against an existing database whose prior schema version
// is unknown. Only migrations that are safe to re-run on an arbitrary current
// schema should carry this header; CREATE TABLE/INDEX IF NOT EXISTS is the
// intended use. The bootstrap path records all other migrations as historical
// without executing them.
func isBootstrapSafeAdditiveMigration(content string) bool {
	firstLine := strings.TrimSpace(strings.SplitN(content, "\n", 2)[0])
	return strings.TrimSuffix(firstLine, "\r") == "-- bootstrap-safe: additive"
}

// prepareBootstrapMigration repairs prerequisites for the one additive
// migration whose schema may not exist in a very old, partially migrated
// database. Historical migrations are normally recorded without execution
// during bootstrap; this narrowly reconstructs the data-export base schema
// needed by migration 147, without replaying unrelated historical DDL.
func prepareBootstrapMigration(tx *sql.Tx, filename, content string, migrations fs.FS) error {
	if filename != "147_data_export_archive_instances.sql" || !strings.Contains(content, "-- bootstrap-prepare: data-export-archive-base") {
		return nil
	}
	var exists int
	if err := tx.QueryRow(`SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='data_exports'`).Scan(&exists); err != nil {
		return err
	}
	base, err := fs.ReadFile(migrations, "105_data_exports.sql")
	if err != nil {
		return fmt.Errorf("read base data-export migration: %w", err)
	}
	if exists == 0 {
		if err := execStatementsTx(tx, "105_data_exports.sql", string(base)); err != nil {
			return err
		}
	}

	columns, err := sqliteTableColumns(tx, "data_exports")
	if err != nil {
		return err
	}
	for _, required := range []string{"id", "user_id", "status", "payload", "error_code", "created_at", "expires_at"} {
		if !columns[required] {
			return fmt.Errorf("existing data_exports table is missing core column %q", required)
		}
	}
	var baseIndexes []string
	for _, statement := range splitStatements(string(base)) {
		core := strings.TrimSpace(statement)
		for strings.HasPrefix(core, "--") {
			if newline := strings.IndexByte(core, '\n'); newline >= 0 {
				core = strings.TrimSpace(core[newline+1:])
			} else {
				core = ""
			}
		}
		if strings.HasPrefix(strings.ToUpper(core), "CREATE INDEX IF NOT EXISTS") {
			baseIndexes = append(baseIndexes, statement+";")
		}
	}
	if err := execStatementsTx(tx, "105_data_exports.sql (bootstrap indexes)", strings.Join(baseIndexes, "\n")); err != nil {
		return err
	}
	for _, column := range []struct{ name, declaration string }{
		{"attachment_status", "TEXT NOT NULL DEFAULT 'not_configured' CHECK (attachment_status IN ('none','not_configured','pending','building','ready','failed'))"},
		{"attachment_error", "TEXT"},
		{"attachment_payload", "TEXT"},
	} {
		if columns[column.name] {
			continue
		}
		if _, err := tx.Exec("ALTER TABLE data_exports ADD COLUMN " + column.name + " " + column.declaration); err != nil {
			return fmt.Errorf("add data_exports.%s: %w", column.name, err)
		}
	}

	archiveBase, err := fs.ReadFile(migrations, "146_data_export_archives.sql")
	if err != nil {
		return fmt.Errorf("read archive base migration: %w", err)
	}
	var idempotentBase []string
	for _, statement := range splitStatements(string(archiveBase)) {
		core := strings.TrimSpace(statement)
		for strings.HasPrefix(core, "--") {
			if newline := strings.IndexByte(core, '\n'); newline >= 0 {
				core = strings.TrimSpace(core[newline+1:])
			} else {
				core = ""
			}
		}
		if core == "" || strings.HasPrefix(strings.ToUpper(core), "ALTER TABLE DATA_EXPORTS ADD COLUMN") {
			continue
		}
		idempotentBase = append(idempotentBase, statement+";")
	}
	return execStatementsTx(tx, "146_data_export_archives.sql (bootstrap prerequisites)", strings.Join(idempotentBase, "\n"))
}

func sqliteTableColumns(queryer interface {
	Query(string, ...any) (*sql.Rows, error)
}, table string) (map[string]bool, error) {
	if table != "data_exports" && table != "data_export_archive_reservations" && table != "data_export_archive_budget" {
		return nil, fmt.Errorf("unsupported bootstrap table %q", table)
	}
	rows, err := queryer.Query("PRAGMA table_info(" + table + ")")
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	columns := make(map[string]bool)
	for rows.Next() {
		var cid, notNull, primaryKey int
		var name, columnType string
		var defaultValue any
		if err := rows.Scan(&cid, &name, &columnType, &notNull, &defaultValue, &primaryKey); err != nil {
			return nil, err
		}
		columns[name] = true
	}
	return columns, rows.Err()
}

// applyMigrationFile runs all statements in a single transaction so a
// half-applied migration can never persist. Either every statement +
// the schema_migrations row commits together, or the file is rolled back
// and the next boot retries from scratch. Previously each statement ran
// individually and the schema_migrations record was a separate Exec —
// a failure in statement N left statements 1..N-1 visible without ever
// marking the file applied, so subsequent boots re-ran the prefix and
// either tripped "duplicate column name" forever or, worse, double-
// applied non-idempotent INSERTs.
//
// PRAGMA statements are skipped (set via DSN / managed by libSQL),
// matching the prior behaviour. Comment-only chunks emitted by the
// splitter are also skipped.
func (db *DB) applyMigrationFile(filename, content string) error {
	// This runner is only used by initializeSQLite. PostgreSQL startup returns
	// from New's native MigratePostgres branch before reaching this code.
	if filename == "144_thread_channel_type.sql" {
		return db.applyThreadChannelTypeMigration(filename, content)
	}
	tx, err := db.Conn.Begin()
	if err != nil {
		return fmt.Errorf("failed to begin transaction for migration %s: %w", filename, err)
	}
	// Defensive rollback — Commit nils tx, so this is a no-op on success.
	// On any early return below, the tx is cleaned up here.
	committed := false
	defer func() {
		if !committed {
			_ = tx.Rollback()
		}
	}()

	if err := execStatementsTx(tx, filename, content); err != nil {
		return err
	}

	if _, err := tx.Exec(
		"INSERT INTO schema_migrations (filename) VALUES (?)", filename,
	); err != nil {
		return fmt.Errorf("failed to record migration %s: %w", filename, err)
	}

	if err := tx.Commit(); err != nil {
		return fmt.Errorf("failed to commit migration %s: %w", filename, err)
	}
	committed = true
	return nil
}

// execStatementsTx runs each SQL statement inside the provided transaction.
// Recoverable errors (e.g. "duplicate column name" from a partially applied
// migration on a pre-transactional install) are still tolerated as a
// defensive fallback for upgrade paths — but with full transactional
// commits going forward, partial application shouldn't recur.
//
// PRAGMA statements are skipped: connection-level settings (foreign_keys,
// journal_mode, busy_timeout) are already passed via the SQLite DSN, and
// remote libSQL/Turso rejects PRAGMAs with HTTP 400 because the server
// manages those settings itself.
func execStatementsTx(tx *sql.Tx, filename, content string) error {
	statements := splitStatements(content)

	for i, stmt := range statements {
		stmt = strings.TrimSpace(stmt)
		if stmt == "" {
			continue
		}

		// Detect "is this a PRAGMA?" by peeking past leading "--" comment lines.
		// We can't just strings.HasPrefix(stmt, "PRAGMA") because the migration
		// files put descriptive comments before each PRAGMA.
		core := stmt
		for strings.HasPrefix(core, "--") {
			nl := strings.IndexByte(core, '\n')
			if nl < 0 {
				core = ""
				break
			}
			core = strings.TrimSpace(core[nl+1:])
		}
		if core == "" {
			// All-comment chunk. This happens when splitStatements hits a `;`
			// that's actually inside a SQL comment (it doesn't track `--`),
			// e.g. "-- ...returns 0 rows;\n-- ..." in migration 018. We can't
			// fix the splitter without rewriting it, but we can detect the
			// resulting empty-statement chunk here. go-libsql rejects empty
			// statements with "API misuse: no SQL statement provided".
			logger.Debug("statement skipped (comment-only)", "file", filename, "statement", i+1)
			continue
		}

		if strings.HasPrefix(strings.ToUpper(core), "PRAGMA") {
			logger.Debug("statement skipped (PRAGMA — set via DSN / managed by libSQL server)", "file", filename, "statement", i+1)
			continue
		}

		if _, err := tx.Exec(stmt); err != nil {
			errMsg := err.Error()
			recoverable := false
			for _, pattern := range recoverableErrors {
				if strings.Contains(errMsg, pattern) {
					recoverable = true
					break
				}
			}

			if recoverable {
				logger.Warn("statement skipped (recoverable)", "file", filename, "statement", i+1, "err", pkg.ErrText(err))
				continue
			}

			return fmt.Errorf("failed to execute migration %s (statement %d): %w", filename, i+1, err)
		}
	}

	return nil
}

// splitStatements splits SQL by semicolons, respecting string literals,
// BEGIN...END blocks (for triggers), and -- line comments. Without comment
// awareness, a literal ';' inside a "-- ..." comment would cut a statement
// in half, which broke migration 018 ("...nothing is migrated; the first
// user to register will...").
func splitStatements(sql string) []string {
	var statements []string
	var current strings.Builder
	inString := false
	inLineComment := false
	beginDepth := 0

	for i := 0; i < len(sql); i++ {
		ch := sql[i]

		// Line comment ends at the next newline. We still emit the bytes so
		// migrations keep their inline documentation in error messages.
		if inLineComment {
			current.WriteByte(ch)
			if ch == '\n' {
				inLineComment = false
			}
			continue
		}

		if !inString && ch == '-' && i+1 < len(sql) && sql[i+1] == '-' {
			inLineComment = true
			current.WriteByte(ch)
			continue
		}

		if ch == '\'' {
			if inString && i+1 < len(sql) && sql[i+1] == '\'' {
				current.WriteByte(ch)
				current.WriteByte(sql[i+1])
				i++
				continue
			}
			inString = !inString
		}

		if !inString {
			if matchKeyword(sql, i, "BEGIN") {
				beginDepth++
			}
			if matchKeyword(sql, i, "END") && beginDepth > 0 {
				beginDepth--
			}
		}

		if ch == ';' && !inString && beginDepth == 0 {
			s := strings.TrimSpace(current.String())
			if s != "" {
				statements = append(statements, s)
			}
			current.Reset()
			continue
		}

		current.WriteByte(ch)
	}

	s := strings.TrimSpace(current.String())
	if s != "" {
		statements = append(statements, s)
	}

	return statements
}

// matchKeyword checks for a case-insensitive keyword at the given position
// with word-boundary checks on both sides.
func matchKeyword(sql string, pos int, keyword string) bool {
	if pos+len(keyword) > len(sql) {
		return false
	}
	if pos > 0 && isIdentChar(sql[pos-1]) {
		return false
	}
	for j := 0; j < len(keyword); j++ {
		c := sql[pos+j]
		if c >= 'a' && c <= 'z' {
			c -= 32
		}
		if c != keyword[j] {
			return false
		}
	}
	afterIdx := pos + len(keyword)
	if afterIdx < len(sql) && isIdentChar(sql[afterIdx]) {
		return false
	}
	return true
}

func isIdentChar(b byte) bool {
	return (b >= 'A' && b <= 'Z') || (b >= 'a' && b <= 'z') || (b >= '0' && b <= '9') || b == '_'
}
