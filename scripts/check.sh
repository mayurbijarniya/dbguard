#!/bin/sh
# Checks everything that can be checked on this Mac. Stops nothing and changes
# nothing outside ./target. Every suite runs, also after one has failed.
#
#   --quick   without the suites that start database servers
#
# The full run needs PostgreSQL, MySQL, MariaDB and MongoDB installed. SQL
# Server, Prisma, Drizzle and real agents have their own instructions, at the
# top or the end of their files in crates/dbguard-connectors/tests.
set -u
cd "$(dirname "$0")/.."
quick=
for option in "$@"; do
  case "$option" in
    --quick) quick=1 ;;
    *) echo "Unknown option: $option" >&2; exit 2 ;;
  esac
done
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
failed=

# step NAME COMMAND...: shows only the end of the output, and only on failure.
step() {
  name=$1; shift
  if "$@" >"$logs/$name" 2>&1; then
    echo "ok       $name"
  else
    echo "FAILED   $name"; tail -40 "$logs/$name"; failed="$failed $name"
  fi
}
# The same, but reported by `collect`, so that several can run at once.
later() {
  name=$1; shift
  { "$@" >"$logs/$name" 2>&1; echo $? >"$logs/$name.end"; } &
}
collect() {
  wait
  for name in "$@"; do
    if [ "$(cat "$logs/$name.end" 2>/dev/null)" = 0 ]; then
      echo "ok       $name"
    else
      echo "FAILED   $name"; tail -40 "$logs/$name"; failed="$failed $name"
    fi
  done
}
db() { cargo test -q -p dbguard-connectors "$@" -- --test-threads=3; }

# The app looks for its agent program, also when it is only checked.
made=
if [ ! -d dist ]; then made=1; mkdir dist; fi
step format cargo fmt --all -- --check
step lint cargo clippy --workspace --all-targets -- -D warnings
step types npx tsc --noEmit
step screens npx vitest run
step core cargo test -q -p dbguard-core -p dbguard-app -p dbguard-mcp
step connectors cargo test -q -p dbguard-connectors --no-run
if [ -n "$made" ]; then rmdir dist; fi

later sqlite db --lib --test sqlite --test protection --test robust --test reach --test tunnel
collect sqlite
if [ -z "$quick" ]; then
  # Two at a time, because each one starts several servers.
  later postgres db --test postgres --test online
  later mysql db --test mysql
  collect postgres mysql
  if command -v mongod >/dev/null; then
    later mongodb db --test mongodb
  else
    echo "skipped  mongodb: brew tap mongodb/brew && brew trust mongodb/brew && brew install mongodb-community"
  fi
  later migrations db --test migrations
  if command -v mongod >/dev/null; then collect migrations mongodb; else collect migrations; fi
fi

step npm-audit npm audit --audit-level=moderate
if command -v cargo-audit >/dev/null; then
  step cargo-audit cargo audit
else
  echo "skipped  cargo-audit: cargo install cargo-audit"
fi
if [ -n "$failed" ]; then echo; echo "Failed:$failed"; exit 1; fi
echo; echo "Everything that ran has passed."
