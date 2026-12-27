# Changelog

All notable changes are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). Verification evidence for a release (commit, CI run, review verdict) goes in the GitHub Release notes, not in this file.

## [Unreleased]

### Added

- English cards. When no `problems` entry has Hangul, the card counts as English: each entry needs Latin letters and has at most 80 characters, and Hangul in the summary or the limits is refused. When one entry has Hangul, all need it, at most 40 characters each, as before. The body may use `## Summary` and `## Limits` instead of the Korean pair, and `ks card import` writes the headings of the card's language. `/ks:add` follows the language of the store and asks when the conversation is in another one. `/ks:search` and the `ks_search` tool no longer ask for Korean problem phrases, and give the key words of an English phrase one by one, because a phrase matches only character for character. Word search does not cross languages and does no English stemming, and its quality on English cards has not been measured. `ks` 0.4.0 refuses English cards; `ks card validate --help` says whether a `ks` takes them. Plugin version 0.4.3.
- Korean cards are read and written as before, with two differences: some messages for a refused card changed, and `ignore all` is refused only as whole words, so a text with `ignore allowed origins` now passes (this holds for all cards).
- `bash scripts/quickstart.sh` tries the public sample cards with one command: it builds `ks` inside the clone, starts a Redis of its own (`ks-quickstart-redis`, its own port, data and password), indexes the samples, searches once and runs `ks eval`; `--down` stops that container and deletes nothing. [docs/INSTALL.md](docs/INSTALL.md) and its Korean mirror open with it.
- `ks discover init`, run at a terminal, asks for the time and intake policy instead of leaving one set of defaults: the topics, each topic's currency limit and collection window, the acceptance threshold, a half-life derived from the highest score a new source can have, so that a fully relevant dated article can be accepted up to the window's edge, and automatic tag expansion (proposed off). It writes them into `discovery.yaml`, `topics.yaml` and a topic policy `topic-policy.json`, never over an existing file: a `discovery.yaml` that is there sets the threshold, and a directory with either of the other two is refused. `--answers <file>` takes the same answers from YAML.
- `ks discover stats` lists under `window_notes` each topic whose `max_age_days` cannot be reached with its half-life, the threshold in effect and, without a card index, the fixed novelty of 0.9. That includes a topic left at the defaults (365 days, half-life 90, threshold 0.55).
- [docs/collection-policy.md](docs/collection-policy.md) and its Korean mirror: how to choose a collection window and a currency limit per topic, how to keep the intake small and when to move to scheduled collection, with one deployment's measurements. It says which rules are `ks` settings and which are applied outside the engine.
- `ks mcp serve --topic-policy <file>` (off by default): the file says for how many days the cards of each topic stay current. `ks_search` then marks every candidate with `topic`, `published_at` and `period` (`within`, `beyond` or `unknown`) and the response with `period_policy`. The order is unchanged. The server does not start when the file cannot be loaded or names a topic twice. See [docs/REMOTE-MCP.md](docs/REMOTE-MCP.md).
- `/ks:search` reviews whether what a card states still holds (`current`, `needs checking`, `outdated`), separately from the A/B/C tier. A claim tied to its date on an older or undated card counts as current only when another, recent card supports it. On a server without a topic policy nothing is reviewed and no card is left out for its date. Plugin version 0.4.2.
- `ks search`, `ks eval` and `ks_search` also search the long summaries in passages, by words and, with a local embedding server (`KS_EMBED_URL`, loopback or Unix socket), by meaning, and merge both with the card ranking (reciprocal rank fusion). On when the data directory has `long/`; a pool without it gives the same results as before. Results a passage found carry `passage` (`text`, `by`) for owners, admins and the CLI; readers get the card ranking alone, as before. A server that is missing, slow (3 s) or failing means words only, never a failed search. See [ARCHITECTURE.md](ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10).
- `ks search` and `ks_search` say in `meaning_search` whether the question was searched by meaning: `used`, and a `reason` when it was not (`no-server`, `embed-timeout`, `embed-error`, `breaker-open`, `few-vectors`, `no-passages` and others). Readers do not get the field. The ranking is unchanged.
- `ks mcp serve --http --keep-warm <minutes>` (off by default): reads what a search uses (one embedding call, the file check, the vocabulary, the index in Redis) at start and again after each pause. It is meant to keep that in memory on a virtual server whose host takes idle memory back. The problem it is for: the first search after 5.5 idle hours took 7.9 s, where the same search takes 0.5 s in use. Both were measured without the flag. With `--keep-warm 10` on the same server, the first search after 4.3 idle hours took 0.9 s and used meaning search (one measurement). See [docs/REMOTE-MCP.md](docs/REMOTE-MCP.md).
- `/ks:search` works with any connected MCP server that offers `ks_search` and `ks_get`, including a remote one, and says in its result when meaning search was off. Plugin version 0.4.1.
- `ks index rebuild` indexes the passages with the cards and reports `passages`, `with_vector` and `embedded`. Vectors are kept in `<data>/.cache/passages-bge-m3.vec` (`--vectors <file>` for another file) and only missing ones are embedded. The file names its model (`bge-m3`) in a header; any other file is refused and left as it is. When fewer than 80% of the passages have a vector, the report has a `notice` that meaning search is off. Keep `.cache/` out of version control.
- `ks_get` appends the long summary of the article (`<data>/long/<id[:2]>/<id>.md`) to the card for owners and admins, when there is one for the same article version. Readers get the same fields as before.

### Changed

- The README (English and Korean) is reorganised around the path from a topic to an answer, three design choices and where the project is going. The table of borrowed principles moved to [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md#where-the-idea-came-from).
- `ks discover init` now stops and asks questions when both its input and its output are a terminal. **A script that calls it needs `--no-ask`**, which does what `init` did before (as JSON, exit 0), because a script started by hand, or under `docker run -it`, has a terminal too. Without a terminal, or with `CI` set, nothing changes.
- Index schema version 3: **run `ks index rebuild` once after upgrading**; until then search and `ks_get` refuse the old index. A change under `long/` now makes the index stale, like a changed card.
- `ks discover`: a new article is scored against every topic and filed under the one it matches best, instead of only under the topic of the channel that listed it. `selection.best_topic: false` in `discovery.yaml` restores the old behaviour. An installation with one topic keeps its topic.
- `ks discover`: with `best_topic` relevance is measured on all candidates, not only the topic's own, so a topic's core keyword no longer loses weight as the topic fills up.
- `ks discover`: an article listed without a date is no longer rejected because of the age assumed for it; it goes to review when it would without that age.
- `ks discover`: single digits count in keywords, so `opus 5.6` no longer matches every mention of `opus`.

## [0.4.0] - 2026-12-09

### Added

#### Index lifecycle and eval
- `ks card import --strict` and `ks index rebuild --strict`: exit 1 when any card is excluded by the validation gate (below). `rebuild --strict` writes nothing to Redis.
- `ks eval --golden <file> [--k 10] [--format text|json|markdown] [--baseline <file>] [--tolerance 0.02]`: recall@k, MRR and nDCG@10 per query and as a macro average (also by query type), plus latency p50/p95. With `--baseline` it lists the queries that got worse and exits 1 when a macro metric fell by more than the tolerance. `--engine fusion|both` scores `ks fusion` on the same golden file and compares the two, and skips with a message when there is no fusion index. See [docs/eval.md](docs/eval.md).
- The sample pool's golden set grows from 10 to 40 queries (title, concept, Korean, English, multi-term, hard-negative and cross-lingual) with graded labels. Every label carries a phrase quoted from the card, and a test checks the quote is in the card. `examples/sample-data/baseline.json` and `BASELINE.md` hold the current scores.
- A CI job `eval` builds the sample index in the CI Redis and fails when `ks eval` finds a regression against the committed baseline.

#### Discovery
- `ks discover init|plan|poll|review|decide|queue|stats`: a selection stage that decides what to collect next. A topic gives channels; each cycle plans which channels are worth their page cost (`V_c`, within a daily page budget), polls them incrementally up to the last article seen, drops duplicates and known articles, and scores the rest as `S = R · F · N · P` (relevance, freshness, novelty measured with the `ks search` engine against your cards, source prior). Scores above `tau_hi` are accepted, scores below `tau_lo` rejected, and the band between goes to a numbered digest capped per day (10 by default) that you answer in one line with `ks discover decide`. Audit samples of the automatic decisions move `tau_hi` toward a precision target (0.9), and accepted articles enter a priority queue (`w_t · S`) for a collector (`ks collect`, below, or one you run yourself), which reports back through `fetch-events.jsonl`. The built-in provider searches Google through the browser daemon and is off until you enable it (a fresh `init` enables no provider and no channel, and `poll` reports "no provider enabled"); other sources run as an external program that speaks a JSON-lines protocol. All state is files in one directory, and no step needs a model. See [ARCHITECTURE.md](ARCHITECTURE.md#11-discovery).

#### Collect
- `ks collect run --dir D [--max N] [--dry-run]`, `ks collect fetch <url> --dir D` and `ks collect status --dir D`: the collection engine. It takes pending rows from `queue.jsonl` (highest priority first) and fetches them with the built-in `http` fetcher or an `exec` plugin chosen by host pattern in a new `collect:` section of `discovery.yaml`. The built-in fetcher uses HTTPS only, reads robots.txt per host (a disallowed URL is a recorded skip and is never requested), keeps a persistent per-host rate limit (interval with jitter, hourly and daily caps, exponential backoff after 429/403/challenge pages, then a resumable stop), refuses non-public addresses (every resolved address of the URL and of each redirect hop is checked), caps redirects, size and content type, and writes `<out>/<topic>/<id>.md` with front matter and the main content as Markdown. Results go to `fetch-events.jsonl` in the event format described in [docs/collect.md](docs/collect.md); a robots.txt refusal is a terminal `skipped` event with a required `reason` (not `failed`), and `ks discover` folds `skipped` into the queue without counting it as a failure or a reject. The `exec` protocol (one JSON request on stdin, one JSON result on stdout, exit 3 and 4 as stops) lets an external fetcher serve hosts that need a login. See [docs/collect.md](docs/collect.md).
- New dependencies: `ureq` (rustls only; an HTTPS client) and `scraper` (already used by `ks-browser`) in `ks-core`.

#### API search
- `ks discover`: an API search provider family with a first adapter, `brave` (channel kind `brave.search`, `builtin: brave` in `discovery.yaml`). It calls the Brave Search Web Search API with your key, so discovery runs unattended with no browser and no CAPTCHA. The `api:` block sets `key_file` (default `~/.ks/keys/brave-search.key`, mode 0600 or it is refused, never logged), `per_day` and `per_hour` caps that persist across runs in `api-search-state.json`, `freshness`, `count` and `timeout_secs`. Results become candidates with title, snippet, `published_at` and publication when the API gives them (author is never invented). A missing or refused key skips the poll with a note instead of failing; 429 and quota answers are `rate_limited` with a retry-later pause; 401 and 403 are `blocked` ("check the key"). Requests go over HTTPS to the API host only, never follow redirects, and no message carries the key. A provider can now report `unavailable()`, which skips its channels without penalising them.
- `ks discover providers --dir D`: each provider's state (key present yes/no, queries used today and this hour against the caps, last status, pause), without any secret. See [docs/discover-api-search.md](docs/discover-api-search.md).

### Changed

#### Ranking
- Search ranking (`ks search`, `ks_search`, and the novelty score of `ks discover`): cards are ordered by a BM25-style score (IDF of each matched term and query word, saturated word counts, title occurrences weighted 1.5) instead of matched-term count first. An exact title no longer loses to cards that only share one vocabulary term. Query words that spell a multi-word vocabulary term resolve to it (`claude code` -> `claude-code`), and Korean particles are stripped from query words (`Redis로` -> `redis`). Explicit `terms` are used as given, and the score of a card is multiplied by the share of them it matched (by term or by text), so one term that a card both carries and spells does not outweigh three distinct terms. The sample baseline improves (MRR 0.9333 -> 0.9500, nDCG@10 0.9375 -> 0.9500).
- Search latency: a query word in more than a tenth of the searchable cards (and more than 1,000 of them) no longer makes a card a candidate by itself; it still adds to the score. The Redis backend counts such words in one round trip instead of fetching their cards. A word that is only a Korean particle (`에서는` -> `에서`) is dropped. On a large private pool, query texts went from p50 about 300 ms to about 115 ms.

#### Index lifecycle
- Validation gate: `ks card import` and `ks index rebuild` check every card with the `ks card validate` rules before anything is written. Import reports invalid cards under `invalid` and writes nothing for them; rebuild lists excluded files under `excluded` (`path`, `kind`, `errors`) and prints a summary on stderr. By default both exit 0; `--strict` turns exclusions into exit 1.
- One bad card file no longer blocks a rebuild: an unreadable or unparsable file is excluded (`kind` `unreadable` or `unparsable`) and the other cards are indexed, so search is never refused because of a single file.
- Duplicate card ids (the same source filed under two topics): the first file in sorted path order is served, the other is reported (`kind` `duplicate`; `ks card validate` exits 1). Search and `ks_get` apply the same rule, so `ks_get` returns the card search ranked; before, the index kept the last copy and `ks_get` returned the first. Import no longer writes a second card with an id another topic already holds.
- Zero-downtime rebuild: `ks index rebuild` writes a new index (`<prefix>idx:v2:<ms>-<rand>` over `<prefix>doc:v2:<same>:<id>`), checks its document count against the cards written, then switches the meta to it in one atomic step and drops the older builds. A rebuild that fails before the switch (including the count check) removes its own build and exits non-zero while the previous index keeps serving. Concurrent rebuilds stay excluded by the existing lock with a TTL.
- Index schema version 2. Search and `ks_get` refuse an index built for another schema version (such as one built by ks 0.3.0) with a "run `ks index rebuild`" message; the next rebuild removes the old `<prefix>idx` and `<prefix>card:*` keys.

#### Eval
- The golden query format (`examples/sample-data/queries.json`) gains `type`, `partial` (grade 1 labels), `evidence` and `decoy`. `top` is asserted only for the queries that carry it. G05's second card is now a `partial` label.

### Fixed
- `ks collect` (adversarial review, findings H1-H3, M1-M7, L1-L6): a robots.txt over 500 KiB keeps the rules of its first 500 KiB; an unreachable robots.txt or a transport error defers the host without a terminal event; a 403, a cap or a backoff stops only that host, not the run; only public addresses are fetched, on the first URL and every redirect hop; robots.txt groups and paths follow RFC 9309; challenge detection no longer fires on articles about CAPTCHAs; an exec plugin may only report its `out_path`; a redirect into a plugin's host goes to that plugin; script and style text no longer leaks into extracted cells; a booking that cannot be saved sends no request; a forward clock jump no longer blocks a host.
- `ks discover`: a run killed between its appends no longer strands auto-accepted candidates; a line cut short no longer stops every command, and damage in `fetch-events.jsonl` never does; a provider poll is bounded by its timeout even when a helper holds its output; novelty compares with the most similar of the top 20 cards; a "lower τ_hi" calibration step never raises it.
- `ks eval` refuses a baseline that would gate nothing; `ks fusion` builds from the validated pool; the index sweep and staged meta are fenced with the lock token.

### Internal
- CI `lint` job: `cargo fmt --check` and `cargo clippy -D warnings` on a pinned Rust toolchain. The workspace was formatted and every clippy warning fixed without behavior change.

## [0.3.0] - 2026-11-17

### Added
- Fusion ranker (`ks fusion build|search|batch`, demo level): the search lab's r4-unified ranker ported to Rust. Redis + CPU, its own key prefix (`ksf:`), an optional local bge-m3 embedding with a switch (`auto|on|off`, 700 ms timeout, circuit breaker) that falls back to the lexical ranker. Not wired into `ks search` or `ks mcp serve` yet. See [docs/FUSION.md](docs/FUSION.md).

### Changed
- The README (English and Korean) is rewritten as an overview: concept and impact with a concept diagram, why it was built and the articles that inspired it, an architecture diagram, measured results with the gap to the launch gate, and how to try it. Every technical claim was checked against the code. `docs/SEARCH-AND-RAG.md` now says the default engine uses no embeddings while the experimental `ks fusion` ranker can add a local CPU embedding.

## [0.2.0] - 2026-11-12

### Added
- `ks --version`.
- Collection queue: `ks research search --queue <file> [--data <dir>]` appends the URLs of discovered results to a JSONL file for a collector outside this repository to read.
- Remote MCP: `ks mcp serve --http <addr:port>` serves stateless Streamable HTTP at `/mcp` with only `ks_search` (keywords or a natural-language question) and `ks_get`; web search and application records stay on stdio. Requests need `Authorization: Bearer <key>`; readers get public cards only and `ks_get` without source fields, admins and owners the full card. Host and Origin are checked. It refuses to start on a non-loopback address without an active key, with `--no-auth`, or for readers when a card is not `scope: public`. See [docs/REMOTE-MCP.md](docs/REMOTE-MCP.md).
- `ks key issue|list|revoke`: operator-issued API keys (owner, admin, reader). A key is shown once; Redis keeps only its SHA-256 and the metadata (purpose, user, role, issue time).
- Card scope `public` (`ks card import --scope public`).
- A small public sample card pool (`examples/sample-data`) with golden queries, to try the tool without your own cards.
- Showcase kit (`deploy/showcase`, [docs/SHOWCASE.md](docs/SHOWCASE.md)): Docker Compose files for Redis and the remote MCP server on 127.0.0.1 with the sample pool, an install runbook that issues owner and reader keys into 0600 files, a demo prompt and an `.mcp.json` example for Claude Code.
- A separate Redis instance for development, samples and tests (`docker-compose.test.yml`, `docs/servers.md`), a test guard that refuses the personal instance, and `scripts/ks-redis-test.sh`, which serializes Redis tests.
- CI runs on `rc/**` and `release/**` pushes and can be started by hand; release candidates also produce a static Linux x86_64 (musl) `ks` binary as a CI artifact.

### Changed
- README rewritten for first-time readers (what it is, why, where it fits and where it does not, is it RAG). Installation and operations details moved to `docs/`.

## [0.1.0]

### Implemented
- Card model, validation, vocabulary normalization, candidate collection and ranking (`ks card import`, `ks card validate`, `ks search`)
- Redis index rebuild (`ks index rebuild`)
- Application log (`ks record`, Redis Stream) and JSONL dump (`ks record dump`)
- MCP server over stdio (`ks_search`, `ks_get`, `ks_record`, `ks_search_web`)
- Google browser collection daemon: login (`ks auth google`), search (`ks research search --engine google-browser`), human-intervention events and `handoff` / `resume`, search quota and query spacing, macOS desktop notifications
- Claude Code plugin `ks` (`plugins/ks`) and marketplace manifest (`.claude-plugin/marketplace.json`): the skills `/ks:search`, `/ks:research`, `/ks:add`, plus MCP server registration. The `ks` executable is not bundled in the plugin; users install it separately, and the plugin uses the path, data directory, and Redis URL it received at install time.
- CI: full tests on ubuntu with the Redis and Chrome gates enabled (`.github/workflows/ci.yml`)

### Backlog (not implemented, no date)
- `ks export --scope team`
- Team sharing mode: PR and CI checks on the team repository, personal/team provenance labels
- `google-api` and `ai-websearch` collection adapters, and a private collector adapter kept outside the repository
- `--queue` for the MCP tool `ks_search_web` (only the CLI writes a queue for now)
- Per-event procedure documents for human-intervention events, and a pre-push hook
- `FT.HYBRID` (keyword + vector hybrid search in one Redis query): backlog, to be provided later. See [docs/SEARCH-AND-RAG.md](docs/SEARCH-AND-RAG.md).

[0.4.0]: https://github.com/ai-dev-methodologies/knowledge-scout/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/ai-dev-methodologies/knowledge-scout/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/ai-dev-methodologies/knowledge-scout/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/ai-dev-methodologies/knowledge-scout/releases/tag/v0.1.0
