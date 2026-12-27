# Collection and currency policy

[README](../README.md) | English | [한국어](ko/collection-policy.md)

This page is for you if you run discovery and collection for your own card pool. For each topic you decide which articles to take in and how long what they say stays current. Part of that is a setting in `ks`. The rest you apply in your own pipeline, and each rule below says which.

The page describes `main`. `--topic-policy`, `selection.best_topic` and keeping an undated article for review instead of rejecting it for its assumed age are newer than the v0.4.0 release.

`ks discover init`, run at a terminal, asks you for the choices on this page: the topics, each one's currency limit and collection window, the acceptance threshold, the half-life the window then needs, and automatic tag expansion. It writes them into `discovery.yaml`, `topics.yaml` and a topic policy file. A `discovery.yaml` that is there already is kept, and its threshold and tag expansion are not asked. A directory that already holds either of the other two is refused. Each proposal says where it comes from: the table below, the example policy file on this page, the engine's default or the half-life formula. It does not propose the 1,460-day windows, and for a pace between fast and durable, which the table does not have, it proposes a currency limit of 365 days. `ks discover stats` lists a window that is out of reach under `window_notes`. Both are newer than v0.4.0.

## Give each topic two numbers

The collection window is the oldest a dated article may be when you collect it. An article listed without a date passes it, whatever its real age. The currency limit is the age past which a search tells the reader to check what the card says.

| | Collection window | Currency limit |
| --- | --- | --- |
| Setting | `max_age_days` in `topics.yaml` | `current_days` in the topic policy file |
| When a topic sets nothing | 365 days (`null` turns the window off) | the file's `default_current_days` |
| Used by | `ks discover poll`, on each listed article | `ks_search`, when the server runs with `--topic-policy` |
| Effect | an older article is rejected | the card is marked `beyond` |

The two answer different questions. You may want four years of cases about a slow field and still want a year-old claim about a model checked. You may also collect only the last 90 days of a topic you have followed for a year, while its older cards stay current for longer.

```mermaid
flowchart LR
    L["listed article"] --> W{"dated and older than<br/>max_age_days?"}
    W -->|"yes"| R["rejected"]
    W -->|"no, or no date"| S{"score S"}
    S -->|"at or above tau_hi"| F["ks collect"]
    S -->|"between"| H["a person decides"]
    S -->|"at or below tau_lo"| R
    H -->|"accept"| F
    F --> D["outside ks:<br/>date check, daily cap"]
    D --> C["cards"]
    C --> M["ks_search with --topic-policy<br/>within, beyond, unknown"]
```

The diagram leaves out the other hard filters (duplicates, language, exclude keywords) and two exceptions. An undated article goes to review when only its assumed age would reject it, and an article can be filed under another topic with a wider window.

## Choose the numbers by topic

Ask two things about a topic. How fast does advice in it expire? Do you already hold its history? The first sets the currency limit, and both set the window. The window then has to agree with the half-life and the acceptance threshold.

One deployment started with these values on 2026-12-27. They are provisional, and no search evaluation has shown that they improve results.

| Kind of topic | Window (days) | Currency (days) | Half-life in use (days) | Reason |
| --- | --- | --- | --- | --- |
| Long-lived domain topic | 1,460 | 730 | 365 | older cases still apply |
| Domain topic that rests on fast-changing technology | 1,460 | 180 | 365 | keep the history, check claims sooner |
| Topic you have collected continuously | 90 | 180 | 90 | the history is already in |
| New and fast-moving topic | 90 | 180 | 365 | a short backfill, since old claims expire |
| New topic about technical fundamentals | 180 | 730 | 365 | a longer backfill, since advice changes slowly |
| Release announcements | 30 | 90 | 30 | the next release replaces them |

Do not copy the long windows as they stand. With a half-life of 365 days, the score still cuts the 1,460-day topics short. At a threshold of 0.45, a dated listing older than 420 days (268 days for a new source) is never accepted without a person. One older than 999 days is rejected. The continuously collected topics, at a half-life of 90, stop at 66 days for a new source, short of their 90-day window. Neither is fixed yet. These limits assume a novelty of 1, the most it can be with a card index. Without one, a new source stops at 213 and 52 days.

### Set the window, the half-life and the threshold together

The score is `S = R · F · N · P`. Each factor is between 0 and 1, and `F = 2^(−age / half_life_days)`.

- `P` is the source prior. It is 0.75 for a source with no history and rises as a person accepts that source's articles.
- `N` is novelty. Without a card index (`cards:` in `discovery.yaml`, off by default) it is fixed at `novelty_neutral`, 0.9. With an index it is 1 for an article no card resembles. An article that matches a subtopic you have little on gains up to `gap_bonus` (0.1), and N stays at most 1.

So on a new install without a card index or subtopics, `S ≤ 0.9 · 0.75 · F = 0.675 · F`. No article from a new source is then accepted unasked at a threshold of 0.675 or more, whatever its age.

A dated article reaches a threshold τ only when `age ≤ half_life_days × log2(N · P / τ)`. Turned around, a window of W days needs at least this half-life:

`half_life_days ≥ W / log2(N · P / τ)`

| Window | τ | N · P = 0.675 | N · P = 0.75 | N · P = 1 |
| --- | --- | --- | --- | --- |
| 180 days | 0.55 (default) | 610 days | 403 days | 209 days |
| 180 days | 0.45 | 308 days | 245 days | 157 days |
| 1,460 days | 0.55 (default) | 4,942 days | 3,263 days | 1,693 days |
| 1,460 days | 0.45 | 2,496 days | 1,982 days | 1,268 days |

Meeting the bound is necessary and not enough, since relevance is always below 1 and similar cards lower novelty. A topic with a single keyword feels this most: the more listed articles carry the keyword, the less it counts, and it can hold every score under the threshold at any age. Give a topic several phrases that good articles use. A long half-life also weakens the preference for newer articles, because the score sets the queue order.

| `half_life_days` | `N · P` | Oldest dated article accepted unasked at τ 0.55 | At τ 0.45 | Rejected by score from (`tau_lo` 0.15) |
| --- | --- | --- | --- | --- |
| 30 | 0.675 (new source, no card index) | 8 days | 17 days | 66 days |
| 30 | 0.75 (new source, card index) | 13 days | 22 days | 70 days |
| 30 | 1 (the most possible) | 25 days | 34 days | 83 days |
| 90 (default) | 0.675 | 26 days | 52 days | 196 days |
| 90 (default) | 0.75 | 40 days | 66 days | 209 days |
| 90 (default) | 1 | 77 days | 103 days | 247 days |
| 365 | 0.675 | 107 days | 213 days | 793 days |
| 365 | 0.75 | 163 days | 268 days | 848 days |
| 365 | 1 | 314 days | 420 days | 999 days |

With the default half-life, the score cuts even the default 365-day window: without a card index, a new source's dated article is accepted unasked only up to 26 days old and rejected from 196 days. An undated listing is scored as `unknown_age_days` old (30 by default), whatever its real age, so an old one can be accepted. Set the half-life before the first poll.

### How far back a new channel reaches

`ks` has no backfill mode. One poll reads at most `scheduler.max_pages_per_poll` pages (3 by default), within discovery's share of `budget.pages_per_day`. That share is at most 60% and falls to 20% as accepted articles queue up.

`ks` treats the list of an external (`exec`) provider as newest first. A later poll stops at the newest article already seen, or at the first one older than it. The first poll therefore sets how far back such a channel reaches, and a list that is not in date order can lose items on later polls. The built-in `google` and `brave` providers are not cut this way. They have date limits of their own: `window_days` (7 by default) and `freshness` (`pw`, the past week). Raising `max_age_days` does not make a provider list older articles.

With `selection.best_topic` on (the default), an article too old for the channel's topic is still scored when it matches another topic whose window admits it.

### If you narrowed a window too far

`ks` remembers a rejected article, so widening the window later does not bring it back. Find the rows in `decisions.jsonl` whose reason starts with `hard filter: older than`. Queue the ones you want with `ks discover decide --dir <dir> --id <id> --accept`.

Articles that the score rejected for their age are remembered too (reason `S … at or below τ_lo`), and a longer half-life does not bring them back.

## Check the date again after the fetch

The window applies only to a listed article whose date `ks` can read. An undated one passes, and most search listings carry no date. The built-in HTTPS fetcher of `ks collect` writes `published_at` into the article's front matter when the page states it, and an `exec` fetcher writes its own file. Nothing in `ks` compares that date with the window.

Compare them in your own step between collection and card writing. `ks` does not do this for you.

- Inputs: the article's topic and that topic's `max_age_days`, and its publication date. The built-in fetcher writes `published_at` into `articles/<topic>/<id>.md` (the default output folder).
- Rule: hold an article dated before the window. Do not delete or record it, so that a wider window offers it again.
- No date after the fetch: the reference deployment lets the article through and counts it apart. Leave the card's `published_at` empty, and search reports `unknown`.

The reference deployment applies this in its card-selection step.

## Mark old cards at search time

Write a topic policy file. The keys under `topics` are the `topic` values of your cards.

```json
{"version": 1, "default_current_days": 365,
 "topics": {"warehouse-logistics": {"current_days": 730},
            "framework-releases": {"current_days": 90}}}
```

Start the server with it. `--topic-policy` needs a build newer than v0.4.0.

```
ks mcp serve --data <data> --topic-policy topic-policy.json
```

Every `ks_search` candidate then carries `topic`, `published_at` and `period`. A card whose topic is not listed, or that has none, gets `default_current_days`.

| `period.status` | Meaning |
| --- | --- |
| `within` | published no more than `current_days` ago |
| `beyond` | published longer ago than that |
| `unknown` | no readable publication date |

Do not read `unknown` as recent. The day a card was collected plays no part. The server reads the file at start only, and it does not start when the file is missing or invalid. `ks search` and `ks eval` ignore the policy. [REMOTE-MCP](REMOTE-MCP.md) lists the fields.

The `/ks:search` skill of the plugin then reviews currency apart from the A/B/C tier and marks each card `current`, `needs checking` or `outdated`. For a question about today, a claim tied to its date on an older or undated card, in `limits` too, counts as `current` only when another card inside its limit supports it. A claim is refuted only by a card published later than the card under review, or by that card's own text. When either card has no date, neither counts as later. A question about a past version or time is judged for that time instead: a card that fits it is `current`, however old it is, and these rules do not apply to it. The skill leaves `needs checking` and `outdated` cards out of what it recommends applying now. Other MCP clients get the same fields and decide for themselves.

The policy does not change the order of results or their `rank`. No measurement yet shows that moving old cards down helps. Test that first, with questions about recent developments, about past versions and about fundamentals. [`ks eval`](eval.md) cannot do it, because it ignores the policy. Compare `ks_search` responses with your own reordering of them.

## Keep the intake small

Each extra article costs a fetch, a card and a place in the pool.

### Set an acceptance threshold

At or above `selection.tau_hi` (0.55 by default) discovery accepts an article without asking. Calibration moves this value between `tau_hi_min` and `tau_hi_max` as you answer audit samples. To hold the default, set all three to it:

```yaml
selection:
  tau_hi: 0.55
  tau_hi_min: 0.55
  tau_hi_max: 0.55
```

A lower value takes in more. In the deployment below, 0.45 instead of 0.55 turns 45 listed articles a day into 167 before any cap. Lower it only when you have your own daily cap. Three equal values also turn calibration off.

They hold the threshold only while `calibration.jsonl` is empty. Once it has a row, the last `tau_hi_new` in it is in effect, whatever `discovery.yaml` says. To return to the file's value, move `calibration.jsonl` aside while no poll is running. `ks discover stats` prints the value in effect as `precision.tau_hi`.

The threshold also limits age. Check any change against the [half-life table](#set-the-window-the-half-life-and-the-threshold-together).

### Cap each topic per day

A cap is for burst days. Set it well above a topic's ordinary day, so that it works as a ceiling and does not become a target. `ks` has no such cap, and `review_cap_per_day` limits only the review items shown. To build one:

- Inputs: each waiting article's topic and publication date, its `score.S` (the last row with its id in `candidates.jsonl`), the cards you already have for that topic and date, and the articles a person picked. A pick is a last row in `decisions.jsonl` that is an `accept` by `human` and not a bulk one, so give bulk acceptance its own `--reason`.
- Rule, per topic and publication date: picked articles first, then by score until the cap. Hold the rest without recording, so that a new cap offers them again.
- Articles a person picked are always let through but use up a place. Articles without a publication date or a score are not capped.

The reference deployment applies a cap of 10 this way in its card-selection step. It also sets a minimum score that depends on how the article was found. The score there leaves out age (`R · N · P`, without `F`), because the topic window already judges age. The cap ranks by the same score.

| Found by | Minimum score without age |
| --- | --- |
| a tag written into `topics.yaml` | 0.55 |
| keyword search, and no such tag | 0.45 |
| automatically added tags only | left out |

An article left out is not recorded, so a changed value offers it again. Articles a person picked pass these minimums too. The deployment applies them twice: when it chooses which listed articles to fetch (since 2026-12-28), and again when it chooses which fetched ones become cards. `ks` has one acceptance threshold, `selection.tau_hi`, and none per route. To do the same, set `tau_hi`, `tau_hi_min` and `tau_hi_max` to 1.0 and `tau_lo` to 0, so that `ks` accepts nothing itself and keeps scored articles for review. A script of yours then picks among them and records each pick with `ks discover decide --dir <dir> --id <id> --accept --reason <why>`. [The measurement](#topic-fit-by-how-an-article-was-found) shows what they rest on.

### Leave automatic tag expansion off unless you review it

`scheduler.expand_max_per_topic` (3 by default) lets discovery add that many channels per topic from tags common among accepted articles. It acts only when a provider serves `scheduler.expand_kind` (`medium.tag` by default). A broad tag such as `ai` can then join many topics and flood the intake. Set the value to `0` to add none. Channels already added stay. `ks` has no command that retires a channel on request. It proposes retiring one only when its accept rate is low.

In one deployment, cards from articles that only these added tags found fitted their topic least often: 23% on topic and 55% unrelated ([measurement](#topic-fit-by-how-an-article-was-found)). Without a review, set the value to `0`.

### Do not accept the review band in bulk

`ks` does not accept the band on its own. It shows at most `review_cap_per_day` items a day (10 by default), and the rest wait. A script that runs `ks discover decide --id <id> --accept` over everything waiting removes the threshold. If you need that once, give it a date and an end.

## Move from the first backfill to scheduled collection

Run the first backfill while you watch it, then hand the repeatable stages to a timer. `ks` has no scheduler of its own, so cron, launchd or a systemd timer calls it.

| Stage | What runs | Can a timer run it? |
| --- | --- | --- |
| Find and fetch | `ks discover poll`, `ks collect run` | yes, no model is needed. Watch for a provider that stops as `blocked` |
| Decide the review band | `ks discover review`, `ks discover decide` | no, a person decides |
| Write cards | outside `ks`, then `ks card import` | only with a model you can call unattended |
| Publish to search | your sync step, `ks index rebuild` | only after someone approves it |

Read what a stage produced before you start the next one. An exit code alone does not tell you that.

Switch to the schedule when you can show all of these from records:

- every active channel has polled successfully at least once (`polls.jsonl`)
- you have 24 hours without gaps of the collection queue, undecided review items, articles waiting for a card, the batch in progress and held articles by reason
- the card backlog stayed below one processing batch for those 24 hours
- you process at least as fast as articles arrive
- the schedule meets the revisit interval you set for tag channels

You can compute the last one in advance. Days to visit every channel are at least `channels / (channels per run × runs per day)`. With `--max-channels 10` and one run a day, 1,000 channels take 100 days. The page budget can stretch that further.

## Measured in one deployment

These figures come from one private deployment on 2026-12-27. The article figures come from one source platform. Treat them as an example, and measure your own.

The score combines relevance, age, novelty and source. It does not grade the writing. How often an article turned into a card differed little by score:

| Selection score | Processed articles | Share that became a card |
| --- | --- | --- |
| 0.55 and above | 567 | 0.91 |
| 0.45 to 0.55 | 2,115 | 0.88 |
| 0.35 to 0.45 | 4,415 | 0.89 |
| 0.25 to 0.35 | 3,149 | 0.85 |
| below 0.25 | 2,293 | 0.86 |

Most articles below 0.55 are here because the review band was accepted in bulk (18,819 of 19,733 accepted articles).

The kind of evidence on the card differed little too. The deployment ranked the cards it had made within a topic and the day the article was first seen. It compared first place (230 cards), second and third (433) and the rest (10,445). Opinion stood at 26 to 29% in all three, tutorial at 18 to 25% and the author's own experience at 18 to 24%. So a threshold here chooses a volume and is no proof of quality. Topic fit did differ, by score and by how the article was found ([below](#topic-fit-by-how-an-article-was-found)).

The next table counts new articles per day that the polls listed on the tags written into `topics.yaml`, by the day first seen. It averages three days (Thursday to Saturday, one of them a public holiday). This is not how much was published. Of 259 tag channels, 78 were not polled on any of the three days and only 9 on all three. A channel polled for the first time also listed a few days of backlog.

| Cap per topic per day | Any score | Score 0.45 and above |
| --- | --- | --- |
| 1 | 42 | 30 |
| 3 | 104 | 66 |
| 5 | 156 | 93 |
| 10 | 264 | 127 |
| none | 566 | 167 |

Of 126 topic-days with a new article, 12 had more than 10 at 0.45 or above.

The deployment first chose a cap of 10 and a score of 0.45 based on the volume it can handle. The cap stays, and [per-route minimums](#cap-each-topic-per-day) have since replaced the single score. The table projects about 127 articles a day from the handwritten tags alone, and keyword search comes on top. Counted by publication day, as the cap counts, the same listing gives 145. Its collector still ran with tag expansion and bulk acceptance when this was measured.

Automatic expansion had added 183 tag channels to the 259. Counted the same way with those included, the polls listed 2,071 new articles a day, and 1,505 of them (73%) came only through the added tags. One broad tag had been attached to 31 topics.

Of one day's fetches, 1,260 of 1,271 articles from tag feeds fell inside the windows chosen that day, against 1,357 of 3,422 from keyword search (undated articles counted as inside). The gap mixes at least three causes that were not separated. Search results do not come in date order, many search listings have no date, and the fetches ran under wider windows than the new ones. These figures count dates only. On topic fit, keyword search did better than tags.

A script applied the chosen currency limits to the 29,614 cards in the pool: 17,469 were within, 3,037 beyond and 9,108 (31%) unknown.

### Topic fit by how an article was found

The deployment replayed its rules over 13,890 articles it had already fetched and sent to card writing. A model judged 600 of their cards as on topic, partly or unrelated, without being told the score or how the article was found. The shares below are estimates from that sample.

| Found by | Cards | On topic | Unrelated |
| --- | --- | --- | --- |
| Keyword search | 6,405 | 66% | 18% |
| Tags written into `topics.yaml` | 2,286 | 34% | 36% |
| Automatically added tags only | 3,516 | 23% | 55% |

Each policy below also applies the topic window and the cap of 10 per topic and publication day. Scores leave out age.

| Policy | Articles kept | On topic | Good cards retained |
| --- | --- | --- | --- |
| 0.45 for every route | 5,099 | 64% | 70% |
| No automatic tags, search 0.45, written tags 0.55 | 3,796 | 73% | 61% |
| No automatic tags, search and written tags 0.55 | 2,448 | 82% | 44% |

- Articles kept: how many of the 13,890 the policy would have kept.
- On topic: the share of the kept cards judged on topic.
- Good cards retained: of the on-topic cards inside the topic window, the share the policy keeps.

The deployment took the middle row. Read the figures with these limits:

- A model did the judging, from the card's summary fields and not the article.
- The error is 5 to 13 percentage points, so the difference between neighboring policies falls within it.
- Only the route that first found an article is recorded. Another route might have found it later.
