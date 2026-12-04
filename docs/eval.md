# Search-quality evaluation

[README](../README.md) | English

`ks eval` scores the search against a file of golden queries and prints recall@k, MRR and nDCG@10 for every query and as a
macro average, plus the latency of the search call. With `--baseline` it compares the run with an earlier report and exits
non-zero when the ranking got worse, so a change to the ranking cannot lower quality while the tests stay green.

## Run it

The public sample pool ships a golden set and a baseline, so this works on a fresh checkout. Use a Redis that holds no index
of yours, because `ks index rebuild` replaces the index under the key prefix ([servers.md](servers.md) runs a separate one).

```sh
data=examples/sample-data
export KS_KEY_PREFIX=ks-eval-local:          # with KS_REDIS_URL (or the host, port and password variables) as in INSTALL.md
ks index rebuild --data $data --vocab $data/vocab/terms.json
ks eval --golden $data/queries.json --data $data --vocab $data/vocab/terms.json --baseline $data/baseline.json
```

| Option | Meaning |
|---|---|
| `--golden <file>` | the golden queries (below) |
| `--data <dir>` | the pool: `<dir>/cards`, and `<dir>/vocab/terms.*` unless `--vocab` is given |
| `--k <n>` | recall@k cutoff, 1 to 400 (default 10). nDCG is always @10; MRR is read over the top max(k, 40) |
| `--format text\|json\|markdown` | text is the default. `json` is the report below, `markdown` the tables of [BASELINE.md](../examples/sample-data/BASELINE.md) |
| `--baseline <file>` | an earlier `--format json` report to compare with |
| `--tolerance <x>` | the largest fall of a macro metric that still passes (default 0.02, absolute) |
| `--engine lexical\|fusion\|both` | which ranker to score (default `lexical`, which is `ks search`); see [Fusion](#fusion) |

`ks eval` only reads the index. The index is checked as `ks search` checks it: an index built from other card files or another vocabulary than the ones
given is refused, with the rebuild command in the error. Every card id the golden file labels must be a searchable card of
the pool; a label that can never be found would be a permanent miss.

## The golden file

It is the file `ks search --queries` reads, with labels added to each query:

```json
{"qid": "G05", "kind": "keyword", "type": "english", "query": "write unit tests in Rust", "terms": ["rust", "unit-testing"],
 "expect": ["9033d86b9e3ffabf"], "partial": ["f67c0241851b48ae"],
 "evidence": {"9033d86b9e3ffabf": "#[test]를 붙인 함수가 테스트이고", "f67c0241851b48ae": "예제, 프로토타입, 테스트에서는 unwrap이나 expect로 바로 panic해도 된다"},
 "top": 3}
```

| Field | Used by | Meaning |
|---|---|---|
| `qid`, `query`, `terms` | search | as for `ks search` |
| `expect` | eval | card ids that answer the query (grade 2). At least one |
| `partial` | eval | card ids that help without answering it (grade 1). Optional; an id is in one list only |
| `type` | eval | a label the report groups by (title, concept, korean, ...). Optional |
| `kind`, `top`, `evidence`, `decoy` | the sample pool's own tests | `kind` is `keyword` or `natural`; `top` asserts the labeled cards are in the top n; `evidence` and `decoy` are below. `ks eval` ignores them |

The grades follow the search lab: 2 directly answers, 1 partially useful. A retrieved card without a label counts as not relevant.

## The metrics

All three are computed on the ranked list of card ids that the search returned (the top max(k, 40)), each card at its first position.

- **recall@k**: labeled cards in the top k divided by all labeled cards (either grade).
- **MRR**: 1 divided by the rank of the first labeled card, 0 when none is retrieved. Averaged over queries it is the mean reciprocal rank.
- **nDCG@10**: the sum over the top 10 of `grade / log2(rank + 1)`, divided by the same sum for the ideal order of the labeled cards. Grade 2 cards count double, so putting a partial card above a direct answer costs score.
- **Macro average**: the plain mean over queries. `by_type` repeats it per `type`.
- **Latency p50 / p95**: wall time of one search call per query, nearest-rank percentiles, in milliseconds. It is informational: it depends on the machine and is never compared with the baseline. With the Redis backend a call includes the freshness re-check that `ks search` also does.

The definitions are those of the search lab's harness, so a number here means what it means there.

## The report and the baseline comparison

`--format json` prints one report: `engine`, `k`, `depth`, the golden file's `sha256`, the `macro` averages, `by_type`,
`latency_ms`, and for every query its scores, the rank of its first labeled card, and the rank of each labeled card
(`null` when it was not retrieved). Scores are rounded to six decimals, so the same ranking gives the same text on every
machine except for `latency_ms`.

With `--baseline`:

- a macro metric (recall@k, MRR, nDCG@10) that is lower than in the baseline by more than `--tolerance` is a **regression**: exit 1;
- every query whose score is lower than in the baseline, by any amount, is listed with the metrics that fell and the labeled cards that moved down. The list is printed whether or not the run fails;
- a baseline that was made for another engine, another `k`, or **another golden file** is refused (exit 2), not compared. Changing a query or a label changes the golden file's digest, so the baseline must be regenerated in the same change;
- a baseline that lacks one of the three macro metrics, or holds a value that is not a finite number, is refused too (exit 2): a metric it does not hold could fall without failing the run.

Exit codes: 0 passed, 1 regression, 2 unusable input or error. With `--format json` or `markdown`, stdout carries only the report,
so `ks eval --format json > baseline.json` makes a baseline; the comparison is printed to stderr.

## The sample pool

[`examples/sample-data/queries.json`](../examples/sample-data/queries.json) holds 40 queries over the 17 public cards:

| type | queries | what it tests |
|---|---|---|
| `title` | 5 | the card's exact title as the query |
| `concept` | 5 | the idea in different words, without the card's keywords |
| `korean` | 10 | Korean questions and problem statements |
| `english` | 9 | English queries, most with vocabulary terms |
| `multi-term` | 4 | three or four vocabulary terms at once |
| `hard-negative` | 4 | a decoy card shares the query's surface words but is not the answer |
| `cross-lingual` | 3 | English paraphrases of Korean cards, with no vocabulary term to bridge them |

**How the labels were justified.** Every labeled card carries an `evidence` phrase quoted from that card's own text, and
`sample_pool_golden_labels_are_justified` fails when a label has no quote, a quote is not in the card, or the quotes do
not cover exactly the labeled cards. A `hard-negative` query lists its `decoy` cards and why they look relevant; a decoy
must not be labeled. A card is `expect` only when its text answers the query, `partial` when it helps without answering
(for example the retry card for "prevent cascading failure": it explains that aggressive retries overload a struggling
service). The first 37 queries were labeled from the card text before any ranking was looked at; the three `cross-lingual` queries were added afterwards, labeled the same way, to give the gate room to move.

The current ranking is in [BASELINE.md](../examples/sample-data/BASELINE.md) (made from
[baseline.json](../examples/sample-data/baseline.json)). **Limits:** 17 cards is a pool where most queries are solved, so
the macro averages are close to 1 and only the `hard-negative` and `cross-lingual` groups have room to move; the gate
catches regressions in what already works, and it says little about quality on a large pool. The numbers are not
comparable with the README's measurements on the private pool.

## CI

The `eval` job in `.github/workflows/ci.yml` starts the same Redis as the test job, builds the sample index under the
prefix `ks-eval-ci:`, and runs `ks eval` against `examples/sample-data/baseline.json` with the default tolerance. It fails
on a regression (the queries that got worse are in the log) and uploads the JSON report as the `ks-eval-report` artifact.
The same comparison, with the file backend, also runs in `cargo test` (`the_committed_baseline_is_current`).

## Updating the baseline

A baseline records what the ranking is, so it changes only on purpose and in the same change as its cause:

1. Change the ranking code, the vocabulary, the cards, or the golden file.
2. Run `ks eval --baseline` as above. If it exits 1, decide whether the loss is the price of something you want. If not, fix the change. If so, say why in the commit message.
3. Regenerate both files from a Redis index of the sample pool:

```sh
ks eval --golden $data/queries.json --data $data --vocab $data/vocab/terms.json --format json > $data/baseline.json
{ printf '# Sample pool: current ranking\n\nThe table `ks eval` prints for [queries.json](queries.json), made from [baseline.json](baseline.json) (the committed baseline the CI job compares against). Do not edit it by hand; docs/eval.md shows how to regenerate both.\n\n'
  ks eval --golden $data/queries.json --data $data --vocab $data/vocab/terms.json --format markdown; } > $data/BASELINE.md
```

4. Commit `baseline.json`, `BASELINE.md` and the change together; the diff of `baseline.json` shows which queries moved.

An improvement does not fail the gate, but the old baseline then no longer shows it: regenerate it so the next regression
is measured from the better ranking. A change to the golden file always needs a new baseline. The latency numbers in the
file come from the machine that made it and mean nothing for a comparison.

## Fusion

`ks eval --engine fusion` scores `ks fusion search` on the same golden file, and `--engine both` prints the lexical report,
the fusion report and the two side by side (the macro averages, then the queries whose nDCG differs). The fusion index must
already exist: build it with `ks fusion build --model <your model file>` ([FUSION.md](FUSION.md)) on the same `--data`.
Use `--fusion-prefix` for its key prefix, `--fusion-switch auto|on|off` and `--embed-url` for the embedding path; the report's
`detail` says which path each query took.

No fusion model is committed to this repository, so without an index (or with one built from other cards, or an unusable
one) the fusion engine is **skipped**: `ks eval` prints `fusion skipped: <reason>` to stderr, exits 0, and in JSON writes
`{"engine": "fusion", "skipped": "<reason>"}`. A skipped engine measured nothing, so `--baseline` with it says the baseline
was not compared and does not pass or fail anything. `--baseline` gates one engine, so it cannot be combined with `--engine both`,
and a lexical baseline cannot be used for `--engine fusion`.
