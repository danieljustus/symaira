# Bot-detection measurements per engine

Baseline evidence for [#1557](https://github.com/danieljustus/symaira/issues/1557), the
measurement half of epic [#1555](https://github.com/danieljustus/symaira/issues/1555).
Anti-bot work without measurement is guessing, so every hardening issue
([#1558](https://github.com/danieljustus/symaira/issues/1558)–#1561) states its before/after
numbers from this harness instead of an opinion.

The harness lives in [`port/bench/bot_detection.py`](../../port/bench/bot_detection.py) and
is a native measurement, never part of `cargo test`: the default workspace test run still
needs no browser.

```sh
cd brain/browse
export SYMBROWSE_BOT_DETECTION=1
python3 port/bench/bot_detection.py --engine chrome --engine firefox \
    --binary "${CARGO_TARGET_DIR:-target}/debug/symbrowse"
```

## What it measures

A loopback fixture server (127.0.0.1, ephemeral port) serves our own probe page and, when
available, the third-party libraries. The page collects raw facts inside the engine and
posts them back; no `eval`, no injection, no third-party network traffic.

| Category | Signals |
|---|---|
| `webdriver` | `navigator.webdriver`, `window`/`document` automation globals (`cdc_`, `$wdc_`, `__webdriver*`, `__playwright*`, …) |
| `ua` | headless markers in the UA string, User-Agent Client Hints brands, UA-vs-client-hint version, UA-vs-`navigator.platform` |
| `fingerprint` | plugin count, `navigator.mimeTypes` completeness, language consistency, `Notification.permission` vs `permissions.query` |
| `cdp_bidi` | console-getter serialization trap: a getter on a logged object fires only when the protocol serializes page objects |
| `headless_runtime` | window outer size, `window.chrome`, `navigator.pdfViewerEnabled`, WebGL vendor/renderer (software rendering), media devices, hardware/screen facts |

Verdicts: `leak`, `clean`, `info` (recorded, no pass rule), `not_applicable` (the engine
cannot have the signal), `unknown` (the page could not observe it). `unknown` never counts
as `clean` — a measurement that lost its value must not read as a fix.

## Engine matrix

| Engine | Mode | Runnable unattended | Consent |
|---|---|---|---|
| `chrome` | `headless` | yes | `SYMBROWSE_BOT_DETECTION=1` |
| `firefox` | `headless` (the engine always launches headless) | yes | same |
| `chrome` | `headed` | **no** — opens a window on the person's screen | also `SYMBROWSE_BOT_DETECTION_HEADED=1` |
| `safari-attach` | `attached` | **no** — drives the person's running Safari | also `SYMBROWSE_BOT_DETECTION_OWNER=1` |
| `safari-bidi` | `attached` | **no** — takes Safari's single automation session | also `SYMBROWSE_BOT_DETECTION_OWNER=1` |

Chrome and Firefox runs get a throwaway `HOME`/XDG root under `/tmp` plus a random
per-run state key, so no profile, cookie or key of the person is reused. Safari engines
deliberately keep the real environment because attaching to the person's Safari *is* the
measurement; that is why they need explicit owner consent.

Pending owner runs (not measured on 2026-12-11, they touch the desktop):

```sh
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_HEADED=1 \
    python3 port/bench/bot_detection.py --engine chrome --mode headed --binary <symbrowse>
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_OWNER=1 \
    python3 port/bench/bot_detection.py --engine safari-attach --binary <symbrowse>
SYMBROWSE_BOT_DETECTION=1 SYMBROWSE_BOT_DETECTION_OWNER=1 \
    python3 port/bench/bot_detection.py --engine safari-bidi --binary <symbrowse>
```

## Reports

One JSON file per engine and date, named `<YYYY-MM-DD>-<engine>-<mode>.json`, written to
this directory. Each report carries the exact browser version and executable sha256, the
macOS version and build, the `symbrowse` commit and binary sha256, the observed request
headers, every signal with its verdict and the evidence value, the raw observations, and
the library verdicts with the pinned artifact identity.

`port/bench/test_bot_detection.py` validates committed reports (required fields, verdict
vocabulary, leak list vs. signal verdicts) so a report cannot silently drift into a shape
nobody can compare.

### Baseline 2026-12-11 (macOS 27.2.1, 26B131)

| Engine | Browser | Leaks | BotD |
|---|---|---|---|
| `chrome` headless | Google Chrome 158.0.8127.37 | `navigator.webdriver`, `ua.headless_marker` | `bot: true` — `detectWebDriver`, `detectAppVersion`, `detectUserAgent` |
| `firefox` headless | Mozilla Firefox 161.0.1 | `navigator.webdriver` | `bot: true` — `detectWebDriver` |

Everything else measured clean on both engines: no automation globals, no client-hint
inconsistency, intact plugin/MIME data and languages, consistent notification permissions,
a hardware WebGL renderer, a real outer window size, and — notable for the CDP engine — no
console-argument serialization. Chrome additionally sends `HeadlessChrome/158.0.0.0` in
both the UA string and `navigator.appVersion`, which Firefox does not do in any surface.

## Third-party libraries

Both candidates are MIT licensed and were checked before use; neither is vendored, because
third-party code in this Apache-2.0 tree would need its own NOTICE upkeep for no gain. The
harness fetches the pinned bytes at run time, verifies the sha256 from
[`port/fixtures/bot-detection/libraries.json`](../../port/fixtures/bot-detection/libraries.json)
and refuses a mismatch. Downloads are cached in `brain/browse/.cache/bot-detection/`
(gitignored).

| Library | License | Pin | Status |
|---|---|---|---|
| [BotD](https://github.com/fingerprintjs/BotD) | MIT | `@fingerprintjs/botd@2.0.0`, ESM bundle `f438ed25…` | runs from the loopback page; `collect(sources)` + `detect()` plus per-component states are recorded |
| [CreepJS](https://github.com/abrahamjuliot/creepjs) | MIT | commit `10aa6724…`, `index.html` `e5932890…`, `creep.js` `80f43f36…` | supported (`--libraries botd,creepjs`) but deferred, see below |

CreepJS is a multi-file site, not a bundle, so it is loaded from its pinned jsdelivr
deployment after both artifacts verify. Its verdict can only be read through
`symbrowse eval`, and on the measured build `eval` times out on every page (25 s,
`operation_timeout`) — a defect outside this harness. The probe page therefore posts its
own payload instead of depending on `eval`, which is why the baseline exists at all.
Re-run with `--libraries botd,creepjs` once `eval` works.

A `BotD` `botKind` is a coarse label: in BotD 2.0.0 `detectWebDriver` itself returns
`headless_chrome`, so `navigator.webdriver` on Firefox is reported as that kind. Read the
`detections` and `components` blocks, not the label alone.

## How hardening issues use this

Each of #1558–#1561 attaches two runs of the same command — one on its base commit, one on
the branch — for the engines it touches, and states the changed signals:

```sh
git switch <issue branch>
python3 port/bench/bot_detection.py --engine <engine> --binary <that build>/symbrowse
```

A hardening change is justified when a signal moves from `leak` to `clean` while no other
signal regresses and the BotD `detections` list loses the corresponding entry. A change
that only removes a `not_applicable`/`info` row is not evidence.

## Limitations

- One sample per engine. The harness records a state, not a distribution; a signal that
  flips between runs has to be measured twice deliberately.
- The loopback probe page cannot measure what a real search engine sees (IP reputation,
  TLS fingerprint, request pacing). Those belong to #1558.
- `permissions.notifications` normalizes Firefox's wording (`Notification.permission`
  `default` vs `permissions.query` `prompt`), which is a vocabulary difference, not a leak.
- Plugin/MIME consistency follows BotD's rule (every `navigator.mimeTypes` entry names its
  `enabledPlugin`); comparing plugin-entry MIME counts would flag every honest Chrome.
- Safari engines are unmeasured here, and `safari-bidi` cannot be measured at all while
  another process holds Safari's automation session.
