# Discovery through a search API (`brave.search`)

`ks discover` can read search results from the Brave Search API instead of driving a browser at Google. A key replaces the browser profile, so a poll runs unattended, meets no CAPTCHA, and stays within the API's terms.

## Source of the API facts

Read on **2026-12-09** (reading only; the API itself was never called):

- Web Search overview: <https://api-dashboard.search.brave.com/app/documentation/web-search/get-started>
- Rate limiting guide: <https://api-dashboard.search.brave.com/app/documentation/web-search/rate-limiting> (the "Guides › Rate limiting" page)
- OpenAPI spec, version 1.0.0: <https://api-dashboard.search.brave.com/openapi.json> (parameters, `SearchResult`, `Profile`)

`chub search "brave search api"` found no Brave entry, so the official pages were used. Check them again before you rely on a field: the API is versioned and changes.

What the client uses:

| Item | Value |
|---|---|
| Endpoint | `GET https://api.search.brave.com/res/v1/web/search` |
| Auth | header `X-Subscription-Token: <key>` (never in the URL) |
| Query parameters sent | `q` (≤ 600 characters, ≤ 75 words), `count` (1–20), `freshness`, `text_decorations=false` |
| `freshness` values | `pd` 24 h, `pw` 7 days, `pm` 31 days, `py` 365 days, or `YYYY-MM-DDtoYYYY-MM-DD` |
| Result list | `web.results[]`; each has `title`, `url`, `description`, `page_age`, `profile.name` |
| Rate-limit answers | `429` with `error.code` `RATE_LIMITED` (per second, retry after the first value of `X-RateLimit-Reset`) or `QUOTA_LIMITED` (monthly, do not retry soon); `402` `CREDIT_EXHAUSTED` / `USAGE_LIMIT_EXCEEDED`. No `Retry-After` header |
| Key errors | `401` / `403` (the exact `error.code` is UNVERIFIED; ks treats the status as the signal) |

**UNVERIFIED** (not confirmed in the pages above; marked in the code too):

- The exact time zone and format of `page_age`. It is documented as "the page's date, based on its published or last modified date". ks accepts an ISO date-time, reads a zone-less one as UTC, and stores null for anything else.
- That `profile.name` is a publication name. ks stores it as `publication` when present.
- Whether web results ever carry an author. The spec's `SearchResult` has none, so `author` is always null.
- The `error.code` and body of `401`/`403`, and of `422`.
- Which plans allow which `count`; a plan may ignore parameters rather than error.

## Setup

1. Get a key: create an account at <https://api-dashboard.search.brave.com>, subscribe to a Web Search plan, and create an API key. Plans and prices change; read the pricing page. A free plan, if offered, may be small.
2. Save it as the only line of a file readable by you alone:

   ```sh
   mkdir -p ~/.ks/keys && chmod 700 ~/.ks/keys
   ( umask 077; pbpaste > ~/.ks/keys/brave-search.key )   # or write it with your editor
   chmod 600 ~/.ks/keys/brave-search.key
   ```

   A key file with any group or other permission, a symlink, or a file owned by another user is **refused**. ks opens the file once and checks the open file, which is the file it reads. The provider sends nothing and is reported `blocked` (`ks discover poll` exits 3) until you `chmod 600` it. The key is never printed, logged, or stored anywhere else.
3. Add the provider to `discovery.yaml` and a channel of kind `brave.search` (the channel arg is the query, with the usual operators such as `site:medium.com`):

   ```yaml
   providers:
     brave:
       builtin: brave
       kinds: [brave.search]
       api:
         key_file: ~/.ks/keys/brave-search.key   # default
         per_day: 50        # queries per UTC day
         per_hour: 10       # queries per rolling hour
         freshness: pw      # pd | pw | pm | py | YYYY-MM-DDtoYYYY-MM-DD
         count: 20          # results per query, 1..20
         timeout_secs: 20
   ```

   Unknown keys are errors. A kind can be served by one provider only, so enable only one provider per kind. A fresh `ks discover init` enables none: Brave is on only after you uncomment it here and add a `brave.search` channel to `topics.yaml`.
4. Check: `ks discover providers --dir D` shows `key_present: true`, the endpoint (always the URL above), the queries used today and the last status.

## The caps

`per_day` (UTC calendar day) and `per_hour` (rolling) count every request ks sent, answered or not, and persist in `D/api-search-state.json`, so they hold across runs and processes. The request is booked on disk before it is sent; if the state cannot be written, nothing is sent. The booking carries the time the request is sent. That time is read under the directory lock, just before sending, and not when the run started, so slow providers earlier in the cycle or a wait for the lock do not make the hour or the day look emptier than it is. A booking dated after the current time (the clock stepped back, or a `--now` replay at an earlier time) counts for both the rolling hour and today. A clock that goes back can therefore keep the provider capped for longer, but it never lets more requests out, and the cap note then says `N booked after …: did the clock step back?`. When a cap is reached the provider's channels are skipped with a note (`skipped: … per_day cap reached`), not failed, and the next day or hour continues. The state is written owner-only (0600), never through a symlink, and synced before it replaces the old file. A request stays *unsettled* in the state until its outcome is recorded. If the outcome is lost (the state could not be written, or ks was killed mid-request), the provider fails closed: it waits 12 h, as after a quota answer, and the note says `was not recorded`. If you know the request ended harmlessly (for example, you interrupted ks), remove the `unsettled` line of that provider in `api-search-state.json`. Do not delete the file: that also resets the caps. `ks discover providers` shows in `unavailable` what a poll would skip with now. Set the caps below your plan's limits. The plan's own monthly quota is the API's to enforce: ks only reacts to its `429`/`402` answer.

## What happens on each outcome

| Outcome | Result |
|---|---|
| No key file, or empty | poll skipped, note `no key: <path> does not exist`; no request; not a failure |
| Key file mode not 0600 | skipped and reported `blocked` (exit 3), note says `chmod 600`; the key is not read into a request |
| `api-search-state.json` damaged or unreadable | skipped and reported `blocked` (exit 3), note says `damaged`; no request |
| the booking cannot be written | no request; reported `blocked` (exit 3), note says `no request sent` |
| the outcome cannot be written after a request | the poll reports `this outcome cannot be saved`; the booking stays unsettled, and later runs wait 12 h as after a quota answer |
| Cap reached | skipped with the cap named |
| `429` `RATE_LIMITED` | `rate_limited`, `retry later`; the provider pauses for the `X-RateLimit-Reset` seconds (1 s – 1 h) |
| `429` `QUOTA_LIMITED`, `402` | `rate_limited`, `retry later`; paused 12 h per check |
| `401`, `403` | `blocked`: "check the key"; `ks discover poll` exits 3 |
| redirect, bad JSON, too large, `5xx`, timeout | `failed` |

A request that went out costs one page of the day's discovery budget whatever its answer, because the API counted it. Only the API's short `error.code` (for example `RATE_LIMITED`) is kept in notes. Its free-text `detail` is never printed or stored, since it could echo the key in a changed form.

A skip is not a poll: it writes no `polls.jsonl` row, so the channel's statistics are untouched. This covers every case where nothing was sent, including those reported `blocked`. A skip also costs other providers nothing. The cycle asks every provider whether it can poll before it plans. The channels of a provider that cannot poll (no key, a cap, a pause) take no pages from the day's budget and no `--max-channels` slot, so the other providers' channels are planned as if they were not there. The same holds for a provider that reaches its cap or stops during the run: its remaining channels hand their pages to the next channel that fits. `ks discover plan` shows such channels with `skipped: <why>`.

## What is sent

One HTTPS request per poll to `api.search.brave.com` and nowhere else: the channel's query, `count`, `freshness`, and your key in `X-Subscription-Token`. Nothing from your cards or topics goes along. The endpoint is fixed: exactly `https://api.search.brave.com/res/v1/web/search` (scheme, host, default port and path). `discovery.yaml` has no endpoint key, and `collect.allow_http` does not apply to it. Only the test suite points a provider at a fake API on `127.0.0.1`, through the environment variable `KS_TEST_BRAVE_ENDPOINT`, which must carry the same path. Never set that variable outside tests. `ks discover providers` shows the endpoint in effect; redirects are never followed (so the key cannot be sent elsewhere); proxies are ignored; the host's addresses go through the same public-address guard as `ks collect`; responses are capped at `collect.max_bytes`. Every message ks prints or stores is scrubbed of the key, and the tests check this. The API's free-text error details are never kept (see above).

The titles and snippets that come back are untrusted web text: ks treats them as data, as with every provider.

## Mapping

| Item field | From |
|---|---|
| `url`, `title` | `url`, `title` |
| `snippet` | `description` |
| `published_at` | `page_age` as RFC 3339 UTC (a date alone is its midnight); null when it is not a date, or more than a day ahead |
| `publication` | `profile.name`, when present |
| `author` | always null |

Titles, snippets and publication names become plain single lines. Entities are decoded once and HTML tags removed after that, so an encoded tag never turns back into markup. Control and bidi characters become spaces, and the text is cut to 300 characters (title, publication) or 1000 (snippet).

Results are not cut at a position marker (a search ranks by relevance); URLs already known are dropped as duplicates, and a known URL among the results sets `reached_marker`.

## A live check (two queries)

Put one channel in a throwaway directory and poll it twice at most:

```sh
ks discover init --dir /tmp/ks-brave-check      # then edit discovery.yaml and topics.yaml as above
ks discover poll --dir /tmp/ks-brave-check --max-channels 1
ks discover providers --dir /tmp/ks-brave-check
```

`providers` should show `used_today: 1` and a last status starting `ok (N items)`.
