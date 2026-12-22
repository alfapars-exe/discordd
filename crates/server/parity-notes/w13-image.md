# W13: hardening the Rust image (`Dockerfile.rust`)

Branch `server/w13-image-harden`, from 8b5372e7. Only the Rust image changed;
`./Dockerfile` (Go, production) stays as it is. No server code changed.

**Cutover blocker found on the way (server, not image), fixed since:** the
Rust server did not read `HICHAT_PG_CA_PEM`, `HICHAT_PG_CERT_PEM` and
`HICHAT_PG_KEY_PEM`, which is how the Space supplies its PostgreSQL TLS
material (`deploy/infra/README.md:27`; Go: `server/database/postgres.go:35`),
and ended at the start. It reads them now (`src/pgconfig.rs`), see
`w13-pg-pem.md`; the cases are in `contract/parity/pg-pem.mjs`, and the image
was run with the three variables and no paths in the DSN.

## What changed

| Finding | Change |
|---|---|
| docker:S6505 | `npm ci --ignore-scripts` |
| docker:S6506 (two) | `curl --proto '=https' --proto-redir '=https' --tlsv1.2` on both yt-dlp downloads. There is no other curl or wget download in the file; the health check calls localhost and follows no redirect |
| docker:S6471 | final `USER ${HICHAT_RUN_UID}`, default 1000 |

- `deploy/rust-image/start.sh` (in the image: `/usr/local/bin/hichat-start`,
  owned by root) is the `CMD`. It checks the data directories, then `exec`s
  the server, which stays PID 1.
- `hichat-server` and `hichat-pgprobe` are in `/usr/local/bin`, owned by root;
  `/app` is empty, owned by uid 1000 (Dev Mode) and only the working
  directory. See "What root runs".
- `Dockerfile.rust.dockerignore` lets that one directory through; it excluded
  all of `deploy`.
- `/data/{uploads,exports,landing}` exist in the image, owned by uid 1000, so
  a fresh named volume works without any step.

## The user: design and reasons

The default is non-root from the first process. Root is an explicit build
argument, `HICHAT_RUN_UID=0`, and even then the start script uses it only if
it has to:

| Started as | Data directories | Result |
|---|---|---|
| 1000 (default) | usable | server as uid 1000 |
| 1000 | not usable | one `FATAL` line, exit 1 |
| root | usable by uid 1000 | drops to uid 1000 with setpriv |
| root | usable by root only | stays root, one `WARNING` line |
| root | usable by neither | one `FATAL` line, exit 1 |

"Usable" means that a file can be created and deleted in `UPLOAD_DIR` and
`DATA_EXPORT_DIR`, and that nothing below them is closed to that user. The
second half matters: the server only creates `UPLOAD_DIR`
(`src/main.rs:274`), so with one root-owned subdirectory it would start and
fail later, upload by upload. `/data` itself is not checked, because the
server writes nothing else there. The walk stops after 30 s per directory and
says so; 100,000 files took 0.5 s on a local ext4 volume (not measured on a
bucket). Root, as the last resort, is only asked to create and delete.

The two directories may be symlinks: the walk starts at the target (`find
-H`). Links further down are not followed, so one that leads to a place the
server cannot write is not found at start. The server itself wants real
directories: with a symlinked `DATA_EXPORT_DIR` it starts healthy and logs
`export directory must be a real directory` for its export recovery and
cleanup. By the source, not run: building an archive has the same check
(`src/export/archive.rs`), and the upload cleanup refuses a symlinked
`UPLOAD_DIR` (`src/uploads/cleanup.rs`). These are the server's own rules; the
start script does not repeat them.

The `FATAL` line gives the advice that fits its reason: for a read-only file
system, to mount it read-write; for a refused permission, the chown or
`HICHAT_RUN_UID=0`.

Why not plain A (USER 1000, root by build argument, no script)? A data mount
that is not writable would be found only in part, and the root build would
never give root up.

Why not plain B (start as root, chown the mount, drop)?
- Everyone would start as root, including the deployments that do not need it.
- The chown does not suit the one mount it would be for. hf-mount documents
  chown as "in-memory only, lost on unmount", so it would repeat over the
  whole bucket at every boot, and entries loaded later would have the mount's
  owner again. Whether chown works at all on the Space's idmapped mount could
  not be confirmed. So the script never changes ownership.

### What root runs

In a `HICHAT_RUN_UID=0` image one start can drop to uid 1000 and the next,
after a restart that keeps the container, can stay root, because uid 1000
decides whether its data directory is writable. So root must not run a file
that uid 1000 can write. With the server in `/app` it did: a uid 1000 process
replaced `/app/hichat-server`, made `/data/uploads` read-only for itself, and
`docker start` ran the replacement as uid 0. In `/usr/local/bin` the same
steps end with `Permission denied`, and root runs the original.

Outside `/data`, `/tmp`, `/var/tmp`, `/run/lock` and its home, uid 1000 can
write only `/app`. Root's server still has `/app` as its working directory,
where yt-dlp would read a `yt-dlp.conf`; all three yt-dlp command lines in
`src/music/metadata.rs` pass `--ignore-config`, which was checked to ignore
one there. **New yt-dlp calls (the music branch) need that flag too.**

Limit: a root server still works on data that uid 1000 controlled before
(links in the data directory or `/tmp`). That was not examined. It is no worse
than the Go image, which is always root.

What each design does to the findings: S6505 and S6506 do not depend on it.
For S6471, by the rule's public source (below):
- **A, and the design here:** cleared. The rule resolves the argument's
  default, 1000. It does not see that a build can pass 0.
- **B with `USER root`:** not cleared.
- **B without `USER`:** the newest source stays silent if a `RUN` calls
  `useradd` or `setpriv`. That is a heuristic; the image would still start as
  root.

## Hugging Face facts

| Fact | Source |
|---|---|
| "The container runs with user ID 1000" | https://huggingface.co/docs/hub/spaces-sdks-docker#permissions |
| Space Variables are passed as build args to a Docker Space; an `ARG` reads them | same page, "Buildtime" |
| `/data` is not available during the build, so no build step can fix its owner | same page, "Data Persistence" |
| Buckets are mounted into the container at run time, read-write by default | https://huggingface.co/docs/hub/spaces-storage |
| Dev Mode needs `/app` owned by uid 1000, a `CMD`, and bash, curl, wget, procps, git, git-lfs. Its example uses `USER 1000` | https://huggingface.co/docs/hub/spaces-dev-mode |
| On a Docker Space with a bucket at `/data`, uid 1000 cannot write: the mount is `idmapped,user_id=0,group_id=0,default_permissions`, seen as `65534:65534` mode 755. The Gradio twin, running as root, can write | one user's probe Space, last changed 2026-04-08, not HF documentation: https://huggingface.co/spaces/davanstrien/bucket-sqlite-probe-docker |
| A bucket at `/data` that could be read but not written was reproduced by HF staff, on ZeroGPU hardware only, so the mount may differ by hardware | forum thread, April 2026: https://discuss.huggingface.co/t/how-should-i-write-to-bucket-from-a-space/175123 |
| hf-mount sets `DefaultPermissions`; owner defaults to the mounting user, modes to 0755/0644; chown is in memory only | https://github.com/huggingface/hf-mount (README; `src/fuse.rs`, at d5d038e5) |

The probe agrees with this repository's own history (commit 5802c321: `mkdir
/data/uploads: permission denied` for a non-root user). So **expect the Space
to need `HICHAT_RUN_UID=0` and to stay root** until HF mounts buckets for uid
1000. From then on the same image drops to 1000 by itself.

Not confirmed:
- how the user's Space mounts `/data` today, and who owns it;
- that HF honours the image's `USER`. The docs say 1000; the Go image has no
  `USER` and, by commit 5802c321, runs as root;
- whether changing a Variable alone rebuilds the image;
- which version of the rules SonarCloud runs.

The rules were read in https://github.com/SonarSource/sonar-iac, under
`iac-extensions/docker/src/main/java/org/sonar/iac/docker/checks`; no scan was
run. S6471 is `PrivilegedUserCheck.java`, at 56b90847. S6505
(`PackageInstallationScriptExecutionCheck.java`) and S6506
(`ClearTextProtocolDowngradeCheck.java`) are no longer in that tree, but are
in every release tag from 1.27.0.9518 to 1.42.0.14460, the newest one:
- **S6505:** reports `npm ci` unless it has `--ignore-scripts`. Expected to
  clear.
- **S6506:** 1.42.0.14460 reports a curl that follows redirects without
  `--proto '=https'`, and the rule's own compliant example is `curl --proto
  "=https" --tlsv1.2 -sSf -L`. Expected to clear. But by this source the old
  lines would not have been reported either: it needs an argument that starts
  with `https`, and theirs starts with the shell variable `${BASE}`. (1.29.0
  also knows only a separate `-L`, not `-fsSL`.) So SonarCloud seems to run a
  version that is not public, and only its next scan settles this one.

## How each claim was checked

Docker Desktop on Windows, linux/amd64, own PostgreSQL 18.6 container with
verify-full mutual TLS. Everything below was run again on a4a12c16, which
moved the server out of `/app`, from an LF `git archive` of that commit. The user is read from `/proc/1/status`. Health checks
ran with `--health-start-interval 3s` to shorten the wait.

- **npm:** the `frontend` stage built with and without the flag. All 241 files
  of `client/dist` have the same sha256.
- **yt-dlp:** the build log has both curl calls with the new flags, then
  `/usr/local/bin/yt-dlp: OK` from the checksum check.
- **Replacing the server:** the steps under "What root runs", on the root
  image before and after the move. After it: `mv: cannot move ... Permission
  denied` for the server and the start script, then uid 0 with the same sha256.
- **Default image, fresh named volume:** PID 1 is `hichat-server`, uid and gid
  1000, no effective capabilities; healthy; `/api/health` answers `status ok`,
  `database true`; `/` serves the client; an avatar upload answers 200 and its
  file belongs to 1000; `docker stop` exits 0.
- **Tools as uid 1000:** yt-dlp 2026.10.21, ffmpeg 5.1.9, deno 2.9.8, hf
  1.26.0 and sqlite3 3.40.1 answer. ffmpeg encodes Opus, deno runs a script,
  yt-dlp finds deno. The Go helpers start (without their settings,
  `hichat-media-exec` and `hichat-music-worker` end with their own error).
- **Children:** the backup cycle ran a stand-in `hf` that records its caller:
  `child hf sync /data/uploads uid=1000 HOME=/home/hichat`. yt-dlp and ffmpeg
  were not started by the server itself; they inherit the same user.
- **Mounts** (bind mounts inside the Linux VM, `volume-nocopy`; without it
  Docker gives an empty volume the image's owner, which hides the case):

| Mount | Default image | `HICHAT_RUN_UID=0` |
|---|---|---|
| root-owned, empty | exit 1, `cannot create /data/uploads (Permission denied)` | healthy, uid 0, warning |
| root-owned, with files | exit 1, `cannot create a file in /data/uploads (Permission denied)` | healthy, uid 0, warning |
| owned by 1000 | healthy, uid 1000 | healthy, dropped to 1000, `HOME=/home/hichat`, no_new_privs |
| read-only | exit 1, `(Read-only file system)` | exit 1, same reason |
| one root-owned subdirectory | exit 1, names it | healthy, uid 0, warning |
| one root file, mode 0600 | exit 1, names it | healthy, uid 0, warning |
| root-owned `lost+found` beside the data | healthy | healthy, dropped to 1000 |
| `uploads` a symlink to a clean directory | healthy | healthy, dropped to 1000 |
| `uploads` or `exports` a symlink, one root-owned subdirectory in the target | exit 1, names it | healthy, uid 0, warning |
| read-only mount below `uploads` | exit 1, names it, `(Read-only file system)` | healthy, uid 0, warning |

  In the case expected on the Space (root build, root-owned tree with a file
  from before), the server as uid 0 also took avatar uploads, served the old
  file to its user, and deleted it when a new avatar replaced it.

  Also: `UPLOAD_DIR` with a space works; without the SETUID and SETGID
  capabilities the root image stays root with the warning.

Not run: a real bucket mount or any FUSE mount, Dev Mode, linux/arm64, real
music playback, a real backup upload, shellcheck, a SonarCloud scan.

At the merge with `server/w13-linux-run-settle`:
`crates/server/tools/linux-run/setup.sh:39` copies `/app/hichat-server` out of
both images. For the Rust image the path is now
`/usr/local/bin/hichat-server`.

## Cutover checks on the real Space (the owner's)

1. Done: the server takes the three PostgreSQL PEM secrets (`w13-pg-pem.md`,
   tested by `contract/parity/pg-pem.mjs` and with the image). Still to look
   at, once, without printing any of it:
   - `DATABASE_URL` has none of the settings marked "refused" in that note.
     `?sslmode=verify-full` alone is right.
   - The client certificate is X.509 v3 and its key RSA 2048, 3072 or 4096,
     P-256, P-384 or Ed25519; neither the server's key nor the CA's is P-521.
     What `deploy/infra/bootstrap-postgres.sh` makes is right:
     `openssl x509 -in client.crt -noout -text | grep -E 'Version|Public-Key'`.
   - **Decision:** the Rust server also trusts the public authorities for the
     database connection, Go only the given CA. Accept it in writing, or carry
     a patched sqlx-core.
2. Set `HICHAT_RUN_UID=0` as a Space **Variable** (not a Secret) before the
   build, and see in the build log that it was used.
3. The Space builds a file named `Dockerfile`. If `Dockerfile.rust` is renamed
   to that, `Dockerfile.rust.dockerignore` must become
   `Dockerfile.dockerignore`; the plain `.dockerignore` excludes `deploy`, and
   the `COPY` of the start script would fail.
4. Read the first `hichat-start:` line: "dropping to it" means uid 1000,
   "WARNING: running as root" means root. `FATAL` means that nothing started.
5. In a shell on the Space: `grep ^Uid /proc/1/status` (in Dev Mode the server
   is not PID 1: use `pgrep hichat-server`), `ls -lan` on the configured
   `UPLOAD_DIR` and `DATA_EXPORT_DIR` (`cmd/migrate-uploads` moves uploads to
   `/datav2`, so they may not be under `/data`), and `grep data
   /proc/self/mountinfo`. Keep the output; it settles the open points above.
6. Upload a file; open and delete one that is older than the cutover; request
   a data export. Restart the Space and repeat.
7. Play a track, and let one backup cycle run if backups are enabled.
8. Roll back to the Go image once and check that it can write to the same data.
9. Later, if the first line says "dropping to it", the Variable can be removed.

For a self-hosted volume that a root container filled: `docker run --rm --user
0 -v <volume>:/data --entrypoint chown <image> -R 1000:1000 /data`, once.
