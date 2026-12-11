# Keyless Suche (`symbrowse search`)

`symbrowse search <query>` und das MCP-Tool `search` fragen mehrere Suchquellen
ohne API-Key ab, führen die Treffer zusammen und melden für jede Quelle, ob sie
geantwortet hat. Der Befehl läuft im Daemon: eine Suche ist **ein** Frame, und
jede Quelle wird mit demselben Frame geholt, den `read` beziehungsweise
`fetch.url` auch allein schicken — Policy-Gate, SSRF-Guard und Action-Journal
gelten also pro Quelle.

```bash
symbrowse search "rust async runtime" --json
symbrowse search "rust async runtime" --sources duckduckgo,wikipedia --limit 5
symbrowse search "rust async runtime" --engine chrome --json
```

## Quellen

| Quelle | Endpunkt | Transport | Warum |
|---|---|---|---|
| `duckduckgo` | `https://html.duckduckgo.com/html/?q=…` | gerenderte HTML-Seite (`read`) | keyless, stabile Ergebnisstruktur, keine JS-Pflicht |
| `mojeek` | `https://www.mojeek.com/search?q=…` | gerenderte HTML-Seite (`read`) | eigener Index, keyless |
| `wikipedia` | `https://en.wikipedia.org/w/api.php?action=query&list=search&…` | keyless JSON-API (`fetch.url` mit `raw`) | offizielle API, liefert Snippets ohne Markup |

Default sind alle drei in dieser Reihenfolge. `--sources` nimmt eine
kommagetrennte Liste (oder ein Array im MCP-Aufruf); ein unbekannter Name ist
ein `malformed_request` mit der Liste der gültigen Namen.

**Lizenz- und Herkunftsentscheidung (#1555):** Alles hier ist in diesem Repo
implementiert. Es wird kein Fremdcode übernommen; SearXNG und seine
Rust-Ports sind AGPL und kommen nicht in Frage. `metasearch2` (CC0-1.0) wäre
kompatibel, wurde aber nicht gebraucht: die Parser sind kleine Baumläufe über
die Ergebnisstruktur der jeweiligen Seite.

## Ergebnis

Ein Dokument mit `query`, `engine`, `limit`, `sources[]` und `results[]`
(Feldnamen und Status: [docs/output-schema.md](output-schema.md#suche-search-search---json)).
`sources[]` steht in Anfragereihenfolge und trägt `status` = `ok`,
`challenge`, `error` oder `timeout`. `results[]` ist dedupliziert und mit
Reciprocal Rank Fusion (`1 / (60 + rank)` je Quelle) sortiert; `rank` beginnt
bei 1.

Die Dedupe-Normalform entfernt `www.`, das Fragment, Tracking-Parameter
(`utm_*`, `fbclid`, `gclid`, `mc_cid`, `mc_eid`, `ref`, `ref_src`, `rut`,
`spm`) und einen abschließenden Slash; `http` und `https` gelten als dieselbe
Seite. Die **angezeigte** URL bleibt die, die eine Quelle genannt hat — eine
Seite, die nur über `http` gefunden wurde, wird nicht als `https` verlinkt.

## Challenge-Erkennung (#1557)

Eine Bot-Seite ist weder ein Fehler noch „keine Treffer". Der Klassifizierer
(`crates/symbrowse-fetch/src/search/challenge.rs`) sucht strukturelle Marker
der bekannten Familien:

| Familie | Marker (Auszug) |
|---|---|
| `duckduckgo_anomaly` | `data-testid="anomaly-modal"`, `anomaly-modal__title` |
| `cloudflare_challenge` | `cf-browser-verification`, `/cdn-cgi/challenge-platform`, `cf_chl_opt` |
| `google_unusual_traffic` | `Our systems have detected unusual traffic`, `id="captcha-form"` |
| `mojeek_automated_queries` | `appears to be sending automated queries` (die 403-Seite nach dem JS) |
| `mojeek_captcha` | `captcha-wrap`, `JavaScript is required to complete this challenge` |
| `altcha_challenge` | `altcha-widget`, `altcha.js` |
| `recaptcha_challenge` | `g-recaptcha`, `grecaptcha.execute`, `h-captcha` |

Regeln, die die Tests festhalten:

- Klassifiziert wird **nur**, wenn die Quelle keine Treffer geparst hat. Eine
  Erfolgsseite, die zufällig ein Marker-Wort enthält, bleibt `ok`.
- Lose Wörter wie „CAPTCHA" reichen nicht: ein Artikel *über* CAPTCHAs darf
  nicht als Challenge gelten (`article-captcha.html`).
- Jede aufgezeichnete Challenge-Fixture wird erkannt, jede aufgezeichnete
  Ergebnisseite nicht (`cargo test -p symbrowse-fetch --test search_sources`).

Die Fixtures unter `crates/symbrowse-fetch/tests/data/search/` sind kleine,
hand-minimierte Nachbauten der beobachteten Seiten — kein vollständiger
Seiten-Dump, keine fremden Inhalte.

## Live-Verhalten

Ein echter Lauf (je eine Abfrage pro Quelle, Chrome headless) ergab für diese
Maschine: `duckduckgo` → `challenge` (`duckduckgo_anomaly`), `mojeek` →
`challenge` (`mojeek_automated_queries`), `wikipedia` → `ok` mit Treffern.
DuckDuckGo und Mojeek behandeln unbeaufsichtigte Browser als Bot; die Suche
meldet das ehrlich als `challenge`, statt leere Treffer zu erfinden. Der Lauf
ist opt-in und nicht Teil der CI:

```bash
SYMBROWSE_SEARCH_E2E=1 \
SYMBROWSE_CHROME_EXECUTABLE="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  cargo test -p symbrowse-cli --test search_native -- --nocapture
```

## Engine

`search` braucht eine Engine, die Seiten rendert (`chrome`, `firefox`,
`safari-attach`, `safari-bidi`); `--engine` gilt pro Aufruf wie bei `open`,
`read` und `snapshot`. Auf der `static`-Engine bricht das Kommando mit
`operation_failed` ab und nennt die Alternative, statt leere Quellen zu
melden. Läuft die Session bereits mit einer anderen Engine, ist `--engine`
ein typisierter `conflict` (Exit 6) mit dem Hinweis, die Session zu beenden —
sie wird nie im Hintergrund einer Person neu gestartet.

## Eine Quelle ergänzen

1. `Source` in `crates/symbrowse-fetch/src/search/mod.rs` eintragen
   (Name, Endpunkt, `SourceKind::Html` oder `Json`) und in `sources()`.
2. `search_url` und `parse` in derselben Datei um den Namen erweitern; der
   Parser ist ein Baumlauf über die Ergebnisstruktur (`dom::`).
3. Eine minimierte Fixture unter `crates/symbrowse-fetch/tests/data/search/`
   ablegen und in `tests/search_sources.rs` pinnen — inklusive der
   Challenge-Seite, falls die Quelle eine zeigt.
