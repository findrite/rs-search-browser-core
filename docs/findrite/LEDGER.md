# Findrite research engine — task ledger

Status words: **verified** (tested and checked against the real thing),
**tested** (deterministic tests pass), **implemented** (code exists, not yet
tested), **blocked** (needs something unavailable), **pending** (not started).

Branches: `rs-search-browser-core` `feature/findrite-research-engine` (from
`main` e09b62b); `browser_oxide` `feature/research-integration` (from
`feature/universal-web-engine` 4cc226c). Both branches pushed to `origin`
on 21 Dec 2026; nothing merged.

## Phase 0 — baseline, workspace, licences

| Task | Status | Evidence |
|---|---|---|
| Upstream baseline on 1.98.1 | verified | 707 pass, 3 live-network failures (Wikipedia 429, Bing CN) |
| `try_update` → `fetch_update` | verified | builds on 1.93.1; regression test passes |
| Live upstream tests opt-in | tested | `A3S_SEARCH_LIVE_TESTS=1` |
| Workspace + MSRV 1.93 + toolchain pin | tested | `rust-toolchain.toml` 1.93.1 |
| Upstream suite on 1.93.1, no default features | verified | 711 pass, 0 fail, 2 ignored |
| Upstream default features compile on 1.93.1 | tested | `cargo check -p a3s-search --all-targets` |
| NOTICE, LICENSE-FINDRITE, crates/README | implemented | licence holder "Findrite" awaits confirmation |
| Licence audit (direct + transitive) | verified | Phase 9 below; `docs/findrite/LICENCES.md` |

## Phase 1 — providers

| Task | Status | Evidence |
|---|---|---|
| Provider contract, access/billing policy | tested | `provider.rs` |
| HTTP client: truthful UA, no redirects, size cap, typed failures | tested | adapters tests |
| Wikipedia (upstream engine, truthful UA) | verified | live |
| arXiv (3 s spacing, 24 h cache) | verified | fixture + live |
| GitHub repositories | verified | fixture + live |
| Stack Exchange (backoff honoured) | verified | fixture + live |
| Wikimedia Commons images | verified | fixture + live; live run found MediaWiki 200-errors, fixed |
| OpenAlex | tested | fixture only; **blocked** live: needs a free key (required since 13 Feb 2026) |
| Brave (BYOK, metered) | tested | fixture only; no key |
| Exa (BYOK, metered) | tested | fixture only; no key |
| Tavily / AnySearch (upstream, opt-in) | implemented | off by default; consent + metered gates tested |
| Eligibility rules (enabled, key, metered, keyless consent) | tested | registry tests |

## Phase 2 — orchestration

| Task | Status | Evidence |
|---|---|---|
| Query expansion (core) | tested | core tests |
| Concurrent provider × variant × page runs | tested | orchestrator tests |
| Streaming events (started/page/partial/finished) | tested | |
| Cancellation keeps partial results | tested | |
| Cache (TTL, capacity, filters in key) | tested | |
| A3S aggregator fusion + canonical dedup | tested | live fusion run over 3 providers |
| Post-fusion filter enforcement | tested | |
| Circuit breaker per provider (A3S) | tested | |

## Phase 3 — extraction through BrowserOxide (`findrite_web_extract`)

| Task | Status | Evidence |
|---|---|---|
| Path dependency on BrowserOxide (no duplicated browser/DOM/layout code) | tested | `crates/findrite_web_extract/Cargo.toml` |
| BrowserOxide `Pipeline::read_fetched` (one fetch per URL) | tested | browser_oxide `fe5b29b`, its own test |
| Format detection by magic bytes before declared type | tested | classify tests |
| PDF/Office/other bytes preserved (never discarded) | tested | extract tests (`raw` equals body; sha256 recorded) |
| HTML → blocks (node id + fingerprint), links, metadata, Markdown, 0.1-draft structure | tested | html + extract tests |
| PDF engine (pdf_oxide) / Office engine (office_oxide), features `pdf`, `office` | tested | 21 tests with `--features pdf,office` |
| Robots.txt always respected; private addresses refused by default | tested | extract tests |
| Cancellation, progress events | tested | extract tests |
| Explicit queueing instead of silent busy downgrade | verified | real Chrome: 2 concurrent reads, one `Queued`, no busy fallback |
| Level planning avoids needless Chromium launches | verified | with V8 engine built in, the scripted page is read at `engine`; Chromium only on explicit request (3/3 pass, engine+chromium build; 3/3 chromium-only build) |
| V8 engine level builds on macOS x64 | verified | needs `CXXFLAGS=-isystem $(xcrun --show-sdk-path)/usr/include/c++/v1` for boring-sys2 |
| Crawling (BrowserOxide crawler, page cap 200, depth ≤ 5) | tested | extract tests |
| Chromium browser reuse (pooling) | pending | BrowserOxide launches a profile per read; recommended additive change upstream in BrowserOxide |

## Phase 4 — sessions (`findrite_research`)

| Task | Status | Evidence |
|---|---|---|
| Store trait + filesystem store (atomic writes, content-addressed dedup, hash-verified reads, id validation) | tested | store unit tests |
| Retention: 7 days / 1 GiB defaults, configurable; protected snapshots never collected | tested | store gc test; session test |
| Session model, limits (sources, concurrency, variants, pages, crawl, links, retries, time, bytes) | tested | sessions tests (source cap, link cap) |
| Search → discovered sources; auto-extract first N; extract more | tested | `search_extract_cite_summarize_and_save` |
| Add URLs, discover links, crawl into sources | tested (crawl: implemented via tested extractor crawl) | sessions tests |
| Pause / resume / cancel (session and source) / retry | tested | sessions tests |
| Automatic retry of retryable failures with backoff, bounded | tested | 503 retried once then stops; 404 not retried |
| Restart recovery: in-flight → paused, session paused, resumable | tested | `work_in_flight_at_a_restart_is_paused_then_resumed` |
| Coalesced session writes (≤ 1 per 250 ms for background changes; user actions written before returning; `flush_all` at shutdown) | verified | session tests 3× stable; demo Ctrl-C then restart keeps a rename; bench 3.3 → 8.3 pages/s |
| Numbered events with replay (SSE Last-Event-ID) | tested | events unit tests + session test |
| Permissions trait (blocked domains, consent for external intelligence, knowledge switch) | tested | |

## Phase 5 — documents and citations

| Task | Status | Evidence |
|---|---|---|
| Snapshots with content-derived ids, raw/markdown/structure/rendered blobs | tested | |
| Citations of exact character ranges of stored nodes; validation refuses tampering | tested | |
| Findrite Universal Document 1.0 adapter | **blocked** | `Findrite-Blueprint.md` / `findrite.schema.json` not available; 0.1-draft kept, labelled with its schema id |

## Phase 6 — intelligence

| Task | Status | Evidence |
|---|---|---|
| Passages from extracted text only (boilerplate skipped, snippets never) | tested | |
| Extractive summary with validated citations; insufficient evidence reported | tested | |
| Source comparison | tested | |
| `IntelligenceProvider` trait; generative drafts grounded against passages sent, marked generated | tested | |
| External provider requires explicit consent per request | tested | |

## Phase 7 — knowledge

| Task | Status | Evidence |
|---|---|---|
| `KnowledgeSink` trait; local reference store (separate dir, own copies) | tested | |
| Duplicate detection by snapshot; new revision supersedes previous by canonical URL | tested | knowledge unit test (duplicate, supersedes, forged bytes, delete restores previous) | |
| Saved items survive cache collection | tested | |

## Phase 8 — platforms and CI

| Task | Status | Evidence |
|---|---|---|
| macOS x64: full stack, all features (static, engine, chromium, pdf, office) | verified | local build + every test suite |
| Release integration run (21 Dec, `--features engine,chromium`, 9 m 38 s build) | verified | live: Rust book HTML at static, arXiv PDF via pdf_oxide; engine level on example.com (7 blocks, 2.1 s) and RFC 9110 (3,997 blocks, 3.5 s); Chrome level on the Rust book (245 blocks, 4.5 s). An engine request on the Rust book failed honestly (its scripts call `fetch`, and the engine runs offline by design), and the static read was kept with both steps reported |
| macOS ARM64: full stack | tested (compile) | `cargo check --target aarch64-apple-darwin`; runtime pending on CI `macos-14` |
| Windows x64, Linux x64/ARM64: full stack | pending (CI) | local cross-checks stop at C code (`ring`, `zstd-sys` need a C cross toolchain); `.github/workflows/findrite.yml` matrix builds natively |
| Portable core on wasm32, Android, iOS, Windows, Linux, macOS ARM64 | tested (compile) | `cargo check -p findrite_research_core` on all 7 targets; wasm runtime **not** tested |
| Mobile evaluation | documented | core compiles for `aarch64-linux-android` and `aarch64-apple-ios`; the network stack needs NDK / Xcode toolchains; engine and Chromium levels do not apply on mobile (static level, PDF and Office readers only) |
| CI portable core (wasm32, Android, iOS) | verified | GitHub Actions run 50772423776: 3/3 pass |
| CI workflow | implemented | dependencies pinned to the tested revisions (BrowserOxide `16f2fc1`, pdf_oxide `ad49c4c`, office_oxide `a212eb1`), all pushed; **blocked** on the `FINDRITE_DEPS_TOKEN` secret (jobs stop at a clear check); Intel macOS runs on `macos-15-intel` (macos-13 retired); macOS 14 was cancelled before starting, which points to an organization runner limit; no live tests in CI |

## Phase 9 — demo, benchmarks, licences

| Task | Status | Evidence |
|---|---|---|
| Demo server: 127.0.0.1:3300 (configurable), real APIs, SSE with replay | verified | `tests/api.rs` full flow over HTTP; live run against Wikipedia, arXiv, GitHub, Stack Exchange, Commons |
| Request guard: Host check (421), same-origin writes (403), JSON only (415), strict CSP, no-store | tested | `tests/api.rs` |
| Original interface: vanilla JS, original CSS, no innerHTML/eval, no inline script or style | verified | test scans `app.js`/`index.html`; headless Chrome screenshots of the modules |
| 20 modules | verified | headless Chrome render: 20 nav entries; live session preview with node ids |
| Provider settings from the interface (keys write-only, consent and metered gates) | tested | keys never returned; Brave reports `needs_metered_authorization` |
| BYOK generative summaries (Anthropic SDK, `generative` feature, Rust ≥ 1.94.1) | tested (SDK mock) | 4 tests with `generative-test` on 1.98.1; **not live-verified** (no key); consent required per request; output grounded and marked generated |
| Live fixes: no-match summary reports missing terms; comparison skips common words | tested | `a_question_no_document_answers_reports_the_missing_terms` |
| Benchmarks | verified | `examples/bench.rs`; results in `docs/findrite/BENCHMARKS.md` |
| Licence audit | verified | `docs/findrite/LICENCES.md` |
| Findrite Universal Document 1.0 | **blocked** | schema files not available |
| Licence holder name | **blocked** | "Findrite" awaits confirmation |
