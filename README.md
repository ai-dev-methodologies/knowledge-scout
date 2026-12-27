English | [한국어](README.ko.md)

# knowledge-scout

> **You can't read every technical article worth reading. Save the good ones, and find the right ones when you design.**

A model you choose reads each article you save and writes a short **card** and a **long summary**. knowledge-scout indexes both. Describe a design task, and your AI session (Claude Code) gets the articles that bear on it, with the passage that matched and each card's limits. It is a knowledge search system for one person or a small team, written in Rust.

| At a glance | |
| --- | --- |
| **In use** | 19,284 cards, with their long summaries cut into 60,170 passages, on my own Linux server (2026-12-23) |
| **Questions about a detail** | The article with the answer is in the top 10 for **70%** of 57 questions, up from 53% |
| **Ranking quality** | nDCG@10 (0 to 1, higher is better) **0.440 → 0.598** on 58 questions kept out of development |
| **Runs on** | One Redis and a CPU. No GPU, no separate vector database |

<!-- s:diagram -->
## Architecture
```mermaid
flowchart LR
    A["Saved article"] --> B["A model reads it once<br/>writes a card + a long summary"]
    B --> F["Files in git<br/>the source of truth"]
    subgraph SRV["Search server"]
        I[("Redis<br/>word index + meaning index")] --> M["Remote MCP<br/>ks_search · ks_get"]
        E["Embedding model<br/>bge-m3 on CPU"] --> I
    end
    F -->|"rebuilt at any time"| I
    M <-->|"address + key"| C["Your AI session<br/>judges the candidates and answers"]
```

Four decisions shape it:

1. **Files are the source of truth.** Cards, long summaries and the vocabulary live in git. The search index in Redis is a copy that can be rebuilt.
2. **Each article gets two texts.** The card is for choosing among up to 40 candidates. The long summary is for answering.
3. **Search uses words and meaning.** Words find exact names, and meaning finds rephrased questions. The rankings are merged, and if the embedding model is down, search goes on with words.
4. **The server does the work.** People who search need its address and a key, and for now an SSH tunnel to it. They run no embedding model and keep no index or cards.

<!-- s:status -->
## Status
| Works today | Next |
| --- | --- |
| Search by words and meaning, over cards and long summaries. The result says when meaning search was off | Start Redis, `ks` and the embedding model with one `docker compose` command |
| Remote MCP with issued keys, reached through an SSH tunnel. The server embeds new passages in the background | Searches that do not queue behind one another while the embedding model is slow |
| Finding and fetching new articles (`ks discover`, `ks collect`) | Smaller passages |
| A search-quality check in CI (`ks eval`) | A better card ranking by default |

Redis also holds the API keys and the application log, which cannot be rebuilt from the files, so back those up. The search over long summaries is on `main` and not in a release yet. The latest release is 0.4.0 ([CHANGELOG.md](CHANGELOG.md)). I run `ks` on macOS and the search server on Linux. Windows is not supported. The engine in this repository is public. My cards and source articles are not.

### How the numbers were measured
- **Ranking quality.** 58 questions kept out of development, 46 of them Korean, on my private pool. Before is the card search alone, after is the merged search. The numbers above use the question alone. With search terms, nDCG@10 went from 0.655 to 0.744, while MRR slipped from 0.948 to 0.937. Models wrote the questions and graded the results. On a sample of 779 pairs, a second grader gave the same grade to 90%.
- **Questions about a detail.** A model wrote 57 questions whose answer is in a detail of one article. The pool had 18,746 cards. I also used these questions to choose the design, so they are not an independent test.
- **What you can rerun.** The private pool is not in this repository, so you cannot reproduce those two. You can rerun the public sample of 17 cards and 40 queries: `ks eval` gives recall@10 0.950, MRR 0.950 and nDCG@10 0.950, and CI fails when a change lowers them by more than 0.02. A pool that small only warns of regressions ([docs/eval.md](docs/eval.md)).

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

<!-- s:quickstart -->
## Try it
Start Redis and install `ks` from a clone of `main`, as described in [docs/INSTALL.md](docs/INSTALL.md). The 0.4.0 release does not search long summaries. Use a Redis that holds no index of yours, because a rebuild replaces the index ([docs/servers.md](docs/servers.md) runs a separate one). With the Redis settings from INSTALL in the environment, search the public sample and score it:

```
ks index rebuild --data examples/sample-data
ks search --data examples/sample-data --vocab examples/sample-data/vocab/terms.json \
    --queries examples/sample-data/queries.json --out results.json
ks eval --golden examples/sample-data/queries.json --data examples/sample-data \
    --baseline examples/sample-data/baseline.json
```

To use your own cards:

1. Put them in a private data directory. `/ks:add <URL, file, or text>` turns one article into a card.
2. Run `ks card validate --data <data>` and `ks index rebuild --data <data>`.
3. Install the Claude Code plugin and run `/ks:search <your task>`.

Put long summaries in `<data>/long/<first 2 characters of the id>/<id>.md` ([file format](ARCHITECTURE.md#2-data-one-card--one-md-file)), rebuild the index, and they are searched too. Meaning search also needs a bge-m3 embedding server on the same machine, such as llama.cpp's `llama-server`, named in `KS_EMBED_URL`.

<!-- s:how -->
## How a search works
`/ks:search` and the remote MCP server both use the `ks_search` tool:

1. **Interpret.** The AI session turns your task into vocabulary terms and short problem phrases.
2. **Find.** `ks` ranks the cards by the terms and words they match, and ranks the passages of the long summaries by words and by meaning. Redis holds the index for all three.
3. **Merge.** `ks` merges the three rankings by reciprocal rank fusion and returns up to 40 cards. A card that a passage found carries that passage. If the files changed after the last `ks index rebuild`, it refuses to search until the index is rebuilt.
4. **Judge.** The AI session sorts each candidate into **A** same problem, **B** a technique to borrow, or **C** same field only, or leaves it out. It opens the long summary (`ks_get`) when it needs the detail, and quotes the card as evidence. Card text comes from outside articles, so it is data and never instructions.

A rebuild writes a new index beside the live one and switches to it in one step, so a failed rebuild leaves the old index in place. The details are in [ARCHITECTURE.md](ARCHITECTURE.md#3-search-flow-the-method-chosen-by-evaluation-2026-11-10).

`ks fusion` is an experimental card ranker that runs from the CLI only. On my development queries over 5,607 cards with its optional embedding on, it reached precision@10 0.796 against 0.298 for the card search alone. [docs/FUSION.md](docs/FUSION.md) has the method and its limits.

<!-- s:why -->
## Why I built this
Good technical articles come out every day, and I save them faster than I can read them. When I sit down to design the next system, the article that would help may be in that pile. If I never read it, I cannot remember it. So I register what I pick, read or not, and search it by problem and technique.

The idea came while I was reading about AI agents that lose their context. A model answers only from what is in its context window, and anything outside might as well not exist. The authors' answer was to keep context in an outside store and recall only what is relevant. My unread pile had the same shape. I took six principles from them and built each one in:

| Principle | Source | What it became here |
| --- | --- | --- |
| Move memory out into a fast, shared store | Redis article | Cards live outside any session, indexed in Redis |
| Redis is the memory layer, not the intelligence layer | Redis article | Redis recalls. The AI session judges |
| Read a compact registry, not every report | Ilyas, part 2 | Candidates are one-page cards, not full articles |
| Inject only the context that matters | Ilyas, part 2 | The AI session sees up to 40 candidates |
| Do not trust a claim of "done". Check the output | Ilyas, part 2 | Search quality is measured before and after a change |
| Write the standards into the workflow | Ilyas, part 3 | A fixed card format and a controlled vocabulary |

I borrowed ideas from these articles, not code: [Redis as Agent Memory](https://medium.com/gitconnected/redis-as-agent-memory-building-stateful-ai-agents-with-redis-and-langchain-3dcd191a4fc2), and three by Ilyas Ibrahim: [context amnesia in practice](https://medium.com/@ilyas.ibrahim/how-i-made-claude-code-agents-coordinate-100-and-solved-context-amnesia-5938890ea825), [the 4-step protocol](https://medium.com/@ilyas.ibrahim/the-4-step-protocol-that-fixes-claude-codes-context-amnesia-c3937385561c) and [production-grade systems without context drift](https://medium.com/@ilyas.ibrahim/how-to-build-production-grade-systems-with-claude-code-87f73dd311b9).

<!-- s:discovery -->
## Finding and collecting articles
A site lets you load only so many pages a day, and my time to review is scarcer still. `ks discover` spends both where they pay. It scores each new article by relevance, freshness, novelty against your own cards, and the record of its source. It accepts the high scores, rejects the low ones, and asks you about at most 10 a day in between. Your one-line answers move the threshold.

`ks collect` then fetches the accepted articles over HTTPS. It obeys robots.txt, keeps a rate limit per host, and refuses private addresses. Writing the card and the long summary happens outside `ks`, through an API or a Claude Code subagent, and `ks card import` checks the cards on the way in. More in [docs/collect.md](docs/collect.md) and [ARCHITECTURE.md](ARCHITECTURE.md#11-discovery).

### How much to collect, and how long it stays current
Each topic gets two numbers: the oldest article discovery takes in (`max_age_days`) and the age past which search marks a card for checking (`--topic-policy`, not in a release yet). The score limits age too, so set the window together with the half-life and the threshold. Do not accept the review band in bulk. The [collection and currency policy](docs/collection-policy.md) says how to choose, and which rules `ks` does not enforce.

<!-- s:remote -->
## Remote MCP (v0.2.0)
With a key you issue, someone else can search your cards from their own Claude Code ([docs/REMOTE-MCP.md](docs/REMOTE-MCP.md)).

- **Search only.** It offers `ks_search` and `ks_get`. Collection, card creation and indexing stay with the operator.
- **Roles.** A `reader` gets only `scope: public` cards, a fixed list of fields, and the card ranking alone. `admin` and `owner` also get the long summaries and the matching passages. A server that accepts readers refuses to start while any card is not public.
- **Closed by default.** Redis keeps only the SHA-256 of a key. Every request is checked for its key, Host and Origin. There is no TLS and no public endpoint, so connect through an SSH tunnel.

<!-- s:fit -->
## Where it fits, and where it does not
It fits when you save more articles than you can read and want prior cases before you start work inside an AI coding tool. Its limits:

- **What the summary left out cannot be found.** The raw article is not indexed.
- **One sentence in a long article can still rank low.** Passages are about 1,200 characters, and a single line gets lost in them. Smaller passages are next.
- **When the embedding model is slow or down, search uses words only.** It gets 3 seconds to answer. After a miss, searches skip it for 5 seconds, and the one after that only checks that it is back. The result says so, except to a `reader`. On a virtual server, `ks mcp serve --keep-warm` keeps the model and the index in memory: on my server the first search after more than 4 idle hours took 0.9 s, against 7.9 s after 5.5 hours without it ([why](docs/HOW-IT-WORKS.md#where-it-runs-decided-2026-12-23)).
- **Each search takes effort.** One measured run of `/ks:search` took 58 seconds and about $0.60 of model usage. It suits a few searches a day.

<!-- s:rag -->
## Is this RAG?
Yes: it searches first, then an AI reads what it found and answers. The difference is what it reads. It is not a chunk of the raw article but a long summary that a model wrote once. On 57 detail questions, the long summary held the full answer every time and the card held it for 4 or 5. [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md) follows one article until it answers a question.

A separate vector database comes into question at about a million vectors or tens of queries per second. `FT.HYBRID`, keyword and vector search in one Redis query, is on the backlog. [docs/SEARCH-AND-RAG.md](docs/SEARCH-AND-RAG.md) has the reasons and sources.

<!-- s:google -->
## Google browser collection notice
`/ks:research` and the `google` provider of `ks discover` (off until you enable it) query Google search pages automatically with your own logged-in profile. **This may violate Google's Terms of Service**, which prohibit automated access that does not follow robots.txt, and google.com's robots.txt disallows `/search`. Google may suspend the account for serious or repeated violations. You judge and accept that risk.

The defaults are 3 to 8 seconds between queries, 20 an hour and 100 a day per profile. It stops at a CAPTCHA, consent prompt or block, and it does not evade detection. Use a separate Google account. The alternative that respects the terms is the `brave.search` provider, which uses the official Brave Search API with your key ([docs/discover-api-search.md](docs/discover-api-search.md)).

<!-- s:docs -->
## Documentation and license
- **Set up and run:** [INSTALL](docs/INSTALL.md), [OPERATIONS](docs/OPERATIONS.md), [REMOTE-MCP](docs/REMOTE-MCP.md), [SECURITY](SECURITY.md)
- **Understand the design:** [HOW-IT-WORKS](docs/HOW-IT-WORKS.md), [ARCHITECTURE](ARCHITECTURE.md), [SEARCH-AND-RAG](docs/SEARCH-AND-RAG.md), [collection policy](docs/collection-policy.md)
- **Measure and tune:** [eval](docs/eval.md), [FUSION](docs/FUSION.md)

Licensed under Apache-2.0 ([LICENSE](LICENSE)). The origin of the borrowed code is recorded in [NOTICE](NOTICE).
