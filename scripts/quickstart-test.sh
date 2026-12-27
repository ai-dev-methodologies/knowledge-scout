# Self-test of scripts/quickstart.sh. Starts no container and builds nothing: `docker` and `cargo` are shell functions
# here, and the "built" ks is a link to bash that runs the stand-in files card, index, search and eval (so no script with
# a #! line is executed). Needs `nc` for a listener on a taken port. Run: bash scripts/quickstart-test.sh
set -u
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/ks-quickstart.XXXXXX")" || exit 1
tmp="$(cd "$tmp" && pwd -P)"
listener=""
stop_listener() { [ -z "$listener" ] || { kill "$listener" 2>/dev/null; wait "$listener" 2>/dev/null; listener=""; }; }
trap 'stop_listener; rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { local name="$1"; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }

docker() {
  printf 'docker %s\n' "$*" >> "$STATE/argv"
  case "$1" in
    info) [ ! -e "$STATE/daemon-down" ] ;;
    ps) local n="${5#name=^/}"; n="${n%\$}"; [ ! -f "$STATE/$n.owner" ] || echo 0123abc ;;
    inspect) case "$3" in *Running*) cat "$STATE/$4.running" ;; *) cat "$STATE/$4.owner" ;; esac ;;
    port) echo "127.0.0.1:$(cat "$STATE/$2.port")" ;;
    stop) echo false > "$STATE/$2.running"; echo "$2" >> "$STATE/stopped" ;;
    compose)
      [ "$2" != version ] || return 0
      echo "${KS_REDIS_CONTAINER-}${KS_REDIS_PORT-}${KS_REDIS_PASSWORD-}${KS_REDIS_DATA-}${KS_REDIS_URL-}" >> "$STATE/compose-env"
      local envf="" dir="" n
      while [ $# -gt 0 ]; do case "$1" in --env-file) envf="$2" ;; --project-directory) dir="$2" ;; esac; shift; done
      n="$(sed -n 's/^KS_REDIS_CONTAINER=//p' "$envf")"
      echo "ks-quickstart|$dir" > "$STATE/$n.owner"
      echo true > "$STATE/$n.running"
      sed -n 's/^KS_REDIS_PORT=//p' "$envf" > "$STATE/$n.port" ;;
    *) echo "unexpected: docker $*" >&2; return 1 ;;
  esac
}
cargo() {
  printf 'cargo %s\n' "$*" >> "$STATE/argv"
  mkdir -p target/release && ln -sf "$BASH" target/release/ks
}
export -f docker cargo

# A throwaway clone: the script, the files it names and the stand-ins. $r is the clone, $STATE what the fakes saw.
new_clone() {
  r="$tmp/$1"
  export STATE="$tmp/$1.state"
  mkdir -p "$r/scripts" "$r/examples/sample-data" "$STATE"
  cp "$here/quickstart.sh" "$r/scripts/" 2>/dev/null
  printf 'KS_REDIS_PASSWORD=personal-sentinel\nKS_REDIS_PORT=6390\n' > "$r/.env"
  cp "$r/.env" "$tmp/$1.env-before"
  printf '%s\n' 'echo "card $*" >> "$STATE/argv"' > "$r/card"
  printf '%s\n' 'echo "index $*" >> "$STATE/argv"; echo "${KS_REDIS_URL-}|${KS_KEY_PREFIX-}" >> "$STATE/urls"' > "$r/index"
  cat > "$r/search" <<'STANDIN'
echo "search $*" >> "$STATE/argv"
while [ $# -gt 0 ]; do [ "$1" != --out ] || out="$2"; shift; done
cat > "$out" <<'JSON'
[
  {
    "qid": "q",
    "candidates": [
      {
        "card_key": "https://example.org/first",
        "path": null,
        "title": "First \"quoted\" card: retry",
        "matched_terms": [
          "retry",
          "backoff"
        ],
        "text_hits": [],
        "rank": 1
      },
      {
        "card_key": "https://example.org/second",
        "path": null,
        "title": "Second card",
        "matched_terms": [],
        "text_hits": [],
        "rank": 2
      }
    ]
  }
]
JSON
STANDIN
  printf '%s\n' 'echo "eval $*" >> "$STATE/argv"; printf "macro average\n  mrr 0.9500\n\nby query type\n  per-type-row\n"; [ ! -e "$STATE/eval-fails" ]' > "$r/eval"
}
# run the quickstart of the current clone; output in $STATE/out, exit code returned
run() { (cd "$r" && "$BASH" scripts/quickstart.sh "$@") > "$STATE/out" 2>&1; }
saved() { sed -n "s/^$1=//p" "$r/.ks-data/quickstart/redis.env"; }
said() { grep -qF -- "$1" "$STATE/out"; }
one_line() { [ "$(wc -l < "$STATE/out" | tr -d ' ')" = 1 ]; }
untouched() { [ ! -e "$r/.ks-data" ] && ! grep -Eq '^(cargo|docker compose .* up)' "$STATE/argv" 2>/dev/null; }
busy() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
listen() {
  stop_listener
  nc -l -k 127.0.0.1 "$1" < /dev/null > /dev/null 2>&1 &
  listener=$!
  local i
  for i in 1 2 3 4 5 6 7 8 9 10; do busy "$1" && return 0; sleep 0.2; done
  return 1
}

# 1. a missing tool: one line that says what to install, and nothing is made
mkdir "$tmp/bin"
ln -s "$(command -v dirname)" "$tmp/bin/dirname"
new_clone missing
(cd "$r" && unset -f docker cargo && PATH="$tmp/bin" "$BASH" scripts/quickstart.sh) > "$STATE/out" 2>&1; rc=$?
check "no docker: one line naming Docker" eval '[ $rc -ne 0 ] && one_line && said "docs.docker.com" && untouched'
(cd "$r" && unset -f cargo && PATH="$tmp/bin" "$BASH" scripts/quickstart.sh) > "$STATE/out" 2>&1; rc=$?
check "no cargo: one line naming rustup" eval '[ $rc -ne 0 ] && one_line && said "rustup.rs" && untouched'
: > "$STATE/daemon-down"
run; rc=$?
check "docker not running: one line" eval '[ $rc -ne 0 ] && one_line && said "not running" && untouched'
command rm "$STATE/daemon-down"
run --purge; rc=$?
check "unknown argument: usage, nothing done" eval '[ $rc -ne 0 ] && said "usage:" && untouched'

# 2. first run, with a shell that already points at the personal instance
new_clone fresh
(export KS_REDIS_URL=redis://:personal-sentinel@127.0.0.1:6390 KS_REDIS_PORT=6390 KS_REDIS_PASSWORD=personal-sentinel \
   KS_REDIS_CONTAINER=ks-redis KS_REDIS_DATA=/personal KS_KEY_PREFIX=personal:; run); rc=$?
check "first run succeeds" test $rc -eq 0
pw="$(saved KS_REDIS_PASSWORD)"; port="$(saved KS_REDIS_PORT)"
check ".env is left as it was" cmp -s "$r/.env" "$tmp/fresh.env-before"
check "the password is new and long" eval '[ ${#pw} -ge 32 ] && [ "$pw" != personal-sentinel ]'
check "the port is not 6379, 6390 or 6391" eval '[ "$port" -ge 6399 ] && [ "$port" -le 6418 ]'
check "shell settings do not reach compose" eval '[ -s "$STATE/compose-env" ] && ! grep -q . "$STATE/compose-env"'
check "compose uses its own project" grep -q '^docker compose .* -p ks-quickstart ' "$STATE/argv"
check "ks talks to the quickstart Redis only" eval '[ "$(cat "$STATE/urls")" = "redis://:$pw@127.0.0.1:$port|" ]'
check "ks is built here, not installed" eval 'grep -q "^cargo build --release --locked -p ks-cli" "$STATE/argv" && ! grep -q "^cargo install" "$STATE/argv"'
check "password file mode 0600" eval '[ "$(ls -l "$r/.ks-data/quickstart/redis.env" | cut -c1-10)" = -rw------- ]'
check "password not printed, not in an argument" eval '! grep -qF "$pw" "$STATE/out" "$STATE/argv"'
check "search results are readable" eval 'said "1. First \"quoted\" card: retry" && said "https://example.org/first" && said "retry, backoff" && said "2. Second card"'
check "eval shows the macro average only" eval 'said "mrr 0.9500" && ! said per-type-row'
check "next steps and --down are named" eval 'said "docs/INSTALL.md" && said "quickstart.sh --down"'

# 3. again, while its own Redis is up and holds the port
check "a listener for the saved port" listen "$port"
run; rc=$?
check "second run succeeds with the same password and port" eval '[ $rc -eq 0 ] && [ "$(saved KS_REDIS_PASSWORD)" = "$pw" ] && [ "$(saved KS_REDIS_PORT)" = "$port" ]'

# 4. its Redis is stopped and something else took the port
echo false > "$STATE/ks-quickstart-redis.running"
run; rc=$?
check "a taken saved port: another one is picked" eval '[ $rc -eq 0 ] && [ "$(saved KS_REDIS_PORT)" != "$port" ] && [ "$(saved KS_REDIS_PASSWORD)" = "$pw" ]'
stop_listener

# 5. first run with the first choice taken
new_clone taken
check "a listener on 6399" listen 6399
run; rc=$?
check "port 6399 taken: another one is picked" eval '[ $rc -eq 0 ] && [ "$(saved KS_REDIS_PORT)" != 6399 ]'
stop_listener

# 6. --down stops its own container and nothing else
for n in ks-redis; do echo "knowledge-scout|$r" > "$STATE/$n.owner"; echo true > "$STATE/$n.running"; done
run --down; rc=$?
check "--down stops the quickstart Redis only" eval '[ $rc -eq 0 ] && [ "$(cat "$STATE/stopped")" = ks-quickstart-redis ] && [ "$(cat "$STATE/ks-redis.running")" = true ]'
check "--down deletes nothing and says where the data is" eval '[ -s "$r/.ks-data/quickstart/redis.env" ] && said ".ks-data/quickstart" && ! grep -Eq "^docker (rm|compose .* down|volume)" "$STATE/argv"'
new_clone never
run --down; rc=$?
check "--down with nothing started" eval '[ $rc -eq 0 ] && said "nothing to stop" && [ ! -e "$STATE/stopped" ]'

# 7. the name belongs to somebody else: neither run nor --down touches it
new_clone other
echo "ks-quickstart|$tmp/another-clone" > "$STATE/ks-quickstart-redis.owner"
echo true > "$STATE/ks-quickstart-redis.running"
run; rc=$?
check "another folder's container: run refused" eval '[ $rc -ne 0 ] && said "left alone" && ! grep -Eq "^docker compose .* up" "$STATE/argv" && [ ! -e "$r/.ks-data" ]'
run --down; rc=$?
check "another folder's container: --down refused" eval '[ $rc -ne 0 ] && [ ! -e "$STATE/stopped" ]'

# 8. a result below the baseline fails the run
new_clone worse
: > "$STATE/eval-fails"
run; rc=$?
check "eval failure fails the run" eval '[ $rc -ne 0 ] && said "baseline" && said per-type-row'

[ $fail -eq 0 ] && echo "quickstart-test: all ok" || { echo "quickstart-test: FAILED"; exit 1; }
