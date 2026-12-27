#!/usr/bin/env bash
# Try knowledge-scout on the public sample cards: build ks inside this repository, start a Redis of its own, index
# examples/sample-data, search it once and score the sample questions.
#   bash scripts/quickstart.sh          run (safe to run again)
#   bash scripts/quickstart.sh --down   stop that Redis; the data stays
# It does not touch .env, the ks-redis container and its data, or an installed ks.
set -u
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)" || exit 1
name=ks-quickstart-redis
project=ks-quickstart
dir="$root/.ks-data/quickstart"
envf="$dir/redis.env"
die() { echo "quickstart: $*" >&2; exit 1; }
step() { printf '\n== %s\n' "$*"; }
random_hex() { od -An -N24 -tx1 /dev/urandom | tr -d ' \n'; }

[ $# -le 1 ] && case "${1:-}" in ''|--down) true ;; *) false ;; esac || die "usage: bash scripts/quickstart.sh [--down]"

# Settings of the calling shell would win over the env file written below and could point at another Redis.
unset KS_REDIS_URL KS_REDIS_HOST KS_REDIS_PORT KS_REDIS_PASSWORD KS_REDIS_CONTAINER KS_REDIS_DATA KS_KEY_PREFIX KS_EMBED_URL CARGO_BUILD_TARGET

command -v docker >/dev/null 2>&1 || die "install Docker with the Compose plugin: https://docs.docker.com/get-docker/"
docker compose version >/dev/null 2>&1 || die "install the Docker Compose plugin ('docker compose'): https://docs.docker.com/compose/install/"
docker info >/dev/null 2>&1 || die "Docker is not running, or this user may not use it: start Docker and run this again"
[ "${1:-}" = --down ] || command -v cargo >/dev/null 2>&1 || die "install Rust (cargo) with rustup: https://rustup.rs"

# A container with our name is ours only when this script started it from this folder; any other one is left alone.
found="$(docker ps -a -q --filter "name=^/$name\$")" || die "cannot list the containers"
if [ -n "$found" ]; then
  owner="$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}|{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$name")"
  [ "$owner" = "$project|$root" ] || die "a container named $name was not started from this folder, so it is left alone (see: docker inspect $name)"
fi

if [ "${1:-}" = --down ]; then
  [ -n "$found" ] || { echo "quickstart: nothing to stop"; exit 0; }
  docker stop "$name" >/dev/null || die "could not stop $name"
  echo "quickstart: stopped $name. Nothing was deleted."
  echo "  index data and password:  $dir"
  echo "  remove the container:     docker rm $name"
  exit 0
fi

step "1/4 Building ks inside this repository (not installed; the first build compiles every dependency)"
(cd "$root" && cargo build --release --locked -p ks-cli --target-dir "$root/target") || die "the build failed; see the messages above"
ks="$root/target/release/ks"

step "2/4 Starting a Redis of its own ($name)"
mkdir -p "$dir/redis" || die "cannot create $dir (if Docker created .ks-data as root earlier, change its owner)"
password="" port="" running=false
if [ -f "$envf" ]; then
  password="$(sed -n 's/^KS_REDIS_PASSWORD=//p' "$envf")"
  port="$(sed -n 's/^KS_REDIS_PORT=//p' "$envf")"
fi
[ -n "$password" ] || password=$(random_hex)
[ ${#password} -ge 32 ] || die "could not make a password"
[ -z "$found" ] || running="$(docker inspect -f '{{.State.Running}}' "$name")"
# While our own Redis runs it keeps its port. Otherwise take one nobody listens on: the saved one first, never 6379.
if [ "$running" != true ] || [ -z "$port" ]; then
  saved="$port" port=""
  for p in $saved $(seq 6399 6418); do
    (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null || { port="$p"; break; }
  done
  [ -n "$port" ] || die "ports 6399 to 6418 are all in use; free one and run this again"
fi
# The password goes only into this 0600 file and the environment (printf is a shell builtin: no process arguments).
(
  umask 077
  : > "$envf" && chmod 600 "$envf" && printf '%s\n' \
    "# written by scripts/quickstart.sh; holds a password" \
    "KS_REDIS_PASSWORD=$password" \
    "KS_REDIS_PORT=$port" \
    "KS_REDIS_URL=redis://:$password@127.0.0.1:$port" \
    "KS_REDIS_CONTAINER=$name" \
    "KS_REDIS_DATA=./.ks-data/quickstart/redis" > "$envf"
) || die "cannot write $envf"
docker compose --project-directory "$root" -f "$root/docker-compose.yml" -p "$project" --env-file "$envf" up -d --wait \
  || die "Redis did not start; see the messages above"
# The index is rebuilt below: make sure the port really leads to the container started here.
[ "$(docker port "$name" 6379)" = "127.0.0.1:$port" ] || die "$name does not publish 127.0.0.1:$port; nothing was indexed"
export KS_REDIS_URL="redis://:$password@127.0.0.1:$port"

step "3/4 Indexing the sample cards (examples/sample-data)"
data="$root/examples/sample-data"
"$ks" card validate --data "$data" >/dev/null || die "the sample cards did not pass validation"
"$ks" index rebuild --data "$data" >/dev/null || die "indexing failed"

step "4/4 One question, then the score of the sample questions"
question="retry a flaky remote call without overloading the service"
printf '[{"qid":"q","query":"%s","terms":["retry","backoff","circuit-breaker","reliability"]}]\n' "$question" > "$dir/question.json"
"$ks" search --data "$data" --vocab "$data/vocab/terms.json" --queries "$dir/question.json" --out "$dir/answer.json" --limit 3 \
  || die "the search failed"
printf 'Question: %s\n' "$question"
# `ks search` writes pretty-printed JSON, one key per line.
awk '
  function value() { sub(/^[^:]*: "/, ""); sub(/",?$/, ""); gsub(/\\"/, "\""); return $0 }
  /"card_key": "/ { url = value(); terms = ""; next }
  /"title": "/ { title = value(); next }
  /"matched_terms": \[$/ { list = 1; next }
  list && /\]/ { list = 0; next }
  list { gsub(/[ ",]/, ""); terms = terms (terms == "" ? "" : ", ") $0; next }
  /"rank": / { gsub(/[^0-9]/, ""); printf "\n  %s. %s\n     %s\n     matched: %s\n", $0, title, url, terms }
' "$dir/answer.json"

printf '\nks eval on the sample questions, compared with the committed baseline:\n\n'
report="$("$ks" eval --golden "$data/queries.json" --data "$data" --baseline "$data/baseline.json" --tolerance 0.02)" \
  || { printf '%s\n' "$report"; die "ks eval did not pass against the committed baseline"; }
printf '%s\n' "$report" | awk '/^by query type/ { exit } { print }'

cat <<EOF
Done. $name keeps running on 127.0.0.1:$port until you stop it.
The sample cards are summaries written in Korean; each one names its public source.
Its password and Redis URL are in .ks-data/quickstart/redis.env (mode 0600). ks is target/release/ks.
Next:
  your own cards   docs/INSTALL.md, "3. Card data directory and index"
  Claude Code      docs/INSTALL.md, "4. Install the Claude Code plugin"
  new articles     docs/INSTALL.md, "Discovery (optional)", and docs/collect.md
  stop             bash scripts/quickstart.sh --down
EOF
