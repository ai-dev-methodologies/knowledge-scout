# Sample pool: current ranking

The table `ks eval` prints for [queries.json](queries.json), made from [baseline.json](baseline.json) (the committed baseline the CI job compares against). Do not edit it by hand; docs/eval.md shows how to regenerate both.

Engine `lexical`, 40 queries, k=10, golden sha256 `2c1f17dae177`.

| mrr | ndcg@10 | recall@10 |
| --- | --- | --- |
| 0.9500 | 0.9500 | 0.9500 |

| type | queries | mrr | ndcg@10 | recall@10 |
| --- | --- | --- | --- | --- |
| concept | 5 | 1.0000 | 1.0000 | 1.0000 |
| cross-lingual | 3 | 0.3333 | 0.3333 | 0.3333 |
| english | 9 | 1.0000 | 1.0000 | 1.0000 |
| hard-negative | 4 | 1.0000 | 1.0000 | 1.0000 |
| korean | 10 | 1.0000 | 1.0000 | 1.0000 |
| multi-term | 4 | 1.0000 | 1.0000 | 1.0000 |
| title | 5 | 1.0000 | 1.0000 | 1.0000 |

| qid | type | first relevant rank | mrr | ndcg@10 | recall@10 |
| --- | --- | --- | --- | --- | --- |
| G01 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| G02 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| G03 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| G04 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| G05 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| G06 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| G07 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| G08 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| G09 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| G10 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| T01 | title | 1 | 1.0000 | 1.0000 | 1.0000 |
| T02 | title | 1 | 1.0000 | 1.0000 | 1.0000 |
| T03 | title | 1 | 1.0000 | 1.0000 | 1.0000 |
| T04 | title | 1 | 1.0000 | 1.0000 | 1.0000 |
| T05 | title | 1 | 1.0000 | 1.0000 | 1.0000 |
| N01 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| N02 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| N03 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| N04 | english | 1 | 1.0000 | 1.0000 | 1.0000 |
| K01 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| K02 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| K03 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| K04 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| K05 | korean | 1 | 1.0000 | 1.0000 | 1.0000 |
| C01 | concept | 1 | 1.0000 | 1.0000 | 1.0000 |
| C02 | concept | 1 | 1.0000 | 1.0000 | 1.0000 |
| C03 | concept | 1 | 1.0000 | 1.0000 | 1.0000 |
| C04 | concept | 1 | 1.0000 | 1.0000 | 1.0000 |
| C05 | concept | 1 | 1.0000 | 1.0000 | 1.0000 |
| M01 | multi-term | 1 | 1.0000 | 1.0000 | 1.0000 |
| M02 | multi-term | 1 | 1.0000 | 1.0000 | 1.0000 |
| M03 | multi-term | 1 | 1.0000 | 1.0000 | 1.0000 |
| M04 | multi-term | 1 | 1.0000 | 1.0000 | 1.0000 |
| H01 | hard-negative | 1 | 1.0000 | 1.0000 | 1.0000 |
| H02 | hard-negative | 1 | 1.0000 | 1.0000 | 1.0000 |
| H03 | hard-negative | 1 | 1.0000 | 1.0000 | 1.0000 |
| H04 | hard-negative | 1 | 1.0000 | 1.0000 | 1.0000 |
| X01 | cross-lingual | - | 0.0000 | 0.0000 | 0.0000 |
| X02 | cross-lingual | - | 0.0000 | 0.0000 | 0.0000 |
| X03 | cross-lingual | 1 | 1.0000 | 1.0000 | 1.0000 |
