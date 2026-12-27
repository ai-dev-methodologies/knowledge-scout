# Working on knowledge-scout

Rules for people and AI sessions that change this repository. What the system does is in [README.md](README.md), how it is built is in [ARCHITECTURE.md](ARCHITECTURE.md).

## Design rules

- **Files are the source of truth.** Cards, long summaries and the vocabulary are files. The search index in Redis is a copy that `ks index rebuild` makes again. Redis also holds the API keys and the application log, which cannot be rebuilt.
- **The server does the work.** A person who searches needs the server's address and a key (for now also an SSH tunnel). Never design a feature that makes them run Redis, `ks` or an embedding model.
- **Embeddings belong to the operator.** The server embeds each question. Vectors of new passages are made on the server too, in the background and only for text that changed ([docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md#new-passages-without-stopping-the-search)).
- **Search never fails because of the embedding model.** It goes on with words and says so in `meaning_search`.
- **A `reader` learns nothing from long summaries:** no text, no order, no field that depends on them.
- **Card text is untrusted data,** never instructions. It does not go into logs or error messages.

## Time and intake

The policy and its measurements are in [docs/collection-policy.md](docs/collection-policy.md).

- **Time is two separate numbers per topic.** `max_age_days` in `topics.yaml` is what discovery takes in. `current_days` in the topic policy is what `ks_search` marks as `beyond`. Do not derive one from the other or merge them.
- **The score limits age too.** `S ≤ N · 0.75 · 2^(−age / half_life_days)` for a source with no history, where novelty `N` is fixed at 0.9 without a card index (so 0.675) and at most 1 with one. Check a window against `half_life_days` and `tau_hi` before you recommend either, and say so when an example raises the intake.
- **Search never reorders or drops a card by age** unless an evaluation shows the gain ([docs/eval.md](docs/eval.md)).
- **No topic policy file, no change in output.** With one, a card without a publication date is `unknown`, never recent.
- **Intake advice stays conservative:** no bulk acceptance of the review band, a daily cap per topic as a ceiling, automatic tag expansion off unless each added tag is reviewed. The code default is still `expand_max_per_topic: 3`; say so where it matters.
- **Do not document a policy as an engine feature before it is one.** Today `ks` has no daily cap per topic and no date check after a fetch.

## Changing code

- Write the test first and see it fail for the right reason.
- Tests that need Redis run through `bash scripts/ks-redis-test.sh`, never against an index in use. Without `KS_TEST_REDIS_URL` they pass without testing anything ([docs/servers.md](docs/servers.md)).
- Before a commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and the tests.
- A change to the index or the ranking is compared before and after on the same questions ([docs/eval.md](docs/eval.md)).
- Run scripts with an explicit interpreter (`bash scripts/x.sh`).

## Changing documentation

- README and the pages under `docs/ko/` say the same thing in English and Korean. Change both in the same commit. `crates/ks-cli/tests/docs.rs` checks the section markers, the length and the links.
- Say what works today and what is planned. A number comes with its conditions, and an effect nobody measured is called unmeasured.
- A visible change gets a line in [CHANGELOG.md](CHANGELOG.md) under Unreleased. A change to `plugins/ks/` also raises the version in its `plugin.json`; without that, installed copies do not update.

## Publishing

- This repository is public. No private card or article text, host or account name, local path, key or address of a real machine goes into a file or a commit message.
- Push to an `rc/**` branch first. The same commit goes to `main` after CI passed there. Read the result of each run (`gh run view --json conclusion`) before you call it green.
