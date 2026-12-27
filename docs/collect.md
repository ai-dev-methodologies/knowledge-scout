# ks collect

`ks collect` fetches the articles `ks discover` queued. It reads only `D/queue.jsonl` (rows `{id,url,topic,priority,enqueued_at,state}`). The `ks research search --queue` file (`{"v":1,"card_key",…}` lines) is a different format for an external collector: never append it to `D/queue.jsonl`, or `ks collect` and `ks discover` fail with `missing field 'id'`. The directory `D` of discovery (`--dir D`) holds all state.

```
ks collect run --dir D [--max N] [--dry-run]   # fetch pending queue rows, highest priority first
ks collect fetch <url> --dir D                 # one URL now, through the limiter and robots.txt
ks collect status --dir D                      # pending, queue and event counts, per-host limiter state
```

Exit codes: 0 ok, 2 error, 3 some rows were left for a later run (a host deferred, backed off or capped, a signed-out plugin; `stopped` and `hosts_stopped` in the JSON say which and why). A stop applies to one host (or one plugin) only: the run goes on with the other hosts' rows in priority order, and the stopped host's rows are reported as `deferred` (no event). A dry run prints which fetcher would take each row and changes nothing.

Only one `ks collect` runs per directory (`D/collect.lock`). The lock and the limiter state are per discovery directory: two directories (two research projects) running `ks collect` at the same time each have their own limiter and can request the same host concurrently. Run collections for different directories one after another (for example from one scheduler job). `fetch` for a URL that is not in the queue uses the topic `adhoc`; its event is recorded like any other (`ks discover` counts it as unknown).

## What a run reads and writes

| File | Who writes | Content |
|---|---|---|
| `D/queue.jsonl` | `ks discover` | read: rows with the latest state `pending`, minus ids whose latest fetch event is `fetched`, `failed`, `noise` or `skipped` (discover has not folded it in yet). Order: priority, oldest, id. |
| `D/fetch-events.jsonl` | `ks collect` and plugins | `{id, url, event, path?, sha256?, title?, reason?, at}` with `event` = `fetched`, `failed`, `noise`, `skipped`, `login_required`, `blocked`. `skipped` means deliberately not fetched (robots.txt disallows it); it is terminal and `reason` is required. `ks discover` folds it into the queue as `skipped` and does not count it as a failure or a reject. Absent optional fields are not written. `path` is relative to `D` when the file is under it. `blocked` and `login_required` leave the queue row pending. |
| `D/<out>/<topic>/<id>.md` | the fetcher | the article (default `out: articles`) |
| `D/collect-log.jsonl` | `ks collect` | `{at, id, url, fetcher, result, detail}`: the reason for each result. `result` adds `skipped_robots` (a `skipped` event), `rate_stop` and `deferred` (no event; the row stays pending) to the event names. |
| `D/collect-state.json` | `ks collect` | the limiter: per host the request times of the last 24 h, `next_at`, `blocked_until`, `throttles`, and `stop` (`{at, kind, detail}`: why the last run stopped working on the host; cleared by the next normal answer). A damaged file is an error, never reset silently. Each request is booked and saved (written, fsynced, renamed) before it is sent; when the file cannot be saved, nothing is sent (`rate_stop` for that host). Times in the future left by a clock that jumped forward are clamped before use (request times dropped, `next_at` to one interval plus jitter, `blocked_until` to `backoff_max_secs`), so a skewed clock cannot block a host for longer than that. |

## Settings (`collect:` in `discovery.yaml`)

Unknown keys are errors. Everything is optional; these are the defaults.

```yaml
collect:
  out: articles                 # relative to D
  user_agent: "knowledge-scout/<version> (+https://github.com/ai-dev-methodologies/knowledge-scout; ks collect)"
  allow_http: false             # TEST ONLY: plain http and the literal host 127.0.0.1 (the in-process test server)
  timeout_secs: 20
  max_redirects: 5
  max_bytes: 2097152            # larger bodies are refused
  content_types: [text/html, application/xhtml+xml]
  min_chars: 200                # less extracted text is `noise`
  rate:
    min_interval_secs: 5        # between two requests to one host
    jitter_secs: 3              # random 0..3 s added to each interval
    per_hour: 60                # requests per host, robots.txt included
    per_day: 400
    backoff_base_secs: 60       # after a 429/403/challenge: 60, 120, 240 ... s
    backoff_max_secs: 3600
    max_throttles: 3            # throttles in a row before the run stops using that host
    max_wait_secs: 120          # a longer wait stops that host for the run instead of sleeping
  rules:                        # first matching rule wins; no match = built-in http
    - hosts: ["*.example.com", "docs.example.org"]        # `*.x.com` = x.com and its subdomains
      fetcher: exec             # or http
      exec: [python3, /path/to/site_fetcher.py]         # interpreter first, never a script run through its shebang
      cwd: .                    # relative to D
      timeout_secs: 600
```

## The built-in http fetcher

- HTTPS only (`allow_http` is for tests). Only public addresses: the first URL and every redirect hop, robots.txt included, is refused when its host is, or resolves to, a loopback, private (10/8, 172.16/12, 192.168/16), shared (100.64/10), link-local (169.254/16, fe80::/10), unique-local (fc00::/7), unspecified, multicast, documentation or reserved address, IPv4 or IPv6, including IPv4-mapped (`::ffff:10.0.0.1`), NAT64 and 6to4 forms. Every address a name resolves to is checked, and the connection goes only to those checked addresses (no second lookup). A refusal is a `failed` event; nothing is connected. `allow_http: true` lets exactly the literal `127.0.0.1` through, nothing else (`localhost` and `[::1]` stay refused). No cookies, no login, no proxy, no JavaScript. A 401/402 or a redirect to a login page is `login_required`; ks never tries to get past a wall.
- robots.txt of the host is read once per run (up to 5 redirects). Only its first 500 KiB are parsed (the RFC 9309 §2.5 minimum parsing limit); a longer file is never refused or treated as “no rules”: the rules in that prefix apply, the line the limit cuts is dropped, and anything after it is ignored. Groups per RFC 9309: only the group(s) for the product token of `user_agent` apply (matched case-insensitively and exactly, so `scout` or `knowledge` never match `knowledge-scout`; groups for the same token are combined); the `*` groups apply only when no group names us. The two are never merged. The longest matching rule wins, Allow wins a tie, and `*` and `$` work. Rules and paths are compared percent-normalised (`/%7Eprivate` is `/~private`, `/café` is `/caf%C3%A9`, hex case does not matter; an encoded reserved character such as `%2F` stays distinct). A 4xx means no rules (RFC 9309 “unavailable”). A 5xx, a network error, more than 5 redirects or a redirect to a URL that is not fetched means “unreachable”: a *temporary* full disallow. The host's rows are `deferred` (no event, they stay pending) for this run, the other hosts go on, and the next run asks again. A disallowed URL is a recorded skip (`skipped` event with the reason, `skipped_robots` in the log) and is never requested.
- Every request passes the host's limiter (host and port). The wait is slept when it is at most `max_wait_secs`; otherwise the run stops working on that host (`rate_stop`, no event) and `stopped` names the reason and the time. A full `per_hour` or `per_day` cap does the same. 429, 403, a `cf-mitigated: challenge` header and pages that are a challenge (a `<title>` such as “Just a moment…” or “Attention Required! | Cloudflare”, or challenge markup such as `cf_chl_opt` or `g-recaptcha` on a page with less text than `min_chars`; an article that mentions CAPTCHAs or has a reCAPTCHA comment form is an article) back the host off exponentially. After `max_throttles` in a row the URL gets a `blocked` event and the run stops working on that host; `collect-state.json` remembers the backoff, and the next run resumes after it. A page that answers plain 403s (no challenge) again in the next run, after an earlier `blocked`, gets a `failed` event instead: it is forbidden, and it no longer holds up its host's queue.
- Redirects are followed by hand, up to `max_redirects`; each hop is limited and checked against robots.txt. A redirect into a host that an `exec` rule owns is handed to that plugin (it fetches the target URL; the event keeps the queued URL), so the built-in fetcher never requests a plugin's host and two limiters never share one.
- The content type must be in `content_types`; a body over `max_bytes` (by `Content-Length` or while reading) is refused. These are `failed` events with the reason in the log. A transport failure (DNS, refused, reset, timeout, a body cut short) is not: it defers the host like an unreachable robots.txt.
- Extraction: `<article>` (the longest), else `<main>`, else the element with the most paragraph text (text density); navigation, footers, asides, forms and scripts are dropped. The result is Markdown (headings, paragraphs, lists, code blocks, quotes, links, emphasis). Pages with less than `min_chars` of text are `noise`.
- The file starts with front matter: `url` (as queued), `canonical` (the page's canonical link, else the final URL), `title`, `author`, `published_at`, `fetched_at`, `sha256` (of the Markdown body) and `fetcher: "http"`. Values are JSON strings, which are valid YAML.

## The exec plugin protocol

**Politeness is the plugin's obligation.** ks does not put an exec plugin's requests through its limiter or robots.txt check (the plugin may need its own browser session and its own state). A plugin must keep the rules of [ARCHITECTURE.md](../ARCHITECTURE.md#12-collect) itself: one request at a time per host, every request through a persistent rate limiter, robots.txt respected for what it fetches, and exit 3 rather than waiting out a long limit.

For hosts the built-in fetcher must not or cannot serve (for example a site that needs a signed-in browser), an external program fetches one URL per invocation. Which sites you collect from, and whether their terms and robots.txt allow it, is for you to check. It runs through the same runner as discovery's external providers: its own process group, killed with all its children at `timeout_secs`, at most 16 MiB of stdout, no environment variable naming Redis.

stdin, one JSON line:

```json
{"version":1,"op":"fetch","id":"0123456789abcdef","url":"https://…","topic":"agent-memory","out_path":"/abs/D/articles/agent-memory/0123456789abcdef.md"}
```

The plugin writes the article to `out_path` and prints one JSON line on stdout; only the last non-empty line is read:

```json
{"type":"result","event":"fetched","path":"optional","sha256":"optional","title":"optional","detail":"optional"}
```

`event` is `fetched`, `failed`, `noise`, `login_required` or `blocked`. For `fetched` the file must exist (`sha256` is computed from the file when omitted). A reported `path` (relative to `cwd`) must be `out_path` itself after resolving links and `..`; any other file is a `failed` result, so a plugin cannot record `/etc/hosts` or a file outside `<out>` as an article. Line breaks and control characters in `title` are flattened to single spaces.

| Exit code | Meaning | What ks does |
|---|---|---|
| 0 | done; the result line says how | records the event and goes on (`blocked` stops using this plugin for the run) |
| 3 | resumable stop (rate limit) | stops using this plugin for the run, writes no event; the article stays pending |
| 4 | blocked or signed out | records `login_required` (if the result says so) or `blocked`, stops using this plugin for the run |
| other, a timeout, no result line | failure | `failed` event with the reason (and the last stderr line) |

The run is done when the plugin process exits and its pipes are drained; a helper it started in another process group (a browser launched with `setsid`) that still holds stdout open does not delay the result. Helpers should still close or redirect their stdio.

The plugin owns its own rate limiting (for example in its own state file); ks only guarantees one plugin call at a time per directory. A script is never run through its shebang: `exec` starts with an interpreter, e.g. `[python3, site_fetcher.py]`.

## Not in this version

The exec plugin protocol has no `skipped` result yet (a plugin reports `failed` or `noise`). A browser-rendered fetcher (JS pages through the ks browser daemon), per-rule rate settings, a persistent robots.txt cache across runs, non-UTF-8 charsets (bodies are read as UTF-8 with replacement), and an HTTP proxy.
