# Findrite crates

First-party crates that turn A3S Search into Findrite's research engine.
The upstream `a3s-search` crate at the repository root stays MIT-licensed and
is used as a library; these crates are proprietary (`LICENSE-FINDRITE`).

| Crate | Role | Platforms |
|---|---|---|
| `findrite_research_core` | Portable contracts and algorithms: URL canonicalization, query model and expansion, filters, source states, citations, BM25 passage index, extractive summaries, source comparison. No I/O. | Native and `wasm32-unknown-unknown` |
| `findrite_search` | Authorized search providers, consent and billing gates, rate gates, circuit breakers, caching, streaming, cancellation, fusion through the A3S aggregator. | Native (tokio + reqwest) |
| `findrite_web_extract` | Fetch once, dispatch by type: HTML through BrowserOxide with device-tier scheduling, PDF and Office through document adapters, bytes kept for everything else. | Native |
| `findrite_research` | Sessions, jobs, events, filesystem store, snapshots, citations, knowledge promotion. | Native |
| `findrite_research_demo` | Local demo server (127.0.0.1:3300) with the 20 modules, SSE and optional BYOK generative summaries. | Native |

## Changes to upstream

Kept minimal and upstreamable:

1. `src/retry_budget.rs`, `src/browser.rs`: `AtomicU64::try_update` (unstable
   on Rust 1.93) replaced by the equivalent stable `fetch_update`. Regression
   test: `retry_budget::tests::concurrent_acquires_never_overdraw_the_reserve`.
2. `tests/integration.rs`: live-network tests run only with
   `A3S_SEARCH_LIVE_TESTS=1`, so rate limits are not reported as failures.
3. `Cargo.toml`: workspace over `crates/*`, `rust-version = "1.93"`;
   `rust-toolchain.toml` pins 1.93.1.

## Provider policy

- Official APIs only. No consumer search-result page is scraped, nothing is
  routed through a browser to get around that, and there is no anti-bot or
  proxy-rotation logic.
- Truthful identification: `FindriteResearch/<version> (https://findrite.ai)`.
- On by default: Wikipedia, arXiv, GitHub, Stack Exchange, Wikimedia Commons
  (free, keyless or key-optional).
- Off by default: OpenAlex (free key required), Brave and Exa (your key,
  metered), Tavily and AnySearch (keyless mode sends queries to a third
  party; keyed mode is metered).
- Metered use needs `metered_authorized`; keyless third-party use needs
  `keyless_acknowledged`. Keys are never serialized or logged.

## Dependencies

Development uses sibling checkouts as path dependencies:

```
PREP-Desktop-App/
├── rs-search-browser-core/   this repository
├── browser_oxide/            feature/research-integration (16f2fc1)
├── pdf_oxide/                v0.3.78 (ad49c4c), feature `pdf`
└── office_oxide/             feature/office-demo-tabs (a212eb1), feature `office`
```

CI (`.github/workflows/findrite.yml`) checks out exactly those revisions next
to this repository. It needs a `FINDRITE_DEPS_TOKEN` secret with read access
to the three repositories. Before a release, replace the path dependencies
with Git dependencies at the same revisions.

## Demo

```sh
cargo run --release -p findrite_research_demo -- --port 3300 --data-dir ~/.findrite-research-demo
# options: --retention-days N, --max-cache-mb N; env FINDRITE_DEMO_PORT, FINDRITE_DEMO_DATA_DIR, …
```

Features: `pdf`, `office` (default), `chromium`, `engine` (V8; on macOS set
`CXXFLAGS="-isystem $(xcrun --show-sdk-path)/usr/include/c++/v1"`),
`generative` (Anthropic SDK; needs Rust 1.94.1 or later, so build it with
`cargo +1.98.1`). The generative key is held in memory only and content is
sent only after per-request consent. Ctrl-C writes all sessions before exit.

Links: `/?session=<id>&snapshot=<id>#preview` opens a document directly.

Changing provider settings rebuilds the registry with
`SearchEngine::reconfigured`, which keeps rate gates, circuit state and the
result cache.

## Benchmark

```sh
/usr/bin/time -l cargo run --release -p findrite_research --example bench -- 200
```

## Tests

```sh
cargo test --workspace --exclude a3s-search          # deterministic
cargo test -p a3s-search --no-default-features       # upstream
FINDRITE_LIVE_TESTS=1 cargo test -p findrite_search --test live -- --nocapture --test-threads=1
```
