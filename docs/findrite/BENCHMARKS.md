# Benchmarks

Machine: Intel Mac (x86_64), macOS 26, Rust 1.93.1. Measured on 21 Dec 2026.
Network figures depend on the providers and the connection on that day; they
are observations, not guarantees. Rate limits are not failures of this code.

## Search providers (live, 5 queries, kinds web + academic + code + images, limit 30)

Queries: "rust ownership borrow checker", "transformer attention mechanism",
"http caching semantics", "sqlite write ahead log", "graph neural network".
Run through the demo's `/api/search`; script in the session scratchpad
(`live_bench.py`), arXiv spacing respected.

| Provider | Succeeded | Median | Max | Items | Kept after fusion |
|---|---|---|---|---|---|
| Wikipedia | 5/5 | 451 ms | 622 ms | 47 | 35 |
| arXiv | 5/5 | 609 ms | 2,726 ms (3 s spacing) | 35 | 25 |
| GitHub (no token) | 5/5 | 2,349 ms | 2,548 ms | 50 | 36 |
| Stack Exchange | 5/5 | 344 ms | 440 ms | 50 | 36 |
| Wikimedia Commons | 5/5 | 605 ms | 952 ms | 24 | 16 |

- Whole search (providers run concurrently): median 2.38 s, max 2.74 s. The
  slowest provider sets it; GitHub without a token is the slowest.
- 206 fused results → 148 kept (limit 30 per query); 148 unique URLs over the
  five queries (no URL repeated across queries).
- Relevance proxy: share of the top 10 whose title or snippet contains a query
  term: mean 0.88 (0.8, 1.0, 0.7, 0.9, 1.0). This is a proxy, not judged
  relevance.
- Repeat of the same five queries from the result cache: median 12 ms.
- Earlier run the same day: Commons failed once with
  `cirrussearch-too-busy-error`, reported as `unavailable`, other providers
  unaffected.

Not measured: OpenAlex (needs a free key), Brave, Exa, Tavily, AnySearch (keys
or consent not configured).

## Extraction

Live, one source each, demo session (fetch + read + store):

| Source | Reader | Result | Total |
|---|---|---|---|
| Rust book chapter (HTML) | static | 122 blocks | 1,061 ms |
| RFC 9110 (text, 503 KB) | text | 2,122 blocks | 1,417 ms |
| arXiv 1706.03762 (PDF, 2.2 MB, 15 pages) | pdf_oxide | 185 blocks | 1,872 ms |

Scripted page, real Chrome (`tests/chromium.rs`, 3 tests each build):
`chromium` build 6.84 s; `engine,chromium` build 2.36 s. The V8 engine level
reads the scripted page without launching Chrome.

## Sessions, evidence and store (deterministic, local server)

`cargo run --release -p findrite_research --example bench -- N`, synthetic
28 KB pages, 4 extractions at a time, `/usr/bin/time -l` for peak memory.

| | 50 pages | 200 pages |
|---|---|---|
| Extraction | 6.0 s, 8.3 pages/s | 25.3 s, 7.9 pages/s |
| Blocks | 4,300 | 17,200 |
| First passage search (index build + query) | 161 ms | 588 ms |
| 5 more passage searches | 698 ms | 2,634 ms |
| Extractive summary | 139 ms | 550 ms |
| Validate 6 citations | 1.7 ms | 1.8 ms |
| Compare 10 sources | 41 ms | 44 ms |
| GC with every snapshot protected | 33 ms | 97 ms |
| Peak resident memory | 57 MB | 148 MB |

Store: 200 × 100 KB blob writes 8.1 s (each atomic with fsync), duplicate
writes 0.2 s (deduplicated, no write), hash-verified reads 0.2 s.

Before coalescing session writes (same machine, same bench): 3.3 pages/s at
both sizes, 39 MB / 113 MB peak. The extra memory is the passage cache.

## Demo server

Resident memory: 11 MB idle; 30 MB after five live searches and a summary over
a three-source session (debug build).

## Observations

- Passage search rebuilds the BM25 index per call; per-call cost grows with
  the session (about 0.5 s per search at 17,000 blocks). A cached index per
  session revision is the next improvement if sessions get that large.
- Blob writes are fsync-bound (about 40 ms each on this disk), by design for
  crash safety.
