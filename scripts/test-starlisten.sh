#!/usr/bin/env bash
# Linux only. Run from a staramp checkout beside starlisten, with cached flakes.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ ${1:-} != --cluster ]]; then
    shell=(nix develop --offline --no-write-lock-file --option builders '')
    tests=$("${shell[@]}" -c cargo test --frozen --bin staramp --no-run --message-format=json |
        python3 -c 'import json, sys
for line in sys.stdin:
    if not line.startswith("{"): continue
    event = json.loads(line)
    if event.get("message", {}).get("level") == "error": print(event["message"]["rendered"], file=sys.stderr)
    if event.get("executable") and event["target"]["name"] == "staramp":
        print(event["executable"])')
    [[ -x $tests ]]
    script=$PWD/scripts/test-starlisten.sh
    cd ../starlisten
    "${shell[@]}" -c cargo build --frozen --bin starlisten-service
    exec unshare --user --map-current-user --keep-caps --net bash -ec '
        ip link set lo up
        exec "$@"' bash "${shell[@]}" -c bash -c '
        exec env -i PATH="$PATH" LC_ALL=C bash "$@"' bash "$script" --cluster "$tests"
fi

cd ../starlisten
umask 077
tmp=$(mktemp -d /tmp/starlisten.XXXXXXXX)
export STARLISTEN_FIXTURE="$tmp" HOME="$tmp" PGHOST="$tmp" PGDATA="$tmp/data"
export PGDATABASE=starlisten_test PGUSER=starlisten_ci
cleanup() {
    if [[ -n ${server:-} ]]; then
        kill "$server" || true
        wait "$server" || true
    fi
    if [[ -f $PGDATA/postmaster.pid ]]; then
        pg_ctl -m immediate -w stop >/dev/null || return 1
    fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT
initdb --no-sync -E UTF8 -U "$PGUSER" --auth-local=trust --auth-host=reject >/dev/null
pg_ctl -l "$tmp/postgres.log" -w start -o "-c listen_addresses= -c unix_socket_directories=$tmp" >/dev/null
createdb "$PGDATABASE"
migrations/apply >/dev/null
service=target/debug/starlisten-service
"$service" init-owner >/dev/null
"$service" issue 20000000-0000-4000-8000-000000000001 write | cut -d' ' -f2 >"$tmp/device"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 1 \
    -subj /CN=localhost -addext subjectAltName=IP:127.0.0.1 -addext basicConstraints=critical,CA:FALSE \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>"$tmp/tls.log"
"$service" serve "$tmp/cert.pem" "$tmp/key.pem" &
server=$!
for i in {1..100}; do
    if grep -q "0100007F:20FB .* 0A " /proc/net/tcp; then break; fi
    sleep .05
done
"$2" --ignored --exact activity::delivery::tests::service_replay_after_lost_acknowledgement
[[ $(psql -XAtc 'SELECT count(*) FROM starlisten.listens') == 3 ]]
[[ $(psql -XAtc 'SELECT count(*) FROM starlisten.now_playing') == 0 ]]
echo "Three durable listens after replay, zero active sessions"
