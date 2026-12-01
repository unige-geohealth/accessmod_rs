# AccessMod 6 user manual

One [Quarto](https://quarto.org) book per language (`en/`, `fr/`, `es/`), as a
site and a PDF; screenshots by Playwright on the real application, in each
language. English is the source. Writing rules, words and annotations:
[`STYLE.md`](STYLE.md).

Needs Node, Quarto 1.11 and, for the screenshots, the toolchain of the
application (Rust, GDAL).

```sh
npm ci
npm run dev:doc                          # live preview of the English book
npm run dev:doc -- en --host 0.0.0.0     # idem, reachable from the local network
npm run build && npm run manual:shots    # client, then every screenshot (en, fr, es)
npm run manual:shots -- --project=en     # one language
npm run manual:check                     # rules of STYLE.md
npm run manual:build                     # site and PDFs, in manual/dist
```

| File | Role |
| --- | --- |
| `<lang>/*.qmd`, `<lang>/_quarto.yml` | Pages and contents; the same file names in every language |
| `_common.yml`, `theme.scss`, `typst-show.typ` | Shared settings, site and PDF look |
| `ui.lua`, `figures.lua`, `legend.lua` | `{{< ui key >}}` and `{{< mark n >}}`, scale of the figures, items under them |
| `glossary.json` | Terms in three languages |
| `shots/` | Capture scripts (`*.spec.ts`) and annotations (`overlay.ts`) |
| `scripts/` | Preview, build, check |

Generated, never committed: `<lang>/img/`, `fonts/`, `_version.yml`, `dist/`.

A translated page carries, in its front matter, `source-hash`: the first 12
digits of the SHA-256 of the English page it translates; `manual:check` warns
when that page changed.
