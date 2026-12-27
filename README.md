English | [한국어](README.ko.md)

# knowledge-scout

> **You can't read every technical article worth reading. Pick the ones that bear on your work, have each read once, and get it back when you design.**

knowledge-scout is a knowledge search system for one developer or a small team, written in Rust. It picks and fetches articles on your topics, and a model you choose writes a short **card** and a **long summary** of each. You describe a design task, and your AI session (Claude Code) gets the articles that bear on it, with the matching passage and each card's limits.

It differs in three ways. It does not try to collect everything, and you set for each topic how old an article may be. It started simple, on one Redis and a CPU, and a change to the index or the ranking is tried on the same questions before and after. A person who searches manages nothing.

| At a glance | |
| --- | --- |
| **In use** | 30,798 cards and 93,710 passages of long summaries, on a Linux server I run (2026-12-28) |
| **Questions about a detail** | The article with the answer is in the top 10 for **70%** of 57 questions, against 53% with cards alone (18,746 cards) |
| **Ranking quality** | nDCG@10 (0 to 1, higher is better) **0.440 → 0.598** on 58 questions kept out of development, on an earlier, smaller pool |

<!-- s:loop -->
## From a topic to an answer
```mermaid
flowchart TB
    subgraph GET["Ahead of time"]
        direction LR
        T["Choose topics"] --> D["Find and pick<br/>ks discover"] --> C["Fetch<br/>ks collect"]
    end
    subgraph MAKE["Once per article"]
        direction LR
        W["A model writes<br/>card + long summary<br/>(outside ks)"] --> X["Index<br/>ks index rebuild"]
    end
    subgraph ASK["When you design"]
        direction LR
        Q["Describe the task"] --> S["ks finds candidates"] --> J["AI session judges A / B / C<br/>and whether it still holds"]
    end
    GET --> MAKE --> ASK
```

`ks` does not write the cards. Your own script, an API call or a Claude Code subagent does, and `ks card import` checks each card on the way in.

<!-- s:why -->
## Why I built this
Good technical articles come out every day, and I save them faster than I can read them. When I design the next system, the article that would help may be in that pile. I cannot remember what I never read. So I register what I pick, read or not, and search it by problem and technique.

The idea comes from AI agents that lose their context: keep memory outside and recall only what is relevant. I borrowed ideas, not code, from [Redis as Agent Memory](https://medium.com/gitconnected/redis-as-agent-memory-building-stateful-ai-agents-with-redis-and-langchain-3dcd191a4fc2) and Ilyas Ibrahim (parts [1](https://medium.com/@ilyas.ibrahim/how-i-made-claude-code-agents-coordinate-100-and-solved-context-amnesia-5938890ea825), [2](https://medium.com/@ilyas.ibrahim/the-4-step-protocol-that-fixes-claude-codes-context-amnesia-c3937385561c), [3](https://medium.com/@ilyas.ibrahim/how-to-build-production-grade-systems-with-claude-code-87f73dd311b9)); [what each became](docs/HOW-IT-WORKS.md#where-the-idea-came-from).

<!-- s:principles -->
## Three choices behind it
**1. Collect less, with limits for each topic.** Collect a lot, and off-topic and outdated articles get mixed into what you search. Against off-topic ones: in one deployment, 55% of the cards found only through automatically added tags were unrelated to their topic, against 18% for keyword search ([a model's judgment of a sample](docs/collection-policy.md#topic-fit-by-how-an-article-was-found)), so I suggest turning automatic tag expansion off unless you review each added tag. Against outdated ones, each topic gets two settings of its own: how far back to take articles (`max_age_days`), and from what age a card should be checked again (`--topic-policy`, on `main`). An article listed without a date is not held back by the first. The [collection and currency policy](docs/collection-policy.md) shows how to choose, and which rules `ks` does not enforce. My own pool is still filling in past articles and does not yet follow all of this.

`ks discover` scores new articles from the sources you turn on, and the score counts how recent they are. It takes the high ones, drops the low ones and asks you about at most 10 borderline ones a day, plus a few automatic decisions to check. To start, the built-in fetcher of `ks collect` reads public blogs and documentation that need no login or JavaScript and obeys robots.txt, and new articles can be found with the `brave.search` provider, on an official API with your key. This repository holds the engine only and ships no fetching connector for any particular site. You choose where to collect from, and following each site's terms and robots.txt is your responsibility. For other sites you attach a connector program of your own ([docs/collect.md](docs/collect.md)).

**2. Start simple, add after measuring.** One Redis and a CPU do the work, with no GPU and no separate vector database. Search by meaning was added after a [measurement](docs/HOW-IT-WORKS.md#why-this-design). A change to the index or the ranking is compared on the same questions before and after, and CI fails when scores on the public sample drop by more than 0.02.

**3. Whoever searches manages nothing.** The server holds the files, the index and the embedding model. A person who searches needs its address and a key, and for now an SSH tunnel. Their computer runs no Redis, no `ks` and no model, and holds no cards.

<!-- s:diagram -->
## Architecture
```mermaid
flowchart LR
    A["Collected article"] --> B["A model reads it once<br/>card + long summary"]
    B --> F["Files in git<br/>the source of truth"]
    subgraph SRV["Search server"]
        I[("Redis<br/>word index + meaning index")] --> M["Remote MCP<br/>ks_search · ks_get"]
        E["Embedding model<br/>bge-m3 on CPU"] --> I
    end
    F -->|"rebuilt at any time"| I
    M <-->|"address + key"| C["Your AI session<br/>judges and answers"]
```

Files are the source of truth, and the index is rebuilt from them. Redis also holds API keys and the application log, which cannot be rebuilt, so back those up. Each article has two texts: the card is for choosing among candidates, the long summary for answering.

<!-- s:how -->
## How a search works
`/ks:search` and the remote MCP server both use the `ks_search` tool:
1. **Interpret.** The AI session turns your task into vocabulary terms and short problem phrases.
2. **Find.** `ks` ranks cards by those terms and words, and long summary passages by words (exact names) and by meaning (rephrased questions).
3. **Merge.** It merges these rankings by each card's position in them and returns 40 cards by default. If the files changed since the last `ks index rebuild`, it does not search until the index is rebuilt.
4. **Judge.** The session sorts each card into **A** same problem, **B** a technique to borrow or **C** same field only, or leaves it out. With a topic policy on the server, it separately says whether the card's claims are current, need checking or are outdated. It opens the long summary (`ks_get`) for details. Card text is outside data and never an instruction.

<!-- s:example -->
## Example
Task: "I want to find slow requests in web server logs and narrow down the cause." The cards below are made up.

| Card | Why it matched | Tier |
| --- | --- | --- |
| "Hard to narrow the cause of a slow request from logs alone" | Same problem as the task | A |
| "Memory keeps growing during a batch job" (technique: tracing by `request-id`) | Different problem, but the technique carries over | B |
| "Log storage cost grows quickly" | Same field (logs); neither problem nor technique overlaps | C |
| An article on screen-transition animations that happens to contain the word "slow" | Only a word matches | left out |

If card A says "assumes a single server", you see that sentence as written and decide whether it fits your setup. A card's limits never move it up or down a tier.

<!-- s:status -->
## Where it stands
| Works today | Since |
| --- | --- |
| Card search | release 0.1.0 |
| `ks discover`, `ks collect` and the quality check `ks eval` | release 0.4.0 |
| Remote MCP with issued keys, through an SSH tunnel | release 0.2.0 |
| Search over long summaries, topic policy, `--keep-warm`, the questions of `ks discover init`, English cards | `main` only |

The latest release is 0.4.0 ([CHANGELOG.md](CHANGELOG.md)). I run `ks` on macOS and the search server on Linux. Windows is not supported. The engine in this repository is public. My cards and source articles are not.

### How the numbers were measured
- **Ranking quality.** 58 questions kept out of development, 46 of them Korean, on my private pool. Before is the card search alone, after is the merged search. The numbers above use the question alone. With search terms, nDCG@10 went from 0.655 to 0.744, while MRR slipped from 0.948 to 0.937. Models wrote the questions and graded the results. On a sample of 779 pairs, a second grader gave the same grade to 90%.
- **Questions about a detail.** A model wrote 57 questions whose answer is in a detail of one article. The pool had 18,746 cards. I also used these questions to choose the design, so they are not an independent test.
- **What you can rerun.** The private pool is not here, so you cannot reproduce those two. On the public sample of 17 cards and 40 queries, `ks eval` gives recall@10 0.950, MRR 0.950 and nDCG@10 0.950. CI fails when a change lowers them by more than 0.02. A pool that small only warns of regressions ([docs/eval.md](docs/eval.md)).

<!-- s:direction -->
## Where it is going
The goal is a pool that keeps taking in a few new articles on your topics, within each topic's window, and a system that gets more complex only where a measurement calls for it. Running it should take one command, and searching it only an address and a key. Not all of that is true yet.

| Choice | Next |
| --- | --- |
| Collect less | Cap the articles a topic takes in per day, and ask a higher score of those found by tag than by search. One deployment tries this with its own script; `ks` does not do it yet, and the effect on search is not measured |
| Collect less | After the one-off collection of past articles, [fetch new ones on a timer](docs/collection-policy.md#move-from-the-first-backfill-to-scheduled-collection) |
| Start simple | Smaller passages, a better default card ranking, and no search kept waiting by another one while the embedding model is slow |
| Nothing to manage | For the operator: start Redis, `ks` and the embedding model with one `docker compose` command |

<!-- s:fit -->
## Where it fits, and where it does not
It fits when you find more articles than you can read and want prior cases before you start work in an AI coding tool. Its limits:
- **What the summary left out cannot be found.** The raw article is not indexed.
- **One sentence in a long article can rank low.** Passages are about 1,200 characters.
- **A slow or stopped embedding model means words only.** It gets 3 seconds, and the result says so, except to the `reader` role, which sees public cards only. On a virtual server, see [`--keep-warm`](docs/HOW-IT-WORKS.md#where-it-runs-decided-2026-12-23).
- **Each search takes effort.** One measured run of `/ks:search` took 58 seconds and about $0.60 of model usage. It suits a few searches a day.

<!-- s:quickstart -->
## Try it
With Docker and Rust installed:
```
git clone https://github.com/ai-dev-methodologies/knowledge-scout
cd knowledge-scout
bash scripts/quickstart.sh
```

The script builds `ks`, starts a Redis of its own with a new password, indexes the public sample cards (written in Korean), shows three cards for one question and runs `ks eval`. `bash scripts/quickstart.sh --down` stops that Redis. Next ([docs/INSTALL.md](docs/INSTALL.md) has the details):
1. **Connect the Claude Code plugin** ([setup](docs/INSTALL.md)).
2. **Add your own cards.** `/ks:add <URL or file>` turns one article into a card in your private data directory ([file format](ARCHITECTURE.md#2-data-one-card--one-md-file)). **A card is in Korean or English** (English on `main`). Write it in the language you search in: word search does not cross languages, and outside the vocabulary it does no English stemming (`caches` misses `cache`) and has no stop-word list. Search quality on English cards has not been measured. Rebuild the index, then run `/ks:search <your task>`. Long summaries go in `<data>/long/`, and meaning search needs `KS_EMBED_URL` ([how](ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10)).
3. **Collect new articles** with `ks discover` and `ks collect` ([docs/collect.md](docs/collect.md)).

<!-- s:remote -->
## Remote MCP (v0.2.0)
With a key you issue, someone else can search your cards from their own Claude Code ([docs/REMOTE-MCP.md](docs/REMOTE-MCP.md)).
- **Search only.** It offers `ks_search` and `ks_get`. Collection, card creation and indexing stay with the operator.
- **Roles.** A `reader` gets only the cards you marked public, a fixed list of fields and the card ranking alone. `admin` and `owner` get the full card, and on `main` also the long summaries and matching passages. A server that accepts readers refuses to start while any card is not public.
- **Closed by default.** Redis keeps only the SHA-256 of a key. Every request is checked for its key, Host and Origin. There is no TLS and no public endpoint, so connect through an SSH tunnel.

<!-- s:rag -->
## Is this RAG?
Yes: it searches first, then an AI reads what it found and answers. It reads a long summary a model wrote once, where the common recipe reads chunks of the raw article. On 57 detail questions, the long summary held the full answer every time and the card held it for 4 or 5. The proposed point to revisit this is about a million vectors or tens of queries per second: first an HNSW index in Redis, only then a separate vector database. `FT.HYBRID`, keyword and vector search in one Redis query, is on the backlog ([docs/SEARCH-AND-RAG.md](docs/SEARCH-AND-RAG.md)).

<!-- s:google -->
## Google browser collection notice
`/ks:research` and the `google` provider of `ks discover` (off until you enable it) query Google search pages automatically with your own logged-in profile. **This may violate Google's Terms of Service**, which prohibit automated access that does not follow robots.txt, and google.com's robots.txt disallows `/search`. Google may suspend the account for serious or repeated violations. You judge and accept that risk. The defaults are 3 to 8 seconds between queries, 20 an hour and 100 a day per profile. It stops at a CAPTCHA, consent prompt or block, and it does not evade detection. Use a separate Google account. The alternative that respects the terms is the `brave.search` provider, which uses the official Brave Search API with your key ([docs/discover-api-search.md](docs/discover-api-search.md)).

<!-- s:docs -->
## Documentation and license
- **Read next:** [HOW-IT-WORKS](docs/HOW-IT-WORKS.md) follows one article until it answers a question. Then [ARCHITECTURE](ARCHITECTURE.md).
- **Set up and run:** [INSTALL](docs/INSTALL.md), [collection policy](docs/collection-policy.md), [OPERATIONS](docs/OPERATIONS.md), [REMOTE-MCP](docs/REMOTE-MCP.md), [SECURITY](SECURITY.md)
- **Measure and compare:** [eval](docs/eval.md), [SEARCH-AND-RAG](docs/SEARCH-AND-RAG.md), [FUSION](docs/FUSION.md) (an experimental card ranker, CLI only)
- **License:** Apache-2.0 ([LICENSE](LICENSE)). The origin of the borrowed code is recorded in [NOTICE](NOTICE).
