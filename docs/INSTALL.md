# Installation and setup

[README](../README.md) | English | [한국어](ko/INSTALL.md)

Supported platforms: developed and used in practice on macOS. On Linux the full test suite passes in CI (ubuntu), and the search server (`ks mcp serve`) runs in practice; browser collection there has not been verified. Windows is not supported.

This page is for the operator, who holds the cards. If someone gave you an address and a key to search their cards, you need none of it: see [REMOTE-MCP](REMOTE-MCP.md#user-connect-with-the-key).

## Try it right away

With [Docker](https://docs.docker.com/get-docker/) (with Compose) running and [Rust](https://rustup.rs) installed:

```bash
git clone https://github.com/ai-dev-methodologies/knowledge-scout
cd knowledge-scout
bash scripts/quickstart.sh
```

The script builds `ks` inside the repository, starts a Redis of its own with a new password, indexes the public sample cards (written in Korean), shows three cards for one question and scores the sample questions with `ks eval`. It does not touch `.env`, the `ks-redis` container of step 1 or an installed `ks`, and you can run it again.

Its container, `ks-quickstart-redis`, listens on 127.0.0.1 (a port from 6399 to 6418) and keeps running until you stop it. Only the clone that started it can run or stop it through the script.

```bash
bash scripts/quickstart.sh --down   # stops that container and deletes nothing
docker rm ks-quickstart-redis       # optional: removes the stopped container
```

The password and the Redis URL are in `.ks-data/quickstart/redis.env` (mode 0600), which is not committed to git.

The steps below set up your own pool and do not depend on this trial. Run them at the root of the cloned repository. You need Docker with Compose and Rust, and for step 4 Claude Code (`jq` too, if you configure it from the shell).

## 1. Redis

The search index lives in Redis. Create a `.env` file at the repository root containing `KS_REDIS_PASSWORD=<password>` (to change the port, also set `KS_REDIS_PORT`; the default is 6379), then start Redis. `.env` is not committed to git, so the password never goes into the repository. The first line below writes one with a random password and leaves an existing `.env` as it is.

```bash
[ -e .env ] || ( umask 077; printf 'KS_REDIS_PASSWORD=%s\n' "$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')" > .env )
docker compose up -d --wait   # returns when Redis is ready
```

If you changed the port, use that number wherever `6379` appears below.

## 2. Install `ks`

The plugin does not bundle the `ks` executable, so install it first.

```bash
cargo install --locked --git https://github.com/ai-dev-methodologies/knowledge-scout --tag v0.4.0 ks-cli
# or, from a cloned repository (main also searches long summaries and takes English cards, which 0.4.0 does not)
cargo install --locked --path crates/ks-cli
```

The installed executable is `ks`. Find its path with `command -v ks` (usually `~/.cargo/bin/ks`; if it prints nothing, add `~/.cargo/bin` to your `PATH`). You enter this path when you install the plugin.

## 3. Card data directory and index

Cards and the vocabulary file live in a private directory (`<data>`) outside this repository.

```
<data>/
├── cards/<topic>/<id>.md    # one card = one file
└── vocab/terms.yaml         # vocabulary (terms.yml and terms.json also work)
```

`examples/sample-data` is laid out this way and shows both file formats. To add cards of your own, use `/ks:add` (step 4). A card is written in Korean or English, in the language you search in; release 0.4.0 takes Korean only, so English cards need `ks` from `main` (step 2). In a Korean card every item under `problems` contains Hangul and has at most 40 characters. In an English card every item contains Latin letters and has at most 80, and `problems`, summary and limits have no Hangul. Otherwise `ks card validate` rejects the card. The sample cards are Korean.

A rebuild replaces the index that the Redis already holds, so use a Redis that holds no other index.

```bash
ks card validate --data <data>      # validate card format
( set -a; . ./.env; set +a; ks index rebuild --data <data> )   # rebuild the Redis index
```

`.env` is loaded only inside a subshell, so the password does not remain in the environment of your interactive shell.

You can also set `KS_REDIS_URL` directly (for example `redis://:<password>@127.0.0.1:6379`). When cards or the vocabulary change, the index must be rebuilt; until then, search stops with an error that points to the rebuild command.

### Long summaries and meaning search (optional)

Without this part, the search goes by the cards and their words only.

A long summary is one more file per card, `<data>/long/<first 2 characters of the id>/<id>.md`: front matter (`schema: long-v1`, `id`, `source_sha256`), then Markdown. `source_sha256` must equal the card's `sha256`. `ks` does not write these files; your own tool does ([ARCHITECTURE, data](../ARCHITECTURE.md#2-data-one-card--one-md-file)). With a `long/` directory, a rebuild also indexes the summaries in passages, and the search finds them by words. This needs a build from `main`; 0.4.0 does not do it.

To find passages by meaning as well, run a local bge-m3 embedding server and name it in `KS_EMBED_URL` (`http://127.0.0.1:<port>` or `unix:<absolute socket path>`; other addresses are refused). With llama.cpp:

```bash
llama-server -m <bge-m3 .gguf file> --embeddings -ub 2048 --host 127.0.0.1 --port 8080
```

Keep `-ub`: with llama-server's default of 512 tokens, a longer passage gets no vector. Then, in another terminal:

```bash
( set -a; . ./.env; set +a; KS_EMBED_URL=http://127.0.0.1:8080 ks index rebuild --data <data> )
```

The report counts `passages` and `with_vector`; under 80% with a vector, meaning search stays off. The vectors are kept in `<data>/.cache/`, so keep that directory out of version control.

The search itself needs `KS_EMBED_URL` too, to embed the question. The plugin passes only `KS_REDIS_URL` to its server, so set `KS_EMBED_URL` in the environment you start Claude Code from. That path has not been checked with the plugin: `meaning_search` in a result says whether meaning was used, and `no-server` means the variable did not arrive. Details are in [ARCHITECTURE, search flow](../ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10).

## 4. Install the Claude Code plugin

```
/plugin marketplace add ai-dev-methodologies/knowledge-scout
/plugin install ks@knowledge-scout
```

To install from the shell in one line, run the following.

```bash
claude plugin install ks --marketplace ai-dev-methodologies/knowledge-scout
```

After installing, you must set the three values below before the MCP server starts. Installing with `claude plugin install` from the shell does not prompt for values; it ends with a "3 userConfig options not yet set" notice, so continue with the configuration. Inside Claude Code, run `/plugin configure ks@knowledge-scout`. From the shell, pass JSON on standard input (requires `jq`).

```bash
read -rs KS_REDIS_URL && export KS_REDIS_URL   # enter the Redis URL without leaving it on screen or in shell history
jq -cn --arg ks "$(command -v ks)" --arg data "<data>" \
  '{ks_path: $ks, data_dir: $data, redis_url: env.KS_REDIS_URL}' \
  | claude plugin configure ks@knowledge-scout --values-stdin
```

Do not pass the Redis URL as a command argument such as `--config`; that would leave the password in shell history and the process list.

| Value | Contents |
| --- | --- |
| `ks` executable | The path found in step 2 |
| Card data directory | The `<data>` from step 3 |
| Redis URL | In the form `redis://:<password>@127.0.0.1:6379`. If the password contains characters such as `@`, `:`, `/`, or `%`, percent-encode them |

The Redis URL contains the password, so it is stored in the OS credential store. The other two values are stored in the Claude Code settings.

To try the plugin on the sample cards after [Try it right away](#try-it-right-away), the script has made all three values. From the repository root, this sets them; it replaces values that are already configured, so skip it if the plugin points at your own cards.

```bash
( set -a; . ./.ks-data/quickstart/redis.env; set +a
  jq -cn --arg ks "$PWD/target/release/ks" --arg data "$PWD/examples/sample-data" \
    '{ks_path: $ks, data_dir: $data, redis_url: env.KS_REDIS_URL}' \
    | claude plugin configure ks@knowledge-scout --values-stdin )
```

Verify the connection: check that `plugin:ks:ks` is connected in the `/mcp` list in Claude Code. If you restrict MCP servers with `allowedMcpServers` in your settings, you must allow the ks server as well. Otherwise Claude Code blocks it: the server does not connect and its tools are missing (`claude -p` prints `Warning: MCP server blocked by enterprise policy: <name>` on stderr).

## Skills

- `/ks:search <task description>`: finds candidates in the cards and judges them as A/B/C.
- `/ks:research <topic>`: collects source candidates through Google web research. It runs only when you invoke it directly.
- `/ks:add <URL, file path, or text>`: turns one article into one card. The card key and id are determined with `ks card id`; the skill shows a draft, saves it after you agree, and verifies it with `ks card validate`. Because it handles untrusted sources, this skill pre-allows no tools (whether a confirmation prompt actually appears depends on your Claude Code permission settings). Rebuilding the index requires the Redis password, so run the step 3 command yourself.

## Discovery (optional)

To let `ks discover` choose what to collect, run `ks discover init --dir <dir>` in a terminal and answer the questions. They set the time and intake policy of your own pool, and each proposal is a starting value you can change. The answers go into `discovery.yaml`, `topics.yaml` and `topic-policy.json` in `<dir>`, and an existing file is never overwritten: a `discovery.yaml` that is there sets the threshold, and a directory that already has one of the other two is refused. The questions need a build newer than v0.4.0. [collection-policy](collection-policy.md) explains each choice.

`--no-ask` writes the templates without asking. Use it in scripts: `init` also asks when a script is started by hand at a terminal. In a CI job (`CI` is set) it never asks. To give a script your own policy, `--answers <file>` takes the same answers from YAML. Only `id` and `title` are required, and what is left out is what Enter would give.

```yaml
topics:
  - {id: warehouse-logistics, title: Warehouse logistics, pace: durable, history: new}   # pace: fast | between | durable
    # history: new | continuous. Your own numbers: current_days, window_days, half_life_days
threshold: 0.55
expand_max_per_topic: 0
```

## Google login

Web research (`/ks:research`) requires a logged-in Google profile. A person logs in by running `ks auth google` directly in a terminal. It refuses to run when standard input is not a terminal, so an agent or MCP running it as an ordinary command is blocked. It cannot stop a program that runs it with a pseudo-terminal (pty) attached, so only allow the login window for commands you ran yourself.
