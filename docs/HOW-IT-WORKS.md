# From an article to an answer

[README](../README.md) | English | [한국어](ko/HOW-IT-WORKS.md)

This page follows one article until it answers a question: a model writes a card and a long summary, the matching passages are found, and an AI session answers from them. For each step it says whether it works today and who provides it.

## The whole picture

```mermaid
flowchart TB
    subgraph MAKE["Make: once per article"]
        A["Source article"] --> B["A model reads it once and writes<br/>long summary · card"]
        B --> C["Automatic checks<br/>format · numbers · length · privacy"]
    end
    subgraph FILES["Source of truth: files in git"]
        D["cards/<br/>to choose from"]
        E["long/<br/>to answer from"]
        V["vocab/<br/>terms"]
    end
    subgraph REDIS["Copies: Redis, rebuilt at any time"]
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
    E -.-> G
    E -.-> H
    F --> S
    G -.-> S
    H -.-> S
    E -->|"comes with an opened card"| X
```

Solid lines work today. Dotted lines come next.

## Step by step

| Step | What happens | Model cost | Provided by | Status |
|---|---|---|---|---|
| 1. Write | A model reads the article and writes the long summary and the card | Once per article | Your own processing tool. `ks` sets only the file format and the checks | Works |
| 2. Check and store | The format is checked and the files are stored | None | `ks card validate`, `ks card import` | Works |
| 3. Index cards | Card terms and words go into Redis | None | `ks index rebuild` | Works |
| 4. Open a card with its long summary | `ks_get` appends the long summary to the card | None | `ks mcp serve` | Works |
| 5. Passage word index | Long summaries are split and found by words | None | Planned as a default part of `ks` | Next |
| 6. Passage meaning index | Passages are embedded and found by meaning | None (local model) | Planned as a default part of `ks`. Without the model, everything up to step 5 still works | After that |
| 7. Answer | The passages are read and answered from, with sources | Session usage | The AI session (Claude Code) | Works |

## Long summary and card

- The **long summary** holds the answers. It covers the main claims of every section and keeps numbers, names and conditions as the article has them. It runs from 6 to 35 sentences, depending on the article.
- The **card** is for choosing. It has a 3-line summary, keywords, problems and limits, so 40 candidates can be read quickly.

Both use the same `id` and are tied to the article by its hash (`sha256`). When `source_sha256` in the long summary differs from the card's hash, the summary is out of date and is not shown.

## How passages are found (steps 5 and 6)

1. A long summary is cut into passages of about 1,200 characters that overlap by about 200. Each passage starts with the article's title.
2. The word index uses English words and two-character pieces of Korean, so a word is found with any particle attached.
3. The meaning index uses a local embedding model (bge-m3), so different wording is found when the meaning is close.
4. The two rankings are merged, and passages of one article are grouped.

Word search is good at exact names and meaning search at rephrased questions, so both are used.

## Why this design

These numbers come from a private experiment (2026-12-22). A model wrote 57 questions whose answers are in the details of an article. The table shows how often the article with the answer was in the top 10, among 3,000 articles.

| Method | In the top 10 |
|---|---|
| Card word search (today) | 70% |
| Cards + long summary word search | 77% |
| Source passages, meaning search | 82% |
| Long summaries, word + meaning search | 86% |

The full answer was on the card for 4 to 5 of the 57 questions and in the long summary for all 57 (two models judged this separately).

**Limits.** 57 questions is a small set, a model wrote them, and the pool was smaller than the full one. A long summary is not the article: whatever the summary left out or got wrong cannot be found by searching it. Open the source URL on the card before an important decision.

## Rules for running it

- **Edit files only.** Redis is rebuilt from them. When the files and the index differ, `ks` refuses to search and prints the rebuild command.
- **Recompute only what changed.** An embedding is reused while the passage text and the model name stay the same (applies from step 6).
- **It works without embeddings.** When the model server is down, word search goes on.
- **Access.** Long summaries go to owners and admins only. A reader key gets a fixed list of card fields.
- **Measure before changing.** Compare the same questions before and after a change to the index or the ranking ([eval](eval.md)).

## TO-BE: a separate vector database

One Redis is enough at the present size. The conditions for looking at this again are under "Target structure" in [SEARCH-AND-RAG](SEARCH-AND-RAG.md). Such a move would replace only the copies in Redis: the files, the ids and the MCP tools stay the same.
