# Hermes memory provider `symmemory`

A Hermes external-memory provider backed by a local Symaira Memory CLI. It adds
two tools, `symmemory_recall` and `symmemory_remember`, prefetches recall
context for each turn and mirrors built-in memory writes (`add`, `replace`,
`remove`). It stores only explicit, durable facts and never ingests raw
conversation turns.

## Install

```bash
hermes plugins install https://github.com/danieljustus/symaira.git#brain/integrations/hermes/symmemory
```

Then set `memory.provider: symmemory` in the Hermes profile.

## Backend

| Order | CLI | When |
|---|---|---|
| 1 | `SYMAIRA_MEMORY_COMMAND` (e.g. `symaira agents memory`) | set explicitly |
| 2 | `symmemory` | installed: an existing legacy store stays in use |
| 3 | `symaira agents memory`, then `symbrain memory` | the Rust store |

The legacy `symmemory` store and the Rust store are separate databases.
Switching backends does not move memories; migrate first, then set
`SYMAIRA_MEMORY_COMMAND`.

## Mirrored writes

`on_memory_write` mirrors the three write actions Hermes reports:

| Action | Mirror |
|---|---|
| `add` | store the entry (`--kind user` for `target=user`, else `reference`) |
| `replace` | delete the stored entry whose content is exactly `metadata["previous_content"]`, then store the new text |
| `remove` | delete the stored entry whose content is exactly `metadata["previous_content"]` |

The identity of a replace/remove is the entry the store reports it removed
(`previous_content`). When that is missing the write is skipped: deleting by
`old_text` alone could delete the wrong entry, and storing the new text alone
would leave a stale duplicate. Secret-bearing content is still refused.

## Background review

Hermes reviews each turn in a forked, tool-whitelisted agent (`memory` and
`skills`) and writes the facts it finds with the built-in memory tool. This
provider accepts those writes: `initialize()` is write-enabled for
`agent_context` `primary` and `background_review`, and a write that arrives in
another context is still mirrored when the harness marks it
`metadata["write_origin"] == "background_review"` (that metadata is built by
Hermes, not by the model). Subagent, cron and flush contexts stay read-only.

Review writes are marked, not hidden: the CLI call carries
`--author hermes:background_review` and
`--metadata '{"write_origin": "background_review"}'`, so a stored entry can be
traced to the review that wrote it. The entry itself stays in the normal store
and in retrieval — the point of the review is a durable fact, not a
quarantined one.

What is never stored is the review's own harness prompt: `sync_turn` is a
no-op, so no transcript is harvested, and only the entry passed to
`on_memory_write` (or to `symmemory_remember`) is written.

**Remaining Hermes-side gap.** The review fork is built with `skip_memory=True`
(`agent/background_review.py`), which leaves its `_memory_manager` unset, so no
`on_memory_write` reaches any provider from a review today — the mirror above
only fires once Hermes attaches the provider to the fork (or forwards the
mirror itself). That change lives in Hermes, not in this repository.

## Secret filter

Facts that carry a credential value are refused on write and dropped on
recall: a keyword (`password`, `api key`, `token`, `secret`, ...) followed by
`:` or `=` and a value of at least 12 characters from at least two character
classes, `Bearer` with a long token, known provider prefixes (`sk-`, `ghp_`,
`xkeysib-`, `AKIA`, ...) and private-key blocks. Prose that only mentions such
words ("email and password sign-in") is stored normally.

## Tests

```bash
python3 -m unittest discover -s brain/integrations/hermes/symmemory/tests -v
```
