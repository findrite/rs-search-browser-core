# Licence and security report

Audited 21 Dec 2026 from `cargo metadata --locked` resolve graphs (normal and
build dependencies of the five Findrite crates; dev-only dependencies
excluded). cargo-deny was not installed, so nothing new was installed for
this; the script lives in the session scratchpad (`licences.py`).

## First-party and upstream

| Component | Licence | Notes |
|---|---|---|
| `a3s-search` (repository root, upstream A3S Search) | MIT | Notice and attribution kept unchanged; changes limited to the three upstreamable fixes in `crates/README.md` |
| `findrite_*` crates | Proprietary (`crates/LICENSE-FINDRITE`) | Holder written as "Findrite", which **needs confirmation** |
| `browser_oxide`, `browser_oxide_universal` 0.1.3 | MIT OR Apache-2.0 | Sibling repository, path dependency; copyright notice is the upstream author's |
| `pdf_oxide` 0.3.78, `office_oxide` 0.1.17 | MIT OR Apache-2.0 | Sibling repositories, optional features |
| Demo interface (`web/`) | Proprietary, original | Written for this project; no Continual Engine or rs-pdf-core code, CSS, branding or assets |

## Third-party dependencies

| Build | Third-party crates | Licence metadata missing |
|---|---|---|
| Default (demo with `pdf`, `office`) | 484 | none |
| + `chromium` | 500 | none |
| + `engine` + `chromium` (V8) | 632 | none |
| `anthropic` 0.1.0 (`generative` only) | 215 in its tree | none; the crate itself is Apache-2.0 |

Licences are all permissive: MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0,
Unlicense, 0BSD, CC0, BSL-1.0, CDLA-Permissive-2.0, alone or in combination.

### Weak copyleft (MPL-2.0): file-level, used unmodified

| Crate | Comes from |
|---|---|
| `cssparser` 0.34 / 0.37, `cssparser-macros`, `selectors` 0.26 / 0.38, `dtoa-short` | upstream `a3s-search` (`scraper`, `dom_smoothie`) and BrowserOxide |
| `option-ext` | upstream `a3s-search` (`dirs`) |
| `cooked-waker` | `deno_core` (V8 `engine` feature only) |

MPL-2.0 obliges distributing the source of those files if modified. They are
used unmodified from crates.io, which is compatible with a proprietary
product. Record them in the product's third-party notices.

### Dual licences with a copyleft option

`r-efi` (MIT OR Apache-2.0 OR LGPL-2.1-or-later): the MIT or Apache option is
used.

### No GPL, AGPL, SSPL or unlicensed crates in any build.

### Native code

| Component | Licence | Build |
|---|---|---|
| `v8` 149.4 (V8 engine) | MIT (V8 itself BSD-3-Clause) | `engine` |
| `boring-sys2` (BoringSSL) | MIT (BoringSSL: ISC / OpenSSL-style) | `engine` |
| `ring` | Apache-2.0 AND ISC | all |
| `zstd-sys` | BSD-3-Clause AND BSD-2-Clause | all |
| Chrome / Chromium | not bundled; uses the user's installed browser | `chromium` |

## Security

- **Providers:** official APIs only; no result-page scraping, no anti-bot or
  proxy rotation; truthful User-Agent. Metered providers need
  `metered_authorized`; keyless third-party modes need `keyless_acknowledged`;
  all are off by default.
- **Keys:** never serialized, logged or returned by any API. The demo holds the
  generative key in memory only (test: keys never returned).
- **Extraction:** robots.txt always respected; private and loopback addresses
  refused unless explicitly allowed; redirects re-checked; size caps; bytes
  hash-verified on read.
- **Demo server:** binds 127.0.0.1 only. Host header must be
  `127.0.0.1:<port>` or `localhost:<port>` (421 otherwise, against DNS
  rebinding). Writes need a same-origin or absent Origin (403) and JSON
  content type (415, against cross-site form posts). Strict CSP with no
  inline script or style, `frame-ancestors 'none'`, nosniff, no-referrer,
  no-store. Raw and rendered HTML are downloaded as attachments, never
  rendered in the app origin. The interface builds the DOM with text nodes
  only (test forbids `innerHTML` and `eval`).
- **External intelligence:** local content is sent only with consent on each
  request; generated text is grounded against the passages sent, citations
  are validated against stored revisions, and drafts are marked generated.
- **Store:** ids validated against path traversal; atomic writes; active and
  saved documents are never collected.

## Open

- Confirm the licence holder name for `LICENSE-FINDRITE`.
- Add cargo-deny to CI when its installation is approved, using the policy
  above (allow the permissive list plus MPL-2.0; deny GPL, AGPL, SSPL).
