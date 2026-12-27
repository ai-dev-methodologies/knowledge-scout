# knowledge-scout architecture

Describe a task and this tool finds **prioritized candidates** in the technical knowledge cards that an individual or a team has accumulated. The engine (this repository) is public, while cards and source articles stay in each user's private data directory. It runs inside the AI session (Claude Code) the user already subscribes to, through skills, commands, and MCP.

## 1. Components

```
┌──────────── AI session (Claude Code) ─────────┐
│  skills /ks:search  /ks:add  /ks:research     │  ← procedures and judging rules (documents)
│        │ MCP calls                            │
└────────┼──────────────────────────────────────┘
         ▼
   ks MCP server (Rust, rmcp, stdio — `ks mcp serve`; `--http` serves only ks_search and ks_get)
     ks_search     candidate collection: vocabulary normalization → term/text matching → ranking
     ks_get        card details
     ks_record     application log (adopted, rejected, outcome)
     ks_search_web calls a collection adapter (profile fixed to default, passes needs_human events through as is)
         │
         ├── index: Redis (required, in both local and shared modes)  ← rebuilt from the card .md files
         ├── card store: <data>/cards/<topic>/<id>.md                 ← source of truth (git, private)
         ├── vocabulary: <data>/vocab/terms.yaml
         └── application log: Redis Stream → <out>/applications.jsonl dump (`ks record dump --out <dir>`)
   ks CLI  (the same core, from the command line)
     ks auth google | ks auth logout --yes | ks browser connect/disconnect | ks handoff | ks resume | ks status
     ks research search --engine google-browser --mode headless|headful [--queue <file> [--data <dir>]]
     ks card id | ks card import | ks card validate | ks index rebuild | ks record dump   (/ks:add decides the card id with ks card id)
     ks eval   (search quality against a golden file, section 10)
     ks discover init | plan | poll | review | decide | queue | stats   (what to collect next, section 11)
     ks collect run | fetch | status   (fetch what discovery queued, section 12)
     planned: ks export --scope team
   collection adapters
     google-browser (default; Rust daemon + CDP client derived from agent-browser + gstack-style handoff/resume)
     collection queue: a JSONL file that `ks research search --queue` appends discovered URLs to; a collector outside the repository reads it (section 9)
     planned: google-api (when a key is available)   ai-websearch (fallback path)   private collector adapter (outside the repository)   --queue for ks_search_web
```

## 2. Data (one card = one .md file)

- **frontmatter**: `id` (the first 16 characters of the sha256 of the normalized source key `card_key`), `source_url`, `scope` (private / team / public), `access` (A / B / unknown), `evidence_type`, `published_at`, `collected_at`, vocabulary terms (`entities` / `techniques` / `domains`), `problems`
- **body**: a 3-line summary and the limitations, under `## 요약` and `## 한계`, or `## Summary` and `## Limits`. One pair per file, that of its first heading; the other pair is refused, except inside the limits, where such a line is plain text.
- **language**: a card is written in Korean or English, the one its owner searches in; there is no language field. The 2 to 5 `problems` decide it, and the headings do not. If any entry has Hangul the card is Korean: every entry needs composed Hangul (NFC) and has at most 40 characters. If none has, the card counts as English: every entry needs a Latin letter and has at most 80 characters, and Hangul in the summary or the limits is refused. The other lengths are the same for both: 10 to 160 characters per summary line, 10 to 200 for the limits. When `ks card import` writes a card, it uses the English headings only if no entry of `problems` has Hangul. Word search does not cross languages, so keep one pool in one language.

  `ks` checks scripts, not languages. A card in Spanish, or a Japanese phrase with a Latin word in it, passes as English; a Korean card may have an English summary; one letter is enough for a phrase. Only the basic and accented Latin letters up to U+024F count, so fullwidth letters (`ＲＥＤＩＳ`) alone are refused. An English card (made up; the other frontmatter fields are left out):

  ```markdown
  ---
  problems:
  - many cache keys expire at the same moment and stall the database
  - login is slow right after a deploy
  ---

  ## Summary

  - How a session store spread out the expiry of its cached entries.
  - Gives every key a time to live with a random jitter.
  - A made-up example without measurements.

  ## Limits

  Assumes one cache in front of one database.
  ```
- **long summary** (optional): `long/<first 2 characters of the id>/<id>.md`, front matter (`schema: long-v1`, `id`, `source_sha256`) and Markdown. It holds the settings, numbers, steps and causes the card leaves out. It belongs to the card only while `source_sha256` equals the card's `sha256`. `ks_get` appends it for owners and admins, and `ks_search` finds cards by it (section 3); readers get neither its text nor results found by it.
- **files are the source of truth**: cards, long summaries and the vocabulary are files under version control. Everything in Redis (the card index, the word index and the vectors of the long-summary passages) is derived from them, can be rebuilt at any time, and is refused when it does not match the files.
- **source article**: kept in a personal archive outside the repository. The card records only its path and hash.
- **export to a team (planned)**: only cards with `scope=team` and `access=A` are exported. Private fields (URL, author, etc.) are stripped.

## 3. Search flow (the method chosen by evaluation, 2026-11-10)

1. **Query interpretation** (session model): extract vocabulary terms and problem phrases, in the language of the cards, from the task description, and the single key words of English phrases, because a phrase matches only a card that has it character for character.
2. **Candidate collection** (`ks_search`): score every card that matches and keep the top 40. A query without explicit terms is split into words; Korean particles are stripped from them (`Redis로` -> `redis`, at most two and the second only after 에서/으로/로/에/와/과/들/만, never leaving fewer than two characters or after a 하/되 verb stem, and never past a word the vocabulary knows: `재시도를` -> `재시도`), and runs of up to five words that spell a vocabulary term resolve to it (`claude code` -> `claude-code`, longest match first, so `claude` is not added too). English words get no such treatment: a query word is found only where a card's text contains it, so there is no stemming (`caches` misses `cache`; only a word the vocabulary knows still matches by its term, plural included), and there is no stop-word list (in a small pool, `to` or `is` matches inside longer words and makes unrelated cards candidates; the common-word rule below needs more than 1,000 cards). How well search works on English cards has not been measured. The score is BM25 without length normalization: each matched term and each query word found in the card's text adds its IDF over the searchable cards, a word's occurrences saturate (k1 1.2), and an occurrence in the title counts 1.5 times. So a card whose title spells the query outranks one that only shares a term. With explicit `terms` (the `ks_search` flow and the novelty score of `ks discover`) the score is multiplied by the share of the given terms the card matched, by its vocabulary term or its text: each given term is both, so without this a card that carries one term and also spells it would outrank a card that carries three. A query text is not weighted this way. A query word that more than a tenth of the searchable cards (and more than 1,000 of them) contain is common: it still adds to the score, but a card that matches nothing else is not a candidate, unless the query has nothing else; the Redis backend counts such a word instead of fetching its cards. A word that is only a particle (`에서는` -> `에서`) is not a query word. Ties: more matched terms, more text matches, the rarest matched term, card_key. The result still lists the evidence per card (`matched_terms`, `text_hits`).

   **Passages of the long summaries.** When the data directory has `long/`, `ks search`, `ks eval` and `ks_search` also search the long summaries, cut into passages of 1,200 characters that start every 1,000, each with the card's title in front. Two rankings of cards come out of it, each by a card's best passage: words (BM25 with k1 1.2 and b 0.75 over Latin words and two-character Hangul pieces of the question and the terms) and meaning (cosine similarity of bge-m3 vectors to the question alone, a FLAT index). The top 40 cards of the card ranking and the top 100 of each passage ranking are merged by reciprocal rank fusion (k 60, equal weights, ties by id). A result a passage found carries `passage`: `text`, the 400 characters of the passage with the most query words, and `by` (`words`, `meaning` or `both`). A card only a passage found has no `matched_terms` and `text_hits`. Readers get the card ranking alone: a card found or moved up by a long summary would tell what the summary says. With a limit above 40, the rest of the card ranking follows the merged cards. The novelty score of `ks discover` and the hidden file backend rank cards only, and novelty goes on when only `long/` changed.

   Meaning search needs an embedding server on this machine: `KS_EMBED_URL=http://127.0.0.1:<port>` or `unix:/path/to.sock` (any other address is refused), asked with `POST /v1/embeddings`. Without it, when it fails or takes longer than 3 seconds (an idle server can be slow to wake; `ks fusion` keeps its own 700 ms), or when fewer than 80% of the passages have a vector, the query goes by words only (a vector without length counts as a failure, and so does a reply over 1 MB); a circuit breaker then leaves the server alone for 5 seconds. A failed embedding never fails a search. `ks mcp serve --http ... --keep-warm <minutes>` calls the embedding server, checks the files, and goes over the vocabulary and the index in Redis (card word index included) at start and again after each pause, on its own connection and past the breaker, meant for a virtual server whose host takes idle memory back.

   The result says which way it went in `meaning_search`: `{"used": true}`, or `{"used": false, "reason": ...}` with `no-server` (`KS_EMBED_URL` is not set), `embed-timeout`, `embed-error` or `dim-mismatch` (the server is slow, failing, or serves another model), `breaker-open` or `breaker-probe` (it failed within the last seconds), `few-vectors`, `no-passages` (the index has no long summaries) or `no-question` (`query` is empty); the hidden file backend always says `file-backend`. It is in the output of `ks search` and, for owners and admins, of `ks_search`. Readers do not get the field.

   The result also reports the search scope (`l1_cards`: the number of cards searched). Query terms that are not in the vocabulary are returned in `unknown_terms`, so a term missing from the vocabulary does not silently produce 0 results.

   The Redis index stores, in its meta, the fingerprints (`vocab_fp`, `cards_fp`, `long_fp`) of the vocabulary file, the card files and the long summaries that `ks index rebuild` read. Right before searching, `ks search` and `ks_search` compare them with the current fingerprints; if they differ, or the index is an old one without fingerprints, the search is not run and the user is pointed to `ks index rebuild --data <dir> --vocab <file>`. `ks mcp serve` stays up for a long time, so it compares on every search. The fingerprints of the cards and the long summaries look only at the file list and each file's size and modification time, so it cannot catch a change that was overwritten with the same size at the same time. The file backend used in tests does not compare. A rebuild builds a new index beside the one that serves and switches the meta to it in one step (section 10), so the meta always names a complete index. After a search finishes, it reads the meta again; if a rebuild switched the index in between, it discards the result and returns an error telling the user to search again. A rebuild runs holding `<prefix>rebuild-lock` (SET NX, 15-minute expiry, released after comparing the token), so only one runs at a time.
3. **Judging** (session model, reads only the cards): A is the same problem, B is borrowing the technique, C is only the field overlapping, and the rest are excluded. The card's limitation text is shown alongside, and a human checks whether the conditions actually fit. Whether what a card states still holds is judged separately and does not change the letter.
4. **Direction and application log** (`ks_record`)

**Periods (`ks mcp serve --topic-policy <file>`).** What is known about some topics goes out of date sooner than about others. The policy file says for how many days a topic's cards stay current: `{"version": 1, "default_current_days": 365, "topics": {"fast-topic": {"current_days": 90}}}`. With it, every `ks_search` candidate also carries `topic`, `published_at` and `period` (`status`: `within`, `beyond`, or `unknown` for no readable publication date; `age_days`: whole days between the UTC dates, 0 for a date in the future; `current_days`), and the response carries `period_policy` (`version`, `as_of`). The day a card was collected is not read. These are marks only: the candidates, their order and `rank` are the same, and the session model decides what to do with them (step 3). The server reads the file at start and does not start when it is missing, cannot be parsed, has another version, names a topic twice, or holds a number of days that is not positive. Without the option the response has none of these fields. `ks search` and `ks eval` do not use the policy.

## 4. Human-intervention events

`AUTH_REQUIRED` / `AUTH_EXPIRED` / `CAPTCHA` / `CONSENT` / `MFA_PROMPT` / `BLOCKED` / `ENGINE_SWITCH` / `DAEMON_REPLACE`

When an event occurs, it is handled in this order.
1. Stop work immediately.
2. Record it in `events.log`.
3. Notify. The MCP response returns `needs_human` and the handling procedure, and a macOS desktop notification is shown.
4. A person handles it and continues with `ks resume`. For login-type events, log in again with `ks auth google` and continue.

Every event that stopped work, `BLOCKED` included, stays pending and blocks the next search until `ks resume` (or `ks auth google` for login-type events) confirms it has been resolved. Login-type events (`AUTH_REQUIRED` / `AUTH_EXPIRED` / `MFA_PROMPT`) are cleared with `ks auth google`. Google blocks login in windows controlled through CDP, so this command closes the daemon browser and opens a regular Chrome window with no automation connection on the same profile. This also closes any daemon window a person was using on the same profile (for example, the window where they were solving a CAPTCHA). If standard input is not a terminal (that is, an agent or MCP ran `resume_cmd`), it refuses without changing the daemon, the profile, or Chrome. After the person logs in and presses Enter, that Chrome is shut down cleanly with SIGTERM, and the event is cleared once the logged-in Google account page is visible in a headless browser. If the window shows the logged-in Google account page, `ks resume` also clears it. All other events are cleared only when a normal Google results page is visible. It does not clear on an error page or on the blank page after a restart; it tells the person what to do. If the window shows some other problem (for example, a consent page), it says to handle that first, but it does not replace the pending event with it and leaves the original clear condition unchanged. A pending event is stored in `run/<profile>.pending` (0600) and persists across daemon restarts. While a pending event exists or a window is actually open (headful), the daemon is not shut down even after the idle time passes. If the window is closed or Chrome dies, the daemon returns to a state with no browser. The next `connect` or search launches a browser again, and in the meantime the daemon is eligible for idle shutdown. `ping` (`ks status`) does not extend the idle time.

When the same event occurs on 3 consecutive searches, it escalates to `BLOCKED`. A `ks resume` in between still counts. If one normal search intervenes or a different event occurs, counting starts over.

Searches have a per-profile limit (quota). The defaults are 20 per hour and 100 per 24 hours, and they are changed with `KS_QUOTA_HOURLY` and `KS_QUOTA_DAILY` when the daemon starts. Right before sending a query to Google, the daemon writes the count to `run/<profile>.quota` (0600). Reopening the previous page on a mode switch or handoff passes through the same gate as a search: it checks the limit, keeps the 3 to 8 second spacing between queries, and records the count. If the limit is exceeded, it does not reopen the page and reports this in the response `note`. If the quota file does not exist, it is treated as having no record. If the file exists but cannot be read (not UTF-8, a symlink, no permission, or a non-empty line that is not a timestamp), the search is refused and the user is told what to do. Every search goes through the single daemon per profile, so the CLI and MCP share this limit. When the limit is exceeded, no browser is launched and a `needs_human` `BLOCKED` (the reason starts with `quota`) is returned; its guidance says no request was sent to Google. It clears with time, so it is not left pending. The CLI's `--max-queries` is at most 50 per call.

The cookies of the browser profile (including the Google login session) are encrypted with an OS keychain key in both headless and headful mode. macOS uses Keychain and Linux uses libsecret/kwallet; if neither is available, Chrome's default behavior applies. Whether headless can read the cookies saved in the login window is checked automatically: after `ks auth google` closes the window, it opens the logged-in Google account page in a headless browser (`auth_check`). A profile created back when the fixed-key flags (`--password-store=basic`, `--use-mock-keychain`) were used cannot have its cookies read, so it must log in again.

For the conditions and procedure for each event, see this section and the "Google login" section of [docs/INSTALL.md](docs/INSTALL.md).

## 5. Modes

- **local**: uses your own card directory and a localhost Redis (required). There is no PR process.
- **server** (decided 2026-12-23): one server holds copies of the files, Redis, `ks mcp serve --http` and the embedding model. People who search need its address and a key, and today an SSH tunnel; no embedding, index or card is managed on the client. What is still manual or planned is in [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md#where-it-runs-decided-2026-12-23).
- **shared (planned)**: receives cards in the team's private GitHub repo through PRs. They are merged after CI checks and reflected in the team index. At search time, results are labeled as personal or team.

## 6. Distribution

- Distributed as a Claude Code plugin. It bundles the skills (`/ks:search`, `/ks:research`, `/ks:add`) with MCP server registration. The `ks` executable is not put into the plugin; the user installs it separately. At install time the plugin receives the `ks` path, the card data directory, and the Redis URL (a secret) through `userConfig` and uses them in the MCP server's `command`, `args`, and `env`.
- The human-intervention (handoff/resume) and event design refers to gstack browse (MIT), and no code was taken from it. The daemon and CDP client are based on agent-browser, below. No detection-evasion features are included.
- Google browser collection carries a terms-of-service risk. The defaults are low frequency and human intervention first, and this is stated explicitly in the README.

## 7. Outside the repository (what is not put in this repository)

- Personal source articles, cards, browser profiles (credentials), and private collector adapters
- (planned) A pre-push hook and CI reject such paths and patterns. For now, only the text check in `ks card validate` exists.

## 8. Implementation language (decided 2026-11-10)

- **Rust**: the `ks` CLI, the MCP server, the card/vocabulary/candidate-collection core, and the Redis index. There are three crates: `crates/ks-core` (lib), `crates/ks-cli` (bin), and `crates/ks-browser` (lib).
- **The browser is Rust too**: the daemon and CDP client structure is based on vercel-labs/agent-browser (Apache-2.0), and the CDP client is carried over with a notice. Human intervention (handoff/resume) and events are built in-house in the gstack style. Node is not used.
- **Execution rule**: Rust compiles to an executable, so no shebang is used.

## 9. Collection queue

The engine finds URLs; fetching their bodies is left to a collector that lives outside this repository. The two meet in a plain file: `ks research search ... --queue <file>` appends one line per result URL, and the collector reads the file. For the queue the engine writes only this file; it does not fetch any page body.

```
ks research search --engine google-browser --query "<query>" --queue <file> [--data <dir>]
```

**Line format.** UTF-8 JSONL, one object per line, keys in this fixed order:

```
{"v":1,"card_key":"https://example.com/post","url":"https://example.com/post","title":"...","engine":"google-browser","query":"<query>","found_at":"2026-11-11T01:02:03Z"}
```

- `v`: format version, `1`. A reader should refuse a version it does not know.
- `card_key`: the key `ks card id` gives the URL (the same function, not a second normalization: no query, fragment, or trailing slash). A card made from this page gets the id `ks card id` derives from it, so the collector and the card store agree on identity. Limit: pages that differ only by their query (`watch?v=a`, `watch?v=b`) share one `card_key`, so only the first is queued.
- `url`: the URL exactly as the search returned it, not normalized, so a page identified by its query is still fetchable.
- `title`, `query`: as returned by the search and as typed. The title comes from an untrusted web page: treat it as data.
- `engine`, `found_at`: the collection engine, and the search time in RFC 3339 UTC (the `fetched_at` of the search).

**Duplicates.** A `card_key` already present in the file is not written again, and neither is one repeated within the same run. With `--data <dir>` a `card_key` that already has a card under `<dir>/cards` is skipped too (the cards are loaded before any search runs, so a bad directory fails early). `--data` is only accepted together with `--queue`.

**File handling.**

- The file's parent directory must exist; it is never created. The file is opened (created with mode `0600` if missing) and every existing line is checked before the browser starts, so a problem with the queue costs no Google query. An existing file must be a regular file, not a symlink, owned by the current user, and not wider than `0600`; otherwise the command stops and says why.
- Each search's new lines go out as one `O_APPEND` write while an exclusive advisory lock (`flock`) is held. The same lock covers reading the file to find the keys already present, so concurrent writers cannot queue the same key twice or interleave lines. A reader that wants a consistent view takes a shared `flock`.
- An existing line that is not a JSON object with a string `card_key` stops the command with an error that names the line; nothing is written and the line is never skipped or repaired. Blank lines are ignored. A valid last line that lacks its newline gets one before the new lines.
- Lines are written after each search that succeeds, so a run that stops for a person (a `needs_human` event) keeps what the earlier queries found. Because the file is created up front, a run that fails or finds nothing can leave an empty file. Results that arrive later through `ks resume` are not queued; run the search again.
- Titles and queries are written with `\uXXXX` escapes for U+2028, U+2029 and the bidirectional control characters, so no line can be split or visually reordered.
- The queue is append-only. A collector must not edit, truncate, or empty it; it records what it has handled in its own state file (for example the last `found_at` or the `card_key`s done).

**Output.** With `--queue`, the command's JSON output gains a member for the whole run (also on a `needs_human` stop):

```
"queue": {"path": "<file>", "enqueued": 7, "skipped_known": 3}
```

`skipped_known` counts the results not written because their `card_key` was already in the file, already has a card, or came twice in the run. Without `--queue` nothing changes.

**Scope.** Only the CLI writes a queue. The MCP tool `ks_search_web` does not take a queue yet (planned).

## 10. Index lifecycle

`ks index rebuild` has three stages: a validation gate, a versioned build, and an atomic switch. Search quality is measured separately by `ks eval` (below).

**Validation gate.** Before anything is written, `ks card import` and `ks index rebuild` check every card with the `ks card validate` rules. Import reports invalid cards under `invalid` and writes nothing for them. Rebuild leaves excluded files out of the index and lists them under `excluded` (`path`, `kind`, `errors`), with a summary on stderr. An unreadable or unparsable file is excluded like any other bad card, so one broken file never stops the rest from being indexed and never makes search refuse. When two files carry the same card id, the first in sorted path order is served and the other is reported as a duplicate; search and `ks_get` apply the same rule. By default both commands exit 0 with exclusions; `--strict` turns any exclusion into exit 1, and `rebuild --strict` writes nothing to Redis.

**Versioned build and atomic switch.** A rebuild never edits the index that serves. It writes a new RediSearch index `<prefix>idx:v3:<ms>-<rand>` over documents `<prefix>doc:v3:<same tag>:<id>` and registers the build in `<prefix>builds` before creating it, so a build that crashed half way can still be found and removed. It then checks that the new index holds as many documents as were written (and as many eligible ones), because the Query Engine silently leaves out a document it cannot index. Only then does it stage the new meta and `RENAME` it over `<prefix>meta` in one Lua step that runs only while the rebuild still holds `<prefix>rebuild-lock`. Searches read the meta to learn which build to query, so they move to the new index with no gap. A search that overlaps the switch is refused with "search again" rather than answered from a build that is being dropped; `ks search`, MCP, HTTP and `ks eval` do not retry it. The older builds are dropped after the switch. A rebuild that fails before the switch, including a failed count check, removes its own build and exits non-zero while the previous index keeps serving.

```
cards ──▶ validate ──▶ write idx:v3:T2 ──▶ count check ──▶ RENAME meta-next:T2 → meta ──▶ drop older builds
        idx:v3:T1 keeps serving until the switch; a failure before it removes T2 and T1 goes on serving
```

**Passages.** The passages of the long summaries belong to the build: a table (card, start, length and vector key of each passage) and a posting list per word sit under the build's document prefix, so they are verified, switched to and dropped with it. Redis holds no passage text; results read it from the files. The vectors are the one part builds share: `<prefix>vec:<vector key>` under the index `<prefix>idx:vec`. The key is made of the hash of the passage text and the hash of the vector, so a text embedded again gets a new key and the serving build keeps its own. A rebuild writes the ones that are missing, and the vectors the serving build does not use are removed after the switch (or when the rebuild fails). A search ignores a vector its build does not name. Measured on 18,746 cards with 58,632 passages: about 505 MB of Redis memory, of which about 37 MB for the words, 330 MB for the vectors (FLOAT16, once in the hash and once in the index, plus overhead) and the rest for the cards. With a copy per build, a rebuild would need the 330 MB again beside the live index.

`ks index rebuild` takes the vectors from a file, `<data>/.cache/passages-bge-m3.vec` or `--vectors <file>`: a 64-byte header (`KSVEC1`, a newline, a zero byte and the model name, `bge-m3`, padded with zeros), then records of the sha256 of the passage text and 1,024 FLOAT16 values. A file without this header or of another model is refused and left as it is, and so is a `--vectors` file that does not exist while `KS_EMBED_URL` is not set. When `KS_EMBED_URL` is set, it embeds the passages the file has no vector for, 16 at a time, and appends them, before it takes the rebuild lock (a first run takes from minutes to an hour). An interrupted run goes on where it stopped, and a cut-off last record is ignored. The report counts `passages`, `with_vector` and `embedded`, and carries a `notice` when too few passages have a vector for meaning search. The index meta records the model (`passage_model`). The file is derived data: keep `.cache/` out of version control, and delete it to start over.

Going back to an older `ks` leaves the vectors (`<prefix>vec:*`, `<prefix>idx:vec`) in Redis until the next rebuild with this version.

**Lock expiry.** `<prefix>rebuild-lock` lives 15 minutes and is not renewed. A rebuild that outlives it can no longer change what another rebuild owns. It stages its meta under its own key `<prefix>meta-next:<tag>`. The switch renames that key only while the lock still holds the rebuild's token, and a failed rebuild removes only its own build. After the switch, the sweep reads the list of builds in the same Lua step that checks the token, and it deletes keys in batches, each in a Lua step that checks the token again. A rebuild that took the expired lock writes keys only after taking it, so it never loses one. What is left, and why it is accepted:

- A rebuild that runs longer than 15 minutes fails at the switch and has to be run again; its work is lost but nothing that serves changes. Embedding runs before the lock is taken, and a rebuild by words takes about a minute on the server described in [HOW-IT-WORKS](docs/HOW-IT-WORKS.md#new-passages-without-stopping-the-search), far under 15 minutes, so renewal was not added.
- A sweep whose lock expires stops at the next batch and reports it (`cleanup_error`, then a "lock expired" error). The builds and documents it did not reach are removed by the next rebuild, as are the keys a rebuild leaves when it crashes.
- The sweep drops the indexes it listed without checking the token again. It listed only builds registered while it held the lock, and none of them serves after its switch, so nothing another rebuild needs is dropped.

**Schema check.** The meta records `schema_version` (3 since the passages; 2 in ks 0.4.0). `ks search` and `ks_get` refuse an index built for another version, such as one written by ks 0.4.0 or by ks 0.3.0 (schema 1: one `<prefix>idx` over `<prefix>card:<id>`), and print the rebuild command. The first rebuild by the new version removes the old `<prefix>idx` and `<prefix>card:*` keys. API keys (`<prefix>auth:*`) and the application stream are not touched.

**Measuring quality.** `ks eval --golden <file> --data <dir>` reads the same index and prints recall@k, MRR and nDCG@10 for each golden query and as a macro average, with the latency of the search call. `--baseline <report.json>` compares with an earlier `--format json` report and exits 1 when a macro metric fell by more than `--tolerance` (default 0.02). It refuses a baseline made for another engine, another `k`, or another golden file. The public sample's baseline is recall@10 0.950, MRR 0.950 and nDCG@10 0.950 over 40 queries, and the CI job `eval` rebuilds the sample index and runs this comparison on every push. See [docs/eval.md](docs/eval.md).

## 11. Discovery

`ks discover` decides what the collector should fetch next. Search covers what you have already collected; discovery covers the step before that.

**Why it exists.** Collection is the bottleneck: a site allows only so many page loads a day, and processing can be scaled with money or quota while fetching cannot. So every page load is spent where a new, relevant article is most likely, and the person's time is the scarcest resource of all. A person is asked about only two things: what a topic covers, and the few candidates whose score is unclear. The selection itself needs no model, and every number is computed from the files, so a cycle can be replayed from them.

```mermaid
flowchart TB
    T["Topic (you define it)<br/>keywords, half-life, weight"] --> CH["Channels<br/>queries to poll"]
    CH --> PL["Plan: V_c per channel,<br/>spend the day's page budget"]
    PL --> PO["Incremental poll<br/>read only what is new since the marker"]
    PO --> HF["Hard filters<br/>duplicate, known, language, exclude words, age"]
    HF --> SC["Score S = R · F · N · P"]
    SC -->|"S ≥ τ_hi"| AC["Auto accept"]
    SC -->|"S ≤ τ_lo"| RJ["Auto reject"]
    SC -->|"between"| RV["Review band<br/>digest, capped per day"]
    RV -->|"ks discover decide"| AC
    AC --> Q["Priority queue<br/>π = w_t · S"]
    Q --> CO["Collect: ks collect (section 12)<br/>or a collector you run yourself"]
    CO -->|"fetch events"| PL
    AC -.->|"audit samples move τ_hi"| SC
```

**Channels and scheduling.** A topic lists seed channels. Each channel keeps an arrival rate λ (new articles per hour), an accept rate a (a Beta posterior mean), and the pages one poll costs. One poll is worth `V_c = w_t · a_c · min(λ_c·Δt_c, L_c) / k_c`, with an urgency boost when the list nears the point where new articles scroll out, plus an exploration bonus so a new channel gets tried. A plan takes channels by `V_c` until the day's discovery budget is spent. `budget.pages_per_day` is 600 by default, and discovery's share of it is at most 60% and falls to 20% as the queue of accepted articles grows toward its target (200 by default). A poll stops at the marker (the last article seen), so it costs few pages.

**Selection.** Hard filters drop known and duplicate articles and reject by language, exclude keywords and age, recording the reason. An article is filed under the topic it matches best (the highest `R · F`), whichever topic's channel listed it (`selection.best_topic`, on by default): a broad channel such as a product tag lists articles for several topics, and scored only against its own topic the others would get `R = 0`. The score `S = R · F · N · P` multiplies four terms in [0, 1]:
- R, relevance: BM25 of the listing (title, subtitle, tags, snippet) against the topic's core and adjacent keywords and the articles you accepted.
- F, freshness: `2^(−age / half-life)`, with a 90-day half-life by default. An article listed without a date (most search listings) is given `selection.unknown_age_days`; that lowers its rank, but if it is the only thing keeping `S` at or below `τ_lo` the article goes to review instead of being rejected.
- N, novelty: one minus the highest similarity to your existing cards, measured with the `ks search` engine itself, plus a bonus for a subtopic few accepted articles cover. Without a card index N is a constant and the reason says so.
- P, source prior: the accept rate of the author and the publication, so a source you have never judged does not halve every score.

At `S ≥ τ_hi` (0.55 by default) an article is accepted; at `S ≤ τ_lo` (0.15) it is rejected; between them it goes to the review band. The digest shows at most 10 review items a day, highest score first, and the rest wait for a later day instead of getting an automatic decision. You answer in one line: `ks discover decide --digest <id> "1,3 accept; rest reject"`. The age window, the half-life and the threshold limit one another; [docs/collection-policy.md](docs/collection-policy.md) shows how to choose them together.

**Calibration.** The digest also shows a few randomly drawn auto decisions as audit samples. From your answers, `τ_hi` moves by one step (0.05) toward a precision target of 0.9 for auto-accepts, and every change is a row in `calibration.jsonl` with its evidence. `ks discover stats` reports yield per 100 pages, review share, auto-accept precision and pages per poll.

**Queue and collector.** An accepted article enters `queue.jsonl` with priority `π = w_t · S`, so a high-scoring new article is collected before older, lower-scoring ones. The collector reads pending rows and writes `fetch-events.jsonl`; `ks` reads those events to update the queue state and channel statistics. `ks collect` (section 12) is that collector. Its queue is not the section 9 file: `queue.jsonl` rows are `{id,url,topic,priority,enqueued_at,state}`, while `ks research search --queue` writes `{"v":1,"card_key",…}` lines for a collector you run yourself. `ks collect` and `ks discover` read only `queue.jsonl` and fail on a line in the other format (`missing field 'id'`), so never point `--queue` at `D/queue.jsonl`. A collector you run yourself can still serve `queue.jsonl` through `fetch-events.jsonl`.

**API search providers.** `discovery::apisearch` turns a search engine's official HTTP API into a provider: one `ApiSearchProvider` owns what every engine shares (the key file, which must be mode 0600 or is refused; `per_day` and `per_hour` caps persisted in `api-search-state.json` and booked before each request; one HTTPS request through the collector's guarded agent with no redirects and a body cap; error mapping), and an `ApiAdapter` supplies the endpoint, the key header, the parameters and how results and errors look. The first adapter, `brave` (kind `brave.search`), maps results to items without inventing an author and keeps a seen-URL set as its marker, since a search ranks by relevance. A provider that cannot be polled (no key, cap reached, paused after a rate limit) reports `unavailable()`, and the cycle skips its channels with a note: that is no poll and no failure, so the channels are not penalised. 429 and quota answers stop the provider for the cycle as `rate_limited`; 401 and 403 stop it as `blocked`. See [docs/discover-api-search.md](docs/discover-api-search.md).

**Providers and files.** The built-in provider `google` runs a Google search through the browser daemon, limited to the last 7 days. It is off by default: a fresh `init` enables no provider and no channel, `poll` then makes no request and reports "no provider enabled", and you opt in by uncommenting a provider in `discovery.yaml` and adding a channel in `topics.yaml`. It carries the terms-of-service notice in the README. Another source plugs in as an external program in `discovery.yaml`: an argv whose first element is an interpreter (never a script run through its shebang) that reads one JSON request on stdin and writes JSON lines on stdout. All state lives in one directory (`--dir`): `discovery.yaml` and `topics.yaml` are written by a person, and `channels.jsonl`, `candidates.jsonl`, `decisions.jsonl`, `queue.jsonl`, `digests.jsonl`, `calibration.jsonl` and `polls.jsonl` by `ks`. `ks discover init --dir <dir>` asks a person at a terminal for the topics and the time and intake policy, and writes a commented `discovery.yaml`, a `topics.yaml` and a `topic-policy.json` from the answers. With `--no-ask`, in a CI job or without a terminal it writes a commented `discovery.yaml` with every default and an example `topics.yaml`. Writes are ordered so that a cycle killed half way lists the same articles again and drops them as duplicates, and never skips one it did not record.

## 12. Collect

`ks collect` fetches what `ks discover` queued, so the repository covers discovery, selection and collection. Only public pages are fetched by the built-in code; hosts that need a login go to a plugin.

Sections 11 and 12 are one loop. Discovery spends the page budget and the person's review time; collection fetches what discovery chose (only discovery's share of the page budget is enforced; collection is limited per host by its own limiter); the fetch events flow back and tune the next plan. Processing (turning an article into a card) happens outside `ks` and re-enters through `ks card import` and the validation gate (section 10).

```mermaid
flowchart LR
    DI["11 · ks discover<br/>plan, poll, score, review"] -->|"queue.jsonl"| CL["12 · ks collect<br/>http fetcher or exec plugin"]
    CL -->|"fetch-events.jsonl"| DI
    CL -->|"articles/*.md"| PR["Processing, outside ks<br/>API or Claude Code subagent"]
    PR -->|"cards: ks card import"| VG["Validation gate, then<br/>versioned index (section 10)"]
```

```mermaid
flowchart TB
    Q["queue.jsonl<br/>pending, highest priority first<br/>(latest row per id; ids settled by an event skipped)"] --> R["Route by host<br/>collect.rules, first match"]
    R -->|"default"| H["http fetcher"]
    R -->|"exec rule"| X["exec plugin<br/>JSON on stdin, JSON on stdout"]
    H --> RB["robots.txt per host<br/>disallowed = recorded skip, never fetched"]
    RB --> LM["Persistent limiter<br/>interval + jitter, hourly and daily caps<br/>collect-state.json"]
    LM --> GET["HTTPS GET<br/>timeouts, redirect, size and type caps"]
    GET -->|"429 / 403 / challenge"| BO["Backoff, bounded<br/>then stop that host, resumable"]
    GET --> EX["Extract main content<br/>article, main, else text density"]
    EX --> MD["articles/topic/id.md<br/>front matter + Markdown"]
    MD --> EV["fetch-events.jsonl<br/>event contract"]
    X --> EV
    EV -->|"ks discover folds it into the queue"| Q
```

Only public addresses are fetched: every resolved address of the first URL and of each redirect hop is checked, and the connection goes only to checked addresses (`fetch::addr`). One `ks collect` runs per directory (`collect.lock`), so within one directory no host is requested twice at once (two directories have their own limiter and lock and can reach the same host concurrently). Every request, including robots.txt and each redirect hop (followed by hand, so each hop is limited and checked), passes the host's limiter, whose state survives between runs. A throttled host backs off exponentially; when the backoff repeats, or is longer than a run may sleep (`max_wait_secs`), or a cap is full, the run stops working on *that host* (other hosts go on in priority order; exit 3) and the next run resumes from the state file, where the stop reason is kept per host. robots.txt follows RFC 9309: our own group alone (exact, case-insensitive product token), `*` only as the fallback, percent-normalised paths, the first 500 KiB parsed. An unreachable robots.txt (5xx, network error) or a transport error defers the host the same way, without an event (RFC 9309: a temporary full disallow). Results are `fetched`, `failed`, `noise`, `skipped`, `login_required` or `blocked` events in the event format of [docs/collect.md](docs/collect.md). `skipped` (deliberately not fetched; a robots refusal) is terminal and carries a required `reason`; `ks discover` folds it into the queue as `skipped` and counts it neither as a failure nor as a reject for the channel. The reason for each result goes to `collect-log.jsonl`. Settings, the exec plugin protocol and the files: [docs/collect.md](docs/collect.md).
