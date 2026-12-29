#!/bin/sh
# Measures DBGuard with made-up data and writes the numbers to docs/benchmarks.json.
# docs/BENCHMARKS.md explains them. Close other programs first, and plug in a
# laptop. It takes about half an hour for all databases.
#
#   ./scripts/benchmark.sh                    SQLite, PostgreSQL, MySQL, MariaDB
#   ./scripts/benchmark.sh mongodb            needs mongod, installed or on the PATH
#   ./scripts/benchmark.sh sqlserver          needs a server, for example in a container:
#
#     container run -d --name dbguard-mssql -m 2g -p 127.0.0.1:14333:1433 \
#       -e ACCEPT_EULA=1 -e MSSQL_SA_PASSWORD='Test-pass-123' \
#       mcr.microsoft.com/azure-sql-edge:latest
#     export BENCH_SQLSERVER_PASSWORD='Test-pass-123'
#
# It never touches DBGuard's own data or your databases. Every database that it
# measures is new, in a temporary folder, and is deleted at the end.
set -eu
cd "$(dirname "$0")/.."
if [ $# -eq 0 ]; then set -- sqlite postgres mysql mariadb; fi
cargo build --release -p dbguard-connectors --example benchmark
for kind in "$@"; do
  case "$kind" in
    sqlite) sizes=1000,10000,100000,1000000,5000000 cases=40 ;;
    sqlserver) sizes=1000,10000 cases=10 ;;
    *) sizes=1000,10000,100000,1000000 cases=5 ;;
  esac
  ./target/release/examples/benchmark docs/benchmarks.json "$kind" "$sizes" "$cases"
done
