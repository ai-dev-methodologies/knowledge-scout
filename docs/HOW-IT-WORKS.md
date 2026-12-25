# From an article to an answer

[README](../README.md) | English | [한국어](ko/HOW-IT-WORKS.md)

This page follows one article until it answers a question: a model writes a card and a long summary, the matching passages are found, and an AI session answers from them. For each step it says whether it works today and who provides it.

## The whole picture

```mermaid
flowchart TB
    subgraph MAKE["Make: once per article"]
        A["Source article"] --> B["A model reads it once and writes<br/>long summary · card"]
        B --> C["Checks<br/>card format by ks, the rest by your tool"]
    end
    subgraph FILES["Source of truth: files in git"]
        D["cards/<br/>to choose from"]
        E["long/<br/>to answer from"]
        V["vocab/<br/>terms"]
    end
    subgraph REDIS["Search index: Redis, rebuilt at any time"]
        F[("Card word index")]
        G[("Long summary passages<br/>word index")]
        H[("Long summary passages<br/>meaning index, embeddings")]
    end
    subgraph ASK["Ask: once per question"]
        Q["Question"] --> S["Find<br/>merge the word and meaning rankings"]
        S --> R["Top cards and the matching passages"]
        R --> X["The AI session reads them and answers<br/>naming the card id"]
    end
    C --> D & E
    D & V --> F
    E --> G
    E --> H
    F --> S
    G --> S
    H --> S
    E -->|"comes with an opened card"| X
```

Every line works today. The meaning index needs a local embedding server; without one, search goes by words.

## Step by step

| Step | What happens | Model cost | Provided by | Status |
|---|---|---|---|---|
| 1. Write | A model reads the article and writes the long summary and the card | Once per article | Your own processing tool. `ks` sets only the file format and the checks | Works |
| 2. Check and store | The card format is checked and the cards are stored. `ks` does not check long summaries: numbers, length and privacy are up to your processing tool | None | `ks card validate`, `ks card import` | Works |
| 3. Index cards | Card terms and words go into Redis | None | `ks index rebuild` | Works |
| 4. Open a card with its long summary | `ks_get` appends the long summary to the card | None | `ks mcp serve` | Works |
| 5. Passage word index | Long summaries are split and found by words | None | `ks index rebuild`, `ks search`, `ks_search`; on when there is a `long/` directory | Works |
| 6. Passage meaning index | Passages are embedded and found by meaning | None (local model) | The same commands, with `KS_EMBED_URL` naming a local embedding server. Without it, everything up to step 5 still works | Works |
| 7. Answer | The passages are read and answered from, with sources | Session usage | The AI session (Claude Code) | Works |

## Long summary and card

- The **long summary** holds the answers. It covers the main claims of every section and keeps numbers, names and conditions as the article has them. It runs from 6 to 35 sentences, depending on the article.
- The **card** is for choosing. It has a 3-line summary, keywords, problems and limits, so 40 candidates can be read quickly.

Both use the same `id` and are tied to the article by its hash (`sha256`). When `source_sha256` in the long summary differs from the card's hash, the summary is out of date and is not shown.

## How passages are found (steps 5 and 6)

1. A long summary is cut into passages of about 1,200 characters that overlap by about 200. Each passage starts with the article's title.
2. The word index uses English words and two-character pieces of Korean, so a word is found with any particle attached.
3. The meaning index uses a local embedding model (bge-m3), so different wording is found when the meaning is close.
4. An article ranks by its best passage. The card ranking and the two passage rankings are merged, and a result shows the part of the passage that matched. This is for owners and admins; a reader key gets the card ranking alone.

Word search is good at exact names and meaning search at rephrased questions, so both are used.

## Why this design

These numbers come from a private experiment (2026-12-22). A model wrote 57 questions whose answers are in the details of an article. The table shows how often the article with the answer was in the top 10, among 3,000 articles.

| Method | In the top 10 |
|---|---|
| Card word search | 70% |
| Cards + long summary word search | 77% |
| Source passages, meaning search | 82% |
| Long summaries, word + meaning search | 86% |

On the full pool of 18,746 cards the same 57 questions gave 53% with the card search alone and 70% with cards and passages merged by words and meaning (2026-12-23), which is what `ks search` does now.

The full answer was on the card for 4 to 5 of the 57 questions and in the long summary for all 57 (two models judged this separately).

**Limits.** 57 questions is a small set, a model wrote them, and the pool was smaller than the full one. A long summary is not the article: whatever the summary left out or got wrong cannot be found by searching it. Open the source URL on the card before an important decision.

## Where it runs (decided 2026-12-23)

The search server does all the work. A person who searches connects an AI session to its MCP address with a key (for now through an SSH tunnel), and runs no embedding model and keeps no index or cards.

| Part | Where | Today |
|---|---|---|
| Files (`cards/`, `long/`, `vocab/`) | git, copied to the server | Works |
| Redis, `ks mcp serve`, the embedding model for questions | The server | Works. The operator sets up each part by hand |
| Embeddings of new passages | The server, in the background after the word index is live | Works, with two rebuilds ([below](#new-passages-without-stopping-the-search)) |
| Starting everything with one `docker compose` command | The server | Not yet. The compose file starts Redis only |
| Telling the user that meaning search was off | The search result | Works. `meaning_search` has `used` and, when that is false, a `reason`. A reader key does not get it |

The embedding model stays off the client on purpose. Otherwise every user would run a model of about 600 MB, and results would differ from person to person whenever one of them was down.

**Known limit.** The embedding model gets 3 seconds to answer a question. When it takes longer, that question goes by words. So does every question in the next 5 seconds, and the first one after that, which only checks that the model is back. The result says so. On a virtual server the usual reason is memory that went cold while nobody searched, and there are two causes:

- **Swap in the guest.** An idle model can be moved to swap and then need longer than 3 seconds to wake up (3.7 s measured on my server). Set `MemorySwapMax=0` in the systemd unit of the embedding server and restart it.
- **The host, the larger cause.** The provider's host can take idle memory back. The guest sees no swap and no disk reads, yet the first touch of that memory runs at about 30 MB/s. After 5.5 idle hours the first search took 7.9 s, against 0.5 s when warm, and it lost meaning search. Turning swap off did not fix that. `--keep-warm 10` prevents this. On the same server, with 20,269 cards, the first search after 4.3 idle hours took 0.9 s, and two searches sent just before the next round took 0.6 s each. All three used meaning search. These are three measurements on one server. Without the flag, memory there stayed warm for 30 idle minutes and was cold after 60. At start, and again 10 minutes after each round, the server then reads what a search uses: one embedding call, the check of the files, the vocabulary and the index in Redis. A round is long even when everything is warm: with 20,256 cards on a local machine it was about 25,000 short queries and took 10 s. To see whether the pause is short enough, compare the `ms=` in the log with that of a round run right after another one (restart the server just after a round ends). Shorten the pause only if it is clearly higher.

### New passages without stopping the search

After the files on the server change, rebuild twice:

1. `ks index rebuild` with `KS_EMBED_URL` empty. It takes about a minute. New cards are found by words at once, and passages that already have a vector by meaning too.
2. `ks index rebuild` again in the background, with `KS_EMBED_URL` naming a **second** embedding server. It embeds what is missing, and the first index serves until this one is ready. It can be stopped at any time: finished vectors are kept in `.cache/`.

The second embedding server keeps questions fast: one that is busy with passages would answer them late. Give it a low priority (`Nice=19`) and fewer threads. On my server (8 cores, no GPU) the second one ran with 2 threads and a CPU limit of 150%: 2,791 new passages took about 4 hours, and of 60 questions sent meanwhile the slowest took 1.4 s to embed. With 3 threads and 300% some questions missed the 3-second limit and were searched by words only. Stop the background rebuild before the files change again, or it switches to an index of the old files and search is refused until the next rebuild.

## Rules for running it

- **Edit files only.** The index is rebuilt from them. Redis also holds the API keys and the application log, which cannot be rebuilt, so back those up. When the files and the index differ, `ks` refuses to search and prints the rebuild command.
- **Recompute only what changed.** An embedding is reused while the passage text and the model name stay the same. The vectors are kept in `<data>/.cache/passages-bge-m3.vec`; leave that directory out of version control.
- **It works without embeddings.** When the model server is down, word search goes on.
- **Access.** Long summaries go to owners and admins only. A reader key gets a fixed list of card fields.
- **Measure before changing.** Compare the same questions before and after a change to the index or the ranking ([eval](eval.md)).

## TO-BE: a separate vector database

One Redis is enough at the present size. The conditions for looking at this again are under "Target structure" in [SEARCH-AND-RAG](SEARCH-AND-RAG.md). Such a move would replace only the copies in Redis: the files, the ids and the MCP tools stay the same.
