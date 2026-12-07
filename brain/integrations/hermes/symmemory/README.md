# Hermes memory provider `symmemory`

A Hermes external-memory provider backed by a local Symaira Memory CLI. It adds
two tools, `symmemory_recall` and `symmemory_remember`, prefetches recall
context for each turn and mirrors new built-in memory entries. It stores only
explicit, durable facts and never ingests raw conversation turns.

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
