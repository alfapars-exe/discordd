# Data export archive operations

This runbook covers upgrades to the instance-owned data export archive schema and recovery boundaries. Archive files and source uploads live on an instance's local filesystem; export metadata and quota reservations live in the database. A shared database does not make one instance's local files available to another instance.

## Supported upgrade procedure

Treat this as a coordinated stop-the-world upgrade. The migration installs database guards that reject archive work from binaries which do not write archive ownership metadata. A rolling upgrade with old and new binaries is unsupported.

1. Inventory every application instance, its configured upload root, archive root, and the shared database it uses. Keep this inventory private; filesystem paths and instance identifiers should not be copied into tickets or general logs.
2. Stop all old application instances and background workers. Confirm none can create exports, publish archives, or run cleanup while backups and migrations are in progress.
3. With writers stopped, take a consistent database backup and a separate restorable backup of **each** instance's full archive root and upload root. Preserve permissions, filenames, hidden files, and the `.instance-id` marker. Record which backup belongs to which original instance. Verify each backup can be read before proceeding.
4. Install the same ownership-aware binary on every instance. Start one instance first so it applies the SQLite migration 147 or PostgreSQL migration 049. Verify startup and database readiness before starting the other upgraded instances. Do not start any old binary against the migrated database.
5. Start the remaining upgraded instances with their original, isolated upload and archive roots. Confirm each root retains its own marker across restart, and confirm markers are distinct between independent roots without recording their values in shared output. Do not reuse one archive root for multiple instances unless that exact shared-filesystem topology has separate acceptance evidence.
6. Using a non-production test account, request and retrieve an export through each instance. Verify the request succeeds on the instance that owns the root and that another instance does not claim it can serve those local bytes. Keep this smoke test separate from production user data.

When `schema_migrations` is empty but an existing `users` table is present, the bootstrap path can reconstruct the data export base tables when archive schema is absent. It validates required core columns and applies the ownership migration transactionally. If the existing core schema is malformed, startup fails and the transaction rolls back; repair or restore the schema before retrying rather than bypassing the migration.

## Instance identity and filesystem copies

Each archive root has a persistent `.instance-id`. It is part of the ownership boundary for archive records and reservations. Do not delete, regenerate, or copy this marker to a second active instance. Copying a root also copies its identity: both instances could then appear to own the same jobs while their local files differ.

For a replacement host, stop the original host before restoring its database and archive-root backup. Do not run the original and restored copy concurrently. A genuinely new instance must receive a new, empty archive root and marker; copying another instance's root is not a way to transfer ownership. Existing exports owned by the other instance will remain unavailable from the new instance.

If a marker is lost, corrupted, or duplicated, stop the affected instance and preserve its database and root. Do not hand-edit the marker or database to make them match. The current implementation does not provide an audited identity-rotation or cross-instance archive-transfer command; treat this as a recovery incident requiring a reviewed, forward-only repair.

## Ownerless legacy rows and quota

Migration 147 / 049 fails closed for pre-ownership work. Ownerless `pending` or `building` exports are marked failed with `instance_owner_unknown`; ownerless building reservations are marked abandoned. Ownerless ready exports remain unowned and are not served by a node just because a same-named file happens to exist locally. Their reservations can continue to consume quota, including abandoned rows.

There is currently no supported automatic or manual reconciliation command for these ownerless reservations. Do not run SQL `DELETE`, change `instance_id`, attach a guessed owner token, or reduce the budget based only on a file missing from the current node. The bytes may still exist on another instance or in a backup, and the database does not retain enough information to prove global absence after an owner marker was lost.

Until a reviewed reconciliation utility exists, leave unresolved ownerless rows and quota in place. A future safe utility would need an exclusive maintenance window, a verified inventory of every former instance root and backup, per-reservation evidence that no copy remains anywhere, and a single transaction that checks the expected row state and recalculates quota from reservations. If any former root or backup cannot be inspected, the safe result is to retain the reservation.

## Rollback boundary

Do not roll back only the binary after migration 147 / 049 has committed. The database triggers intentionally reject unowned writes from old binaries. A rollback requires stopping all upgraded instances and restoring the database **and every associated archive and upload root** from the same pre-upgrade backup set. Restoring only the database can orphan metadata; restoring only a filesystem root can reintroduce a copied identity or files whose database owner no longer exists.

If the backup set is incomplete or the identity-to-root mapping is uncertain, keep the upgraded schema and binary stopped from serving affected archive operations, preserve all data, and use a reviewed forward repair. Never remove an unknown file or reservation to make health checks pass.
