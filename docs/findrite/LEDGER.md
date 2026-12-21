# Findrite research engine — task ledger

Status words: **verified** (tested and checked against the real thing),
**tested** (deterministic tests pass), **implemented** (code exists, not yet
tested), **blocked** (needs something unavailable), **pending** (not started).

Branches: `rs-search-browser-core` `feature/findrite-research-engine` (from
`main` e09b62b); `browser_oxide` `feature/research-integration` (from
`feature/universal-web-engine` 4cc226c). Local commits only; nothing pushed.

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
| Licence audit (direct + transitive) | pending | Phase 9 |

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

## Phases 3–9

Pending unless updated below.
