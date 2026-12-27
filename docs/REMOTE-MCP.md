# Remote MCP (v0.2.0)

[README](../README.md) | English | [한국어](ko/REMOTE-MCP.md)

**Status: implemented in v0.2.0.** The commands and flags below match `ks key --help` and `ks mcp serve --help`. Without `--http`, the MCP server still runs over stdio on your own machine (see [INSTALL](INSTALL.md)). To try a server holding the public sample cards on Docker, see [SHOWCASE](SHOWCASE.md).

## What it is

A small HTTP mode of the same `ks` engine, so that a person who is not on the machine holding the cards can search them from their own Claude Code with a key you issued.

- **Search only.** The remote server registers exactly two tools: `ks_search` and `ks_get`. Web search, recording, collection, card creation, and index rebuilds stay with the operator on the server. `ks_search_web` and `ks_record` are not available over HTTP, even if a client calls them directly.
- **Keys, not accounts.** The operator issues API keys. The server keeps only a SHA-256 hash of each key in the instance's own Redis, with its role, purpose, and user label. The raw key is shown once, in a file only you can read.
- **Roles decide what a caller sees.**

  | Role | `ks_search` and `ks_get` |
  | --- | --- |
  | `reader` | Only cards with `scope: public`. `ks_get` returns a fixed list of fields: `id`, `title`, `summary`, `problems`, `limits`, `evidence_type`, `entities`, `techniques`, `domains`, `topic`, `published_at`. No source URL, source path, or card key. `ks_search` ranks by the cards alone: what only a long summary says neither finds a card nor changes the order. |
  | `admin`, `owner` | The full card Markdown, including source fields, followed by the long summary of the article when there is one. `ks_search` results that a passage of a long summary found carry that `passage`, and `meaning_search` says whether the question was searched by meaning and, if not, why. |

- **Closed by default.** The server refuses to start on a non-loopback address unless at least one valid key exists, and refuses `--no-auth` on any non-loopback address. If the key store cannot be reached, requests are rejected (HTTP 503) and no tool runs. Requests carry a Host and Origin check.

## Operator: issue a key and start the server

```bash
# issue a key; the raw key goes only into the file (mode 0600, refuses to overwrite), stdout shows its id
ks key issue --role reader --purpose <purpose> --user <who> --out <file>
ks key list              # ids, roles, purposes; never the key or its hash
ks key revoke <id>       # takes effect on the next request

ks mcp serve --data <data> --http 127.0.0.1:8790 --min-role reader
```

- `--min-role reader|admin|owner` sets the lowest role the server accepts. A pool that holds any card whose `scope` is not `public` refuses to start with `--min-role reader`.
- `--no-auth` is only for a loopback address and gives every caller the `reader` role.
- Host check: loopback names (`localhost`, `127.0.0.1`, `::1`) are always accepted, so an SSH tunnel works without extra settings. To serve other names, list them with `--allowed-host <name>[,<name>...]` (repeatable; omit the port). An empty value is ignored.
- Requests with an `Origin` header are rejected unless listed with `--allowed-origin`. Command-line clients send none.
- `--keep-warm <minutes>` (off by default, 1 or more) is for a virtual server whose host takes idle memory back, so that the first search after a pause is slow ([why](HOW-IT-WORKS.md#where-it-runs-decided-2026-12-23)). At start, and again that many minutes after each round, the server reads what a search uses. It makes one embedding call (when `KS_EMBED_URL` is set), checks the files under `cards/` and `long/` as every search does, goes over the vocabulary (`terms`), and reads the index in Redis: the cards, their word index (`pairs`: one short query for every two neighbouring letters in the cards), and the words, table and vectors of the passages. It does not read the passage table that the `ks` process keeps in its own memory, nor the text of the long summaries. It uses its own connection and only reads. Each round writes one log line, `ks mcp keep-warm embedding=ok files=<n> terms=<n> cards=<n> pairs=<n> words=<n> passages=<n> vectors=<n> ms=<n>`. What fails is named in that line (`embedding=failed (...)`, `files=failed (...)`, `redis=failed (...)`), and the server goes on.
- `--topic-policy <file>` (off by default) says for how many days the cards of each topic stay current ([format](../ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10)). The server does not start when the file cannot be loaded, and reads it only at start. With it, every `ks_search` result, for every role, has these fields; the order of the results is the same as without it.

  | Field | Meaning |
  | --- | --- |
  | `candidates[].topic`, `candidates[].published_at` | The card's topic and publication date (`null` when the card has none) |
  | `candidates[].period.status` | `within`, `beyond` (older than its topic stays current) or `unknown` (no readable publication date) |
  | `candidates[].period.age_days`, `.current_days` | Age in days (`null` when unknown) and the number of days cards of the topic stay current |
  | `period_policy` | `version` of the policy and `as_of`, the UTC date the ages were counted to |

- Each request writes one log line to stderr: key id, role, tool, latency, result code. The key itself is never logged.

## User: connect with the key

You need the operator's address and key, and nothing else on your computer: no Redis, no `ks`, no embedding model, no cards. The server embeds your question.

Open a tunnel to the operator's host, then point Claude Code at the local end. Replace the placeholders.

```bash
ssh -L 8790:127.0.0.1:8790 <ssh-host>
```

```json
{
  "mcpServers": {
    "ks-remote": {
      "type": "http",
      "url": "http://127.0.0.1:8790/mcp",
      "headers": { "Authorization": "Bearer ${KS_KEY}" }
    }
  }
}
```

Put the key in the `KS_KEY` environment variable (read it from the key file the operator gave you; do not paste it into a command line, where it would stay in shell history). Check that your Claude Code version expands `${VAR}` inside `headers`. If your settings restrict MCP servers with `allowedMcpServers`, allow this server too. Otherwise Claude Code blocks it: the server does not connect and its tools are missing (`claude -p` prints `Warning: MCP server blocked by enterprise policy: <name>` on stderr).

`/ks:search` of the Claude Code plugin works with this server too. Install the plugin and leave its own values unset: its local server then does not start, and the skill uses the remote one. Recording how a card worked out (`ks_record`) does not.

Responses: 401 for a missing, wrong, or revoked key; 403 for a role below `--min-role` or a Host that is not allowed.

## Not covered

TLS and a public internet endpoint are not part of v0.2.0. The default path is the SSH tunnel above. Exposing the server directly is a separate decision for the operator.
