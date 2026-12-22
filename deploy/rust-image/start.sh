#!/bin/sh
# Start-up of the Rust image (Dockerfile.rust): checks that the server's data
# directories can be written, settles the user, then replaces itself with the
# command it is given. crates/server/parity-notes/w13-image.md has the reasons.
#
# Started as a non-root user (the image default, uid 1000):
#   the directories are usable -> run the command; otherwise -> exit 1.
# Started as root (built with HICHAT_RUN_UID=0, or `docker run --user 0`):
#   usable by uid 1000 -> drop to it; only by root -> stay root and say so;
#   by neither -> exit 1.
# Ownership is never changed here: a storage-bucket mount forgets a chown, and
# someone's data volume is theirs to change.
set -u

APP_UID=1000
CHECK_SECONDS=30

# Fails with the reason when the directories cannot be used. Runs in its own
# process, so that root can ask the question as uid 1000. The test is a real
# create and delete: permission bits alone say nothing about a read-only or
# remapped mount. The walk then finds what the create cannot see, such as one
# subdirectory or file an earlier root server left behind.
# shellcheck disable=SC2016 # expanded by the inner shell
CHECK='
limit=$1; shift
for dir in "$@"; do
  err=$(mkdir -p -- "$dir" 2>&1) || { echo "cannot create $dir (${err##*: })"; exit 1; }
  probe=$(mktemp "$dir/.hichat-write-check.XXXXXX" 2>&1) || { echo "cannot create a file in $dir (${probe##*: })"; exit 1; }
  rm -f -- "$probe" || { echo "cannot delete a file in $dir"; exit 1; }
  [ "$limit" -gt 0 ] || continue
  bad=$(timeout "$limit" find "$dir" \( -type d ! \( -writable -executable \) -o ! -type l ! -readable \) -print -quit 2>/dev/null)
  status=$?
  if [ -n "$bad" ]; then echo "no access to $bad"; exit 1; fi
  [ "$status" -ne 124 ] || echo "looked through $dir for $limit s, the rest is unchecked"
done
'

log() { echo "hichat-start: $*" >&2; }

# The directories the server writes. An empty value is left to the server,
# which has its own answer for it.
dirs() {
  for dir in "${UPLOAD_DIR-./data/uploads}" "${DATA_EXPORT_DIR:-./data/exports}"; do
    [ -z "$dir" ] || printf '%s\n' "$dir"
  done
}

# check [command prefix...]: runs CHECK as that prefix's user, leaving its
# output (one line) in $why.
check() {
  # One directory a line: a path with spaces stays one argument.
  old_ifs=$IFS
  IFS='
'
  set -f
  # shellcheck disable=SC2046
  set -- "$@" sh -c "$CHECK" sh "$CHECK_SECONDS" $(dirs)
  set +f
  IFS=$old_ifs
  why=$("$@" 2>&1)
  status=$?
  why=$(printf '%s' "$why" | tr '\n' ' ')
  return "$status"
}

uid=$(id -u)
if [ "$uid" -ne 0 ]; then
  if ! check; then
    log "FATAL: uid $uid cannot use the data directory: $why. Make it writable for that user (once: chown -R $uid <data directory>), or, where the mount belongs to root (a Hugging Face storage bucket), build with HICHAT_RUN_UID=0."
    exit 1
  fi
  [ -z "$why" ] || log "note: $why"
else
  if check setpriv --reuid "$APP_UID" --regid "$APP_UID" --clear-groups --no-new-privs; then
    [ -z "$why" ] || log "note: $why"
    log "started as root; uid $APP_UID can use the data directory, dropping to it"
    # setpriv keeps the environment, root's HOME included.
    export HOME=/home/hichat USER=hichat LOGNAME=hichat
    exec setpriv --reuid "$APP_UID" --regid "$APP_UID" --clear-groups --no-new-privs "$@"
  fi
  app_why=$why
  # Root is the last resort: only the write counts, and a walk over a whole
  # storage bucket at every boot would tell nothing more.
  CHECK_SECONDS=0
  if ! check; then
    log "FATAL: root cannot use the data directory: $why"
    exit 1
  fi
  log "WARNING: running as root, because uid $APP_UID cannot use the data directory: $app_why"
fi

# hf, yt-dlp and deno keep caches under HOME; an arbitrary `--user` has none.
if [ ! -w "${HOME:-/}" ]; then
  export HOME=/tmp
fi
exec "$@"
