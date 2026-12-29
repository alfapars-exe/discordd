# Rollback rehearsal with the images (2026-12-29)

`contract/parity/rollback-images.mjs <go-image> <rust-image> [root|1000]`.
Go is v2.11.134 (`bb0ddf44`, the live version), Rust is `main` at `0ecb7b00`.
PostgreSQL 18.6 runs with the configuration, client certificate and
non-superuser role of `deploy/infra`; everything is local and temporary.
Results: `implementation/verification/phase2-rollback-2026-12-29.json`.

## What passed

| Step | Result |
|---|---|
| Go > Rust > Go > Rust, stopped with `docker stop` | every answer and file the same after each step; sessions, refresh tokens and MFA accepted |
| Time from `docker stop` to serving, with a maintenance run in between | 6 to 8 s on this PC, almost empty database |
| Data directory owned by root, or by uid 1000 | each server reads and deletes the files of the other |
| Rust killed (`docker kill`) while 24 accounts write | 5 to 23 requests were cut off in each run; Go serves about 4 s later; every acknowledged message is there, none twice. Some cut-off messages were stored although their sender got no answer |
| The next server started before the old one is stopped | it waits, and serves about 3 s after the old one is told to stop |
| A direct-message choice that Rust removes (`null`) | Go reads what is left and writes on |
| Go image built with the Rust `Dockerfile.dockerignore` left behind | builds, and passes the same rehearsal |

`rollback.mjs` and `lock-handover.mjs` ran again with v2.11.134 as well,
without a difference (two lock takeovers were slower than the 9 s window while
two images were being built on the same PC; the chains repeated after that
took 5 to 8 s).
`rollback.mjs` now also downloads the uploaded files; before, its link pattern
matched none of them and only their bytes on disk were compared. (Its one 404
is the avatar that the next phase replaced.)

## Going back

The database and `/data` stay as they are; no restore.

1. Stop the Rust server, and wait until it has stopped.
2. Start the Go image with the same `DATABASE_URL`, PEM values, `JWT_SECRET`,
   `ENCRYPTION_KEY` and `/data`. `HICHAT_MAINTENANCE=1` first keeps users out
   (503, `/api/health` stays 200 and `/api/ready` does not).

## If the database itself has to go back to the backup

**Everything written after the backup is lost.** `restore-test.sh` restores as
`postgres`, which proves the dump but not that the application can use it: Go
then stops with `permission denied for schema public`. `pg_hba.conf` admits the
application only to the database named `hichat`. As the `postgres` user, with
the servers stopped (this order is what the rehearsal runs):

```sh
createdb -O hichat_app hichat_restored
pg_restore --exit-on-error --single-transaction --no-owner --no-acl \
  --role=hichat_app -d hichat_restored before.dump
psql -d postgres -c 'ALTER DATABASE hichat RENAME TO hichat_set_aside'
psql -d postgres -c 'ALTER DATABASE hichat_restored RENAME TO hichat'
```

Files under `/data` are not in the dump: a file deleted after the backup stays
gone, and its restored message links to nothing.

Start v2.11.134 on a restored database, not a newer server. A newer one answers
`/api/messages/deleted`, and clients then forget the text of every message that
the restored database does not know. v2.11.134 answers 404 and they keep it.

## Open before the cutover

- **The publish tool cannot send the Rust server to the Space.**
  `scripts/hf-source-manifest.json` has none of `crates/`,
  `deploy/rust-image/` and `Dockerfile.dockerignore`, so `publish-hf-space.py`
  leaves them out and the build would fail.
- **"Restore Space" would refuse to undo the cutover.** `validate_rollback`
  accepts only managed files; tried on a throwaway repository, a commit with
  the Rust files is refused. With those three entries added to a scratch copy
  of the manifest it is accepted, and every file `Dockerfile.rust` copies is
  covered. Until then the way back is to publish the Go sources again.
- Publishing the Go sources with a manifest that lacks the Rust paths leaves
  those files on the Space. That is harmless (last row of the table).

## Not shown here

The real Space: its build time (about 4.5 minutes of downtime, measured on
2026-12-27, are for publishing Go again), who owns the files on its volume, and
the size of the production database. Also not in it: voice and music during the
change, e-mail, and an upload or export cut off by the kill.
