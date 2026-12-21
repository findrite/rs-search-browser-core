// Findrite Research demo — original interface. Every action calls the local
// backend; fetched content is only ever inserted as text, never as HTML.
"use strict";

// ---------------------------------------------------------------- helpers

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") el.className = v;
    else if (k === "text") el.textContent = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "value") el.value = v;
    else if (k === "checked") el.checked = !!v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const kid of kids.flat()) {
    if (kid === undefined || kid === null || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

const timings = [];
async function api(method, path, body) {
  const started = performance.now();
  const init = { method, headers: {} };
  if (body !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  const res = await fetch(path, init);
  timings.unshift({ method, path: path.replace(/[a-z]+_[0-9a-f]{8,}/g, ":id"), ms: Math.round(performance.now() - started), status: res.status });
  timings.length = Math.min(timings.length, 40);
  const text = await res.text();
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = text; }
  if (!res.ok) throw new Error((data && data.error) || `${res.status} ${res.statusText}`);
  return data;
}

function toast(message, error) {
  const box = document.getElementById("toast");
  const item = h("div", { class: error ? "error" : "", text: message });
  box.append(item);
  setTimeout(() => item.remove(), error ? 7000 : 3500);
}

async function attempt(fn) {
  try { return await fn(); } catch (e) { toast(e.message, true); return undefined; }
}

const fmtTime = (ms) => (ms ? new Date(ms).toLocaleString() : "");
const fmtBytes = (n) => (n > 1048576 ? (n / 1048576).toFixed(1) + " MB" : n > 1024 ? (n / 1024).toFixed(1) + " KB" : (n || 0) + " B");
const lines = (text) => text.split(/[\n,]/).map((s) => s.trim()).filter(Boolean);

function pill(state) {
  const cls = {
    ready: "good", saved: "good", partially_extracted: "warn", failed: "bad", cancelled: "bad",
    queued: "busy", fetching: "busy", extracting: "busy", indexing: "busy", paused: "warn",
    active: "good", completed: "", supported: "good", insufficient_evidence: "warn",
  }[state] || "";
  return h("span", { class: "pill " + cls, text: String(state).replace(/_/g, " ") });
}

function field(label, control) { return h("label", { class: "field" }, label, control); }
function card(title, ...kids) { return h("section", { class: "card" }, title ? h("h3", { text: title }) : null, ...kids); }
function needSession() {
  if (state.session) return null;
  return card(null, h("p", { class: "empty", text: "Create or choose a session first (top bar)." }));
}

// ---------------------------------------------------------------- state

const state = {
  sessions: [], session: null, sessionId: localStorage.getItem("findrite.session") || "",
  snapshotId: "", snapshot: null, highlight: null, quick: null, filters: {}, events: [], source: null,
  module: location.hash.slice(1) || "web-search",
};
const params = new URLSearchParams(location.search);
if (params.get("session")) state.sessionId = params.get("session");

let sse = null;
let refreshTimer = null;

function connectEvents() {
  if (sse) sse.close();
  state.events = [];
  if (!state.sessionId) return;
  sse = new EventSource(`/api/sessions/${encodeURIComponent(state.sessionId)}/events`);
  sse.onmessage = (msg) => {
    let e;
    try { e = JSON.parse(msg.data); } catch { return; }
    state.events.unshift(e);
    state.events.length = Math.min(state.events.length, 400);
    if (["source", "sources_added", "session", "job"].includes(e.type)) scheduleRefresh();
    if (e.type === "notice") toast(e.message);
    if (e.type === "crawl" && state.module === "crawl") scheduleRefresh();
  };
  sse.addEventListener("lagged", () => scheduleRefresh());
}

function scheduleRefresh() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(async () => { await loadSession(); render(); }, 250);
}

async function loadSessions() {
  const data = await api("GET", "/api/sessions");
  state.sessions = data.sessions;
  const select = document.getElementById("session-select");
  select.replaceChildren(h("option", { value: "", text: state.sessions.length ? "— choose —" : "no sessions yet" }),
    ...state.sessions.map((s) => h("option", { value: s.id, text: `${s.title} · ${s.sources} sources · ${s.status}` })));
  if (state.sessionId && !state.sessions.some((s) => s.id === state.sessionId)) state.sessionId = "";
  select.value = state.sessionId;
}

async function loadSession() {
  if (!state.sessionId) { state.session = null; updateStatus(); return; }
  try { state.session = await api("GET", `/api/sessions/${state.sessionId}`); }
  catch { state.session = null; state.sessionId = ""; }
  updateStatus();
}

function updateStatus() {
  const s = state.session;
  const el = document.getElementById("session-status");
  el.className = "pill";
  el.textContent = "";
  if (!s) return;
  const busy = s.sources.filter((x) => ["queued", "fetching", "extracting", "indexing"].includes(x.state)).length;
  el.textContent = `${s.status}${busy ? ` · ${busy} working` : ""}`;
  el.classList.add(s.status === "active" ? (busy ? "busy" : "good") : "warn");
}

async function selectSession(id) {
  state.sessionId = id;
  localStorage.setItem("findrite.session", id);
  state.snapshotId = ""; state.snapshot = null; state.highlight = null;
  await loadSession();
  connectEvents();
  await loadSessions();
  render();
}

async function ensureSession(title) {
  if (state.session) return state.session;
  const s = await api("POST", "/api/sessions", { title: title || "Research" });
  await selectSession(s.id);
  return s;
}

const readySources = () => (state.session ? state.session.sources.filter((s) => ["ready", "partially_extracted", "saved"].includes(s.state)) : []);

async function openSnapshot(snapshotId, highlight) {
  state.snapshotId = snapshotId;
  state.snapshot = await api("GET", `/api/snapshots/${snapshotId}`);
  state.highlight = highlight || null;
}

function snapshotPicker(onChange) {
  const ready = readySources();
  if (!ready.length) return h("p", { class: "empty", text: "No extracted documents yet. Extract a source in “BrowserOxide Extraction”." });
  const select = h("select", { onchange: async () => { await attempt(() => openSnapshot(select.value)); onChange(); } },
    h("option", { value: "", text: "— choose a document —" }),
    ...ready.map((s) => h("option", { value: s.snapshot_id, text: `${s.title} (${s.format || "?"})` })));
  select.value = state.snapshotId;
  return field("Document", select);
}

function sourcePicker(name) {
  const box = h("div", { class: "row" });
  for (const s of readySources()) box.append(h("label", { class: "check" }, h("input", { type: "checkbox", name, value: s.source_id }), s.title.slice(0, 60)));
  return box.childElementCount ? box : h("span", { class: "muted small-text", text: "No extracted sources yet." });
}
const checked = (root, name) => [...root.querySelectorAll(`input[name="${name}"]:checked`)].map((i) => i.value);

function renderHits(hits, opts = {}) {
  if (!hits || !hits.length) return h("p", { class: "empty", text: "No results." });
  return h("div", {}, hits.map((hit) => h("div", { class: "result" },
    h("div", { class: "row" }, h("span", { class: "pill", text: `#${hit.rank}` }), h("a", { class: "title", href: hit.url, target: "_blank", rel: "noopener noreferrer", text: hit.title || hit.url })),
    h("div", { class: "url", text: hit.url }),
    hit.snippet ? h("div", { class: "snippet", text: hit.snippet }) : null,
    h("div", { class: "badges" },
      hit.providers.map((p) => h("span", { class: "pill", text: `${p.provider} #${p.position}` })),
      hit.published ? h("span", { class: "pill", text: hit.published }) : null,
      h("span", { class: "pill", text: hit.kind }),
      opts.addable ? h("button", { class: "small", onclick: () => attempt(async () => { await ensureSession(opts.title); const r = await api("POST", `/api/sessions/${state.sessionId}/urls`, { urls: [hit.url] }); toast(r.added.length ? "Added to session" : "Already in session"); }) }, "Add to session") : null))));
}

function filtersFromState() {
  const f = state.filters;
  const out = { include_domains: f.include || [], exclude_domains: f.exclude || [], file_types: f.types || [], strict_dates: !!f.strict, safe_search: f.safe !== false };
  if (f.language) out.language = f.language;
  if (f.region) out.region = f.region;
  if (f.time === "between") out.time = { type: "between", from: f.from || null, to: f.to || null };
  else if (f.time) out.time = { type: "last", period: f.time };
  return out;
}

// ---------------------------------------------------------------- modules

const modules = [
  { id: "web-search", group: "Search", title: "Web Search", lede: "One quick search across every enabled provider. Results are fused and deduplicated; nothing is extracted until you ask.", render: renderWebSearch },
  { id: "providers", group: "Search", title: "Search Providers", lede: "Official APIs only. Paid and keyless third-party modes stay off until you turn them on. Keys are kept in memory and never shown again.", render: renderProviders },
  { id: "advanced", group: "Search", title: "Advanced Search", lede: "A session search with query expansion, paging, kinds and provider choice. Results become sources you can extract.", render: renderAdvanced },
  { id: "filters", group: "Search", title: "Search Filters", lede: "Filters are sent to providers that support them and enforced again on the fused list.", render: renderFilters },
  { id: "multi", group: "Search", title: "Multi-Provider Search", lede: "What each provider contributed to the last session search.", render: renderMulti },
  { id: "discovery", group: "Discover", title: "URL Discovery", lede: "Add addresses yourself or follow the links of an extracted document.", render: renderDiscovery },
  { id: "ranking", group: "Discover", title: "Ranking and Deduplication", lede: "Weighted reciprocal-rank fusion over canonical URLs: one row per document, with every provider position that found it.", render: renderRanking },
  { id: "crawl", group: "Discover", title: "Website Crawling", lede: "Breadth-first crawl through BrowserOxide. robots.txt is always respected; page and depth limits are enforced.", render: renderCrawl },
  { id: "extraction", group: "Extract", title: "BrowserOxide Extraction", lede: "Each source is fetched once and read at the lightest level that works. Heavy levels queue for a slot instead of silently falling back.", render: renderExtraction },
  { id: "content", group: "Extract", title: "Full Content", lede: "The extracted text and Markdown of a document. The original bytes are kept and can be downloaded.", render: renderContent },
  { id: "structure", group: "Extract", title: "Universal Structure JSON", lede: "BrowserOxide's structure document for the page, labelled with its schema version.", render: renderStructure },
  { id: "preview", group: "Extract", title: "Document Preview", lede: "Blocks in reading order with their node ids. Navigation and footers found outside the main content are dimmed.", render: renderPreview },
  { id: "citations", group: "Analyse", title: "Citation Inspector", lede: "Select text in a block to cite exactly that range, then check any citation against the stored document.", render: renderCitations },
  { id: "workspace", group: "Analyse", title: "Research Workspace", lede: "Sessions, their state and live events. Pausing interrupts work in flight; resuming picks it up again.", render: renderWorkspace },
  { id: "compare", group: "Analyse", title: "Source Comparison", lede: "What each source says about a question, what they share, and where they agree almost word for word.", render: renderCompare },
  { id: "summary", group: "Analyse", title: "Summary", lede: "Extractive summaries copy cited sentences from your documents. Generated summaries are optional, need your own key and your consent, and are always marked.", render: renderSummary },
  { id: "cache", group: "Keep", title: "Temporary Cache", lede: "Extracted documents are kept for a limited time and size. Documents of active and paused sessions are never collected.", render: renderCache },
  { id: "knowledge", group: "Keep", title: "Save to Knowledge", lede: "Saved documents are copied to permanent knowledge and survive cache collection. Saving the same revision twice is detected.", render: renderKnowledge },
  { id: "history", group: "Keep", title: "Session History", lede: "Every search, notice and source in the current session.", render: renderHistory },
  { id: "diagnostics", group: "System", title: "Performance and Diagnostics", lede: "Build, device tier, extraction slots, caches, storage and request timings.", render: renderDiagnostics },
];

function buildNav() {
  const nav = document.getElementById("nav");
  let group = "";
  modules.forEach((m, i) => {
    if (m.group !== group) { group = m.group; nav.append(h("h2", { text: group })); }
    nav.append(h("button", { type: "button", "data-id": m.id, onclick: () => { location.hash = m.id; } }, h("span", { class: "n", text: i + 1 }), m.title));
  });
}

let renderSeq = 0;
async function render() {
  const m = modules.find((x) => x.id === state.module) || modules[0];
  for (const b of document.querySelectorAll("nav button")) {
    if (b.dataset.id === m.id) b.setAttribute("aria-current", "page"); else b.removeAttribute("aria-current");
  }
  const main = document.getElementById("main");
  const active = document.activeElement;
  if (active && main.contains(active) && active.matches("input, textarea, select")) return; // don't wipe a form being typed in
  const seq = ++renderSeq;
  const body = h("div");
  try { await m.render(body); } catch (e) { body.append(card(null, h("p", { class: "notice", text: e.message }))); }
  if (seq !== renderSeq) return;
  main.replaceChildren(h("h1", { text: m.title }), h("p", { class: "lede", text: m.lede }), body);
}

// 1 ------------------------------------------------------------ Web Search
async function renderWebSearch(root) {
  const q = h("input", { type: "text", class: "grow", placeholder: "What are you researching?", value: state.quickText || "" });
  const depth = h("select", {}, ["quick", "standard", "deep"].map((d) => h("option", { value: d, text: d })));
  depth.value = state.quickDepth || "quick";
  const out = h("div");
  const run = () => attempt(async () => {
    if (!q.value.trim()) return;
    state.quickText = q.value; state.quickDepth = depth.value;
    out.replaceChildren(h("p", { class: "muted", text: "Searching…" }));
    state.quick = await api("POST", "/api/search", { text: q.value, depth: depth.value, filters: filtersFromState() });
    show();
  });
  const show = () => {
    const r = state.quick;
    if (!r) return;
    const failed = r.pages.filter((p) => p.failure);
    out.replaceChildren(
      h("p", { class: "muted small-text", text: `${r.hits.length} results from ${r.providers.filter((p) => p.items).length} providers in ${r.elapsed_ms} ms · ${r.fused_total} before filters${r.cancelled ? " · cancelled" : ""}` }),
      r.skipped.length ? h("p", { class: "notice info", text: "Not used: " + r.skipped.map((s) => `${s.provider} (${s.reason})`).join(", ") }) : null,
      failed.length ? h("p", { class: "notice", text: "Failures: " + failed.map((p) => `${p.provider}: ${p.failure.kind} — ${p.failure.message}`).join("; ") }) : null,
      r.hits.length ? h("div", { class: "row" }, h("button", { class: "ghost", onclick: () => attempt(async () => {
        await ensureSession(q.value);
        const added = await api("POST", `/api/sessions/${state.sessionId}/urls`, { urls: r.hits.map((x) => x.url) });
        toast(`${added.added.length} added to the session`);
      }) }, "Add all to session")) : null,
      renderHits(r.hits, { addable: true, title: q.value }));
  };
  q.addEventListener("keydown", (e) => e.key === "Enter" && run());
  root.append(card(null, h("div", { class: "row" }, q, field("Depth", depth), h("button", { class: "primary", onclick: run }, "Search"))), out);
  show();
}

// 2 ------------------------------------------------------------ Providers
async function renderProviders(root) {
  const { providers } = await api("GET", "/api/providers");
  const update = (id, body) => attempt(async () => { await api("PUT", `/api/providers/${id}`, body); toast("Saved"); render(); });
  const rows = providers.map((p) => {
    const key = h("input", { type: "password", placeholder: p.has_key ? "key set (hidden)" : p.access.key === "none" ? "not needed" : "API key", autocomplete: "off", disabled: p.access.key === "none" });
    return h("tr", {},
      h("td", {}, h("b", { text: p.name }), h("div", { class: "url", text: p.kinds.join(", ") }), p.notes ? h("div", { class: "muted small-text", text: p.notes }) : null),
      h("td", {}, h("label", { class: "check" }, h("input", { type: "checkbox", checked: p.enabled, onchange: (e) => update(p.id, { enabled: e.target.checked }) }), "enabled")),
      h("td", {}, pill(p.eligibility), h("div", { class: "muted small-text", text: p.eligibility_message })),
      h("td", {}, h("div", { class: "small-text", text: `key: ${p.access.key}` }), h("div", { class: "small-text", text: `billing: ${p.access.billing.replace("_", " ")}` }), h("div", { class: "muted small-text", text: `≥${p.rate.min_interval_ms} ms between requests` })),
      h("td", {}, p.access.key === "none" ? h("span", { class: "muted", text: "—" }) : h("div", { class: "row" }, key,
        h("button", { class: "small", onclick: () => key.value && update(p.id, { key: key.value }) }, "Save"),
        p.has_key ? h("button", { class: "small", onclick: () => update(p.id, { clear_key: true }) }, "Remove") : null)),
      h("td", {},
        p.access.keyless_needs_consent ? h("label", { class: "check small-text" }, h("input", { type: "checkbox", checked: p.keyless_acknowledged, onchange: (e) => update(p.id, { keyless_acknowledged: e.target.checked }) }), "I accept that keyless use sends my queries to this provider") : null,
        p.access.billing === "metered" ? h("label", { class: "check small-text" }, h("input", { type: "checkbox", checked: p.metered_authorized, onchange: (e) => update(p.id, { metered_authorized: e.target.checked }) }), "Allow requests that may use paid credits") : null),
      h("td", {}, pill(p.circuit), h("div", {}, h("a", { href: p.terms_url, target: "_blank", rel: "noopener noreferrer", class: "small-text", text: "terms" }))));
  });
  root.append(card(null, h("table", {}, h("thead", {}, h("tr", {}, ["Provider", "On", "Status", "Access", "Key", "Consent", "Health"].map((t) => h("th", { text: t })))), h("tbody", {}, rows))),
    h("p", { class: "muted small-text", text: "Keys can also be supplied as FINDRITE_<ID>_KEY environment variables when the demo starts. Consumer search-page scrapers are not available." }));
}

// 3 ------------------------------------------------------------ Advanced
async function renderAdvanced(root) {
  const { providers } = await api("GET", "/api/providers");
  const text = h("input", { type: "text", class: "grow", placeholder: "Research question", value: state.advText || "" });
  const kinds = ["web", "news", "academic", "code", "docs", "encyclopedia", "images", "videos"];
  const kindBox = h("div", { class: "row" }, kinds.map((k) => h("label", { class: "check" }, h("input", { type: "checkbox", name: "kind", value: k }), k)));
  const provBox = h("div", { class: "row" }, providers.filter((p) => p.eligibility === "ready").map((p) => h("label", { class: "check" }, h("input", { type: "checkbox", name: "prov", value: p.id }), p.name)));
  const depth = h("select", {}, ["quick", "standard", "deep"].map((d) => h("option", { value: d, text: d }))); depth.value = "standard";
  const maxPages = h("input", { type: "number", min: 1, max: 5, value: 2 });
  const perProvider = h("input", { type: "number", min: 1, max: 50, value: 10 });
  const limit = h("input", { type: "number", min: 1, max: 200, value: 40 });
  const variants = h("input", { type: "number", min: 1, max: 5, value: 3 });
  const followUps = h("textarea", { placeholder: "Optional follow-up queries, one per line" });
  const auto = h("input", { type: "number", min: 0, max: 50, value: 3 });
  const out = h("div");
  const run = () => attempt(async () => {
    if (!text.value.trim()) return;
    state.advText = text.value;
    await ensureSession(text.value);
    const query = {
      text: text.value, depth: depth.value, kinds: checked(kindBox, "kind"), providers: checked(provBox, "prov"),
      max_pages: +maxPages.value, per_provider_limit: +perProvider.value, limit: +limit.value,
      expansion: { max_variants: +variants.value, follow_ups: lines(followUps.value) }, filters: filtersFromState(),
    };
    const job = await api("POST", `/api/sessions/${state.sessionId}/search`, { query, auto_extract: +auto.value });
    out.replaceChildren(card(null, h("p", {}, "Search started (", h("span", { class: "mono", text: job.id }), "). Results appear as sources; see ", h("a", { href: "#ranking", text: "Ranking and Deduplication" }), " and ", h("a", { href: "#extraction", text: "Extraction" }), ".")));
  });
  root.append(card(null, h("div", { class: "row" }, text, h("button", { class: "primary", onclick: run }, "Search into session")),
    h("div", { class: "grid2" }, field("Depth", depth), field("Pages per provider", maxPages), field("Results per provider page", perProvider), field("Final result limit", limit), field("Query variants", variants), field("Extract the first N new results", auto))),
    card("Kinds (none = provider defaults)", kindBox), card("Providers (none = every ready provider)", provBox), card("Follow-up queries", followUps),
    h("p", { class: "muted small-text", text: "Filters from “Search Filters” are applied. Metered providers and slow-spaced providers (arXiv) receive only the original query." }), out);
}

// 4 ------------------------------------------------------------ Filters
async function renderFilters(root) {
  const f = state.filters;
  const time = h("select", {}, [["", "any time"], ["day", "last day"], ["week", "last week"], ["month", "last month"], ["year", "last year"], ["between", "between dates"]].map(([v, t]) => h("option", { value: v, text: t })));
  time.value = f.time || "";
  const from = h("input", { type: "date", value: f.from || "" }), to = h("input", { type: "date", value: f.to || "" });
  const language = h("input", { type: "text", placeholder: "en", value: f.language || "" });
  const region = h("input", { type: "text", placeholder: "us", value: f.region || "" });
  const include = h("textarea", { placeholder: "example.org", value: (f.include || []).join("\n") });
  const exclude = h("textarea", { placeholder: "example.com", value: (f.exclude || []).join("\n") });
  const types = h("input", { type: "text", placeholder: "pdf, docx", value: (f.types || []).join(", ") });
  const strict = h("input", { type: "checkbox", checked: f.strict });
  const safe = h("input", { type: "checkbox", checked: f.safe !== false });
  const save = () => {
    state.filters = { time: time.value, from: from.value, to: to.value, language: language.value.trim(), region: region.value.trim(), include: lines(include.value), exclude: lines(exclude.value), types: lines(types.value), strict: strict.checked, safe: safe.checked };
    toast("Filters will be used by the next search");
  };
  root.append(card(null, h("div", { class: "grid2" }, field("Published", time), field("From", from), field("To", to), field("Language", language), field("Region", region), field("File types", types)),
    h("div", { class: "grid2" }, field("Only these domains", include), field("Never these domains", exclude)),
    h("div", { class: "row" }, h("label", { class: "check" }, strict, "Drop results without a date when a time filter is set"), h("label", { class: "check" }, safe, "Safe search")),
    h("div", { class: "row" }, h("button", { class: "primary", onclick: save }, "Use these filters"), h("button", { class: "ghost", onclick: () => { state.filters = {}; render(); } }, "Clear"))));
  const last = state.session && state.session.queries.at(-1);
  if (last) {
    const r = last.filter_report || {};
    root.append(card(`Last session search: “${last.query.text}”`, h("table", {}, h("tbody", {},
      Object.entries(r).map(([k, v]) => h("tr", {}, h("td", { text: k.replace(/_/g, " ") }), h("td", { class: "num", text: v })))))));
  }
}

// 5 ------------------------------------------------------------ Multi-provider
async function renderMulti(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const last = state.session.queries.at(-1);
  if (!last) return root.append(card(null, h("p", { class: "empty", text: "Run a session search in “Advanced Search”." })));
  const max = Math.max(1, ...last.providers.map((p) => p.contributed));
  root.append(card(`“${last.query.text}” · ${last.hits.length} results · ${last.elapsed_ms} ms`,
    h("table", {}, h("thead", {}, h("tr", {}, ["Provider", "Requests", "Cached", "Failures", "Items", "Unique URLs", "In final list", "Time"].map((t) => h("th", { text: t })))),
      h("tbody", {}, last.providers.map((p) => h("tr", {}, h("td", { text: p.provider }), ...[p.requests, p.cached, p.failures, p.items, p.unique_urls, p.contributed].map((v) => h("td", { class: "num", text: v })), h("td", { class: "num", text: `${p.elapsed_ms} ms` })))))),
    card("Contribution to the final list", h("div", { class: "bar-chart" }, last.providers.map((p) => h("div", { class: "b" }, h("span", { text: p.provider }), h("i", { style: `width:${(100 * p.contributed) / max}%` }), h("span", { class: "num", text: p.contributed }))))),
    card("Query variants", h("ul", {}, last.variants.map((v) => h("li", {}, h("b", { text: v.text }), " ", h("span", { class: "muted small-text", text: v.reason }))))),
    last.skipped.length ? card("Providers not used", h("ul", {}, last.skipped.map((s) => h("li", { text: `${s.provider}: ${s.reason}` })))) : null);
}

// 6 ------------------------------------------------------------ Discovery
async function renderDiscovery(root) {
  const urls = h("textarea", { placeholder: "https://example.org/article\nhttps://example.org/report.pdf" });
  root.append(card("Add addresses", urls, h("div", { class: "row" }, h("button", { class: "primary", onclick: () => attempt(async () => {
    await ensureSession("Research");
    const r = await api("POST", `/api/sessions/${state.sessionId}/urls`, { urls: lines(urls.value) });
    toast(`${r.added.length} added`); urls.value = ""; await loadSession(); render();
  }) }, "Add to session"))));
  const missing = needSession(); if (missing) return root.append(missing);
  const sameSite = h("input", { type: "checkbox", checked: true });
  root.append(card("Follow links from an extracted document", h("label", { class: "check" }, sameSite, "Same site only"),
    h("table", {}, h("tbody", {}, readySources().map((s) => h("tr", {}, h("td", {}, h("b", { text: s.title }), h("div", { class: "url", text: s.url })),
      h("td", {}, h("button", { class: "small", onclick: () => attempt(async () => {
        const r = await api("POST", `/api/sessions/${state.sessionId}/sources/${s.source_id}/links`, { same_site_only: sameSite.checked });
        toast(`${r.added.length} links added as sources`); await loadSession(); render();
      }) }, "Discover links"))))))));
  const origins = {};
  for (const s of state.session.sources) origins[s.origin.type] = (origins[s.origin.type] || 0) + 1;
  root.append(card("Where sources came from", h("div", { class: "row" }, Object.entries(origins).map(([k, v]) => h("span", { class: "stat" }, h("b", { text: v }), h("span", { text: k }))))));
}

// 7 ------------------------------------------------------------ Ranking
async function renderRanking(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const last = state.session.queries.at(-1);
  if (!last) return root.append(card(null, h("p", { class: "empty", text: "Run a session search first." })));
  const raw = last.providers.reduce((a, p) => a + p.items, 0);
  root.append(card(null, h("div", { class: "row" },
    h("span", { class: "stat" }, h("b", { text: raw }), h("span", { text: "provider items" })),
    h("span", { class: "stat" }, h("b", { text: last.fused_total }), h("span", { text: "after fusion and dedup" })),
    h("span", { class: "stat" }, h("b", { text: last.hits.length }), h("span", { text: "after filters and limit" })),
    h("span", { class: "stat" }, h("b", { text: last.hits.filter((x) => x.providers.length > 1).length }), h("span", { text: "found by several" })))),
    card(null, h("table", {}, h("thead", {}, h("tr", {}, ["Rank", "Score", "Document", "Found by"].map((t) => h("th", { text: t })))),
      h("tbody", {}, last.hits.map((x) => h("tr", {}, h("td", { class: "num", text: x.rank }), h("td", { class: "num", text: x.score.toFixed(4) }),
        h("td", {}, h("b", { text: x.title }), h("div", { class: "url", text: x.url }), x.original_url !== x.url ? h("div", { class: "url", text: `original: ${x.original_url}` }) : null),
        h("td", {}, h("div", { class: "badges" }, x.providers.map((p) => h("span", { class: "pill", text: `${p.provider} #${p.position} · ${p.variant}` }))))))))));
}

// 8 ------------------------------------------------------------ Crawl
async function renderCrawl(root) {
  const seed = h("input", { type: "url", class: "grow", placeholder: "https://docs.example.org/" });
  const pages = h("input", { type: "number", min: 1, max: 200, value: 10 });
  const depth = h("input", { type: "number", min: 0, max: 5, value: 2 });
  const scope = h("select", {}, ["same_host", "same_origin", "path_prefix"].map((s) => h("option", { value: s, text: s.replace("_", " ") })));
  const pagination = h("input", { type: "checkbox" });
  const include = h("input", { type: "text", placeholder: "/guide/" }), exclude = h("input", { type: "text", placeholder: "/archive/" });
  const budget = h("input", { type: "number", min: 5, max: 600, value: 120 });
  root.append(card(null, h("div", { class: "row" }, seed, h("button", { class: "primary", onclick: () => attempt(async () => {
    await ensureSession("Crawl " + seed.value);
    const job = await api("POST", `/api/sessions/${state.sessionId}/crawl`, { seed: seed.value, max_pages: +pages.value, max_depth: +depth.value, scope: scope.value, pagination_only: pagination.checked, include: lines(include.value), exclude: lines(exclude.value), time_budget_secs: +budget.value });
    toast("Crawl started: " + job.id);
  }) }, "Crawl")), h("div", { class: "grid2" }, field("Max pages (session limit applies)", pages), field("Max depth", depth), field("Scope", scope), field("Include URLs containing", include), field("Exclude URLs containing", exclude), field("Time budget (s)", budget)),
    h("label", { class: "check" }, pagination, "Follow pagination links only")));
  const crawled = state.events.filter((e) => e.type === "crawl");
  const jobs = state.session ? (await api("GET", `/api/sessions/${state.sessionId}/jobs`)).jobs.filter((j) => j.kind === "crawl") : [];
  root.append(card("Crawl jobs", jobs.length ? h("ul", {}, jobs.map((j) => h("li", {}, pill(j.status), " ", h("span", { class: "mono", text: j.id }), " ", j.detail || "", j.status === "running" ? h("button", { class: "small", onclick: () => attempt(() => api("POST", `/api/jobs/${j.id}/cancel`, {})) }, "Cancel") : null))) : h("p", { class: "empty", text: "No crawls in this session." })),
    card("Pages seen (live)", crawled.length ? h("table", {}, h("thead", {}, h("tr", {}, ["Depth", "Outcome", "Page", "Links"].map((t) => h("th", { text: t })))),
      h("tbody", {}, crawled.map((e) => h("tr", {}, h("td", { class: "num", text: e.page.depth }), h("td", {}, pill(e.page.outcome)), h("td", {}, h("div", { text: e.page.title || "" }), h("div", { class: "url", text: e.page.url }), e.page.detail ? h("div", { class: "muted small-text", text: e.page.detail }) : null), h("td", { class: "num", text: e.page.links_found }))))) : h("p", { class: "empty", text: "Crawl events appear here as pages are read." })));
}

// 9 ------------------------------------------------------------ Extraction
async function renderExtraction(root) {
  const d = await api("GET", "/api/diagnostics");
  root.append(card("This device", h("div", { class: "row" },
    h("span", { class: "stat" }, h("b", { text: d.extraction.device_tier }), h("span", { text: "device tier" })),
    h("span", { class: "stat" }, h("b", { text: d.extraction.levels.join(" · ") }), h("span", { text: "levels in this build" })),
    h("span", { class: "stat" }, h("b", { text: effectiveMax(d.extraction) }), h("span", { text: `automatic maximum (tier allows ${d.extraction.auto_max_level.toLowerCase()})` })),
    h("span", { class: "stat" }, h("b", { text: `${d.extraction.scheduler.engine_in_use}/${d.extraction.scheduler.engine_slots} · ${d.extraction.scheduler.chromium_in_use}/${d.extraction.scheduler.chromium_slots}` }), h("span", { text: "engine · browser slots in use" })),
    h("span", { class: "stat" }, h("b", { text: d.extraction.engines.join(", ") }), h("span", { text: "document readers" })))));
  const missing = needSession(); if (missing) return root.append(missing);
  const s = state.session;
  const level = h("select", {}, ["auto", "static", "engine", "chromium"].map((l) => h("option", { value: l, text: l })));
  const more = h("input", { type: "number", min: 1, max: 100, value: 5 });
  const table = h("tbody", {}, s.sources.map((x) => h("tr", {},
    h("td", {}, h("input", { type: "checkbox", name: "src", value: x.source_id })),
    h("td", {}, h("b", { text: x.title }), h("div", { class: "url", text: x.url }), x.error ? h("div", { class: "notice", text: `${x.error.code}: ${x.error.message}` }) : null),
    h("td", {}, pill(x.state)), h("td", { text: x.level || "" }), h("td", { text: x.format || "" }), h("td", { class: "num", text: x.attempts }), h("td", { class: "num", text: x.bytes ? fmtBytes(x.bytes) : "" }),
    h("td", {}, x.snapshot_id ? h("button", { class: "small", onclick: () => attempt(async () => { await openSnapshot(x.snapshot_id); location.hash = "preview"; }) }, "Open") : null,
      ["failed", "cancelled", "ready", "partially_extracted"].includes(x.state) ? h("button", { class: "small", onclick: () => attempt(() => api("POST", `/api/sessions/${s.id}/sources/${x.source_id}/retry`, { level: level.value })) }, x.state === "failed" || x.state === "cancelled" ? "Retry" : "Re-read") : null,
      ["queued", "fetching", "extracting", "discovered", "paused"].includes(x.state) ? h("button", { class: "small", onclick: () => attempt(() => api("POST", `/api/sessions/${s.id}/sources/${x.source_id}/cancel`, {})) }, "Cancel") : null))));
  const wrap = h("div");
  wrap.append(card(null, h("div", { class: "row" },
    h("button", { class: "primary", onclick: () => attempt(async () => { const ids = checked(wrap, "src"); if (!ids.length) return toast("Select sources first"); const r = await api("POST", `/api/sessions/${s.id}/extract`, { source_ids: ids, level: level.value }); toast(`${r.queued.length} queued`); }) }, "Extract selected"),
    field("Level", level),
    h("button", { class: "ghost", onclick: () => attempt(async () => { const r = await api("POST", `/api/sessions/${s.id}/extract-more`, { count: +more.value }); toast(`${r.queued.length} queued`); }) }, "Extract next"), more,
    h("span", { class: "muted small-text", text: `limit: ${s.limits.max_concurrent_extractions} at a time, ${s.limits.max_retries} automatic retries` })),
    h("table", {}, h("thead", {}, h("tr", {}, ["", "Source", "State", "Level", "Format", "Tries", "Size", ""].map((t) => h("th", { text: t })))), table)));
  root.append(wrap);
}

// The highest level that automatic planning can use in this build.
function effectiveMax(x) {
  const order = ["static", "engine", "chromium", "vision"];
  const allowed = order.indexOf(x.auto_max_level.toLowerCase());
  const usable = x.levels.filter((l) => order.indexOf(l) <= allowed);
  return usable.length ? usable[usable.length - 1] : "static";
}

// 10 ----------------------------------------------------------- Content
async function renderContent(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const view = h("div");
  const draw = async () => {
    view.replaceChildren();
    const snap = state.snapshot;
    if (!snap) return;
    const md = snap.markdown_blob ? await api("GET", `/api/snapshots/${snap.id}/markdown`).catch(() => null) : null;
    view.append(card(`${snap.metadata.title || snap.url}`,
      h("div", { class: "row small-text" }, pill(snap.report.completeness.status), h("span", { class: "muted", text: `${snap.blocks.length} blocks · ${fmtBytes(snap.fetch.bytes)} · sha256 ${snap.fetch.sha256.slice(0, 12)}…` }),
        h("a", { href: `/api/snapshots/${snap.id}/raw`, download: "", text: "Download original bytes" })),
      md ? card("Markdown", h("pre", { class: "text", text: typeof md === "string" ? md : JSON.stringify(md) })) : null,
      card("Plain text", h("pre", { class: "text", text: snap.blocks.map((b) => b.text).join("\n\n") }))));
  };
  root.append(card(null, snapshotPicker(() => draw())), view);
  await draw();
}

// 11 ----------------------------------------------------------- Structure
async function renderStructure(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const view = h("div");
  const draw = async () => {
    view.replaceChildren();
    const snap = state.snapshot;
    if (!snap) return;
    view.append(h("p", { class: "notice info", text: `Schema: ${snap.structure_schema || "none for this format"}. Findrite Universal Document 1.0 output is not produced yet: the 1.0 schema files were not available, so the versioned adapter is not finalised.` }));
    if (snap.structure_blob) {
      const json = await api("GET", `/api/snapshots/${snap.id}/structure`);
      view.append(card("Structure document", h("pre", { class: "json", text: JSON.stringify(json, null, 2) })));
    }
    view.append(card("Findrite blocks (engine-neutral)", h("pre", { class: "json", text: JSON.stringify(snap.blocks.slice(0, 50), null, 2) + (snap.blocks.length > 50 ? `\n… ${snap.blocks.length - 50} more` : "") })));
  };
  root.append(card(null, snapshotPicker(() => draw())), view);
  await draw();
}

// 12 ----------------------------------------------------------- Preview
function blockList(snap, opts = {}) {
  const hl = state.highlight;
  return h("div", { class: "blocks" }, snap.blocks.map((b) => {
    const chars = Array.from(b.text);
    let body = [b.text];
    if (hl && hl.node_id === b.node_id) {
      const [s, e] = [hl.start, hl.end];
      body = [chars.slice(0, s).join(""), h("mark", { text: chars.slice(s, e).join("") }), chars.slice(e).join("")];
    }
    const el = h("div", { class: `block ${b.boilerplate ? "boiler" : ""} ${/^h[1-6]$|heading/.test(b.kind) ? "heading" : ""} ${hl && hl.node_id === b.node_id ? "target" : ""}`, "data-node": b.node_id, onclick: opts.onpick ? () => opts.onpick(b, el) : undefined },
      h("div", { class: "meta", text: `${b.node_id} · ${b.kind}${b.page ? ` · page ${b.page}` : ""}${b.heading ? ` · under “${b.heading}”` : ""}` }),
      h("div", { class: "text" }, body));
    return el;
  }));
}

async function renderPreview(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const view = h("div");
  const draw = () => {
    view.replaceChildren();
    const snap = state.snapshot;
    if (!snap) return;
    const m = snap.metadata, r = snap.report;
    view.append(card(m.title || snap.url,
      h("div", { class: "url", text: snap.url }),
      h("div", { class: "badges" }, pill(r.completeness.status), h("span", { class: "pill", text: `read at ${r.level || r.engine}` }), r.planned_level ? h("span", { class: "pill", text: `planned ${r.planned_level}` }) : null,
        m.language ? h("span", { class: "pill", text: m.language }) : null, m.author ? h("span", { class: "pill", text: m.author }) : null, m.published ? h("span", { class: "pill", text: m.published }) : null, m.pages ? h("span", { class: "pill", text: `${m.pages} pages` }) : null),
      r.completeness.reasons ? h("p", { class: "notice", text: r.completeness.reasons.join("; ") }) : null,
      r.completeness.reason ? h("p", { class: "notice", text: r.completeness.reason }) : null,
      r.warnings.length ? h("details", {}, h("summary", { class: "small-text", text: `${r.warnings.length} notes from the reader` }), h("ul", { class: "small-text" }, r.warnings.map((w) => h("li", { text: w })))) : null),
      card(null, blockList(snap)));
    const target = view.querySelector(".block.target");
    if (target) setTimeout(() => target.scrollIntoView({ block: "center" }), 50);
  };
  root.append(card(null, snapshotPicker(() => { state.highlight = null; draw(); })), view);
  draw();
}

// 13 ----------------------------------------------------------- Citations
async function renderCitations(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const result = h("div");
  const view = h("div");
  const showCitation = (c) => {
    result.replaceChildren(card("Citation", h("blockquote", { text: `“${c.quote}”` }), h("pre", { class: "json", text: JSON.stringify(c, null, 2) }),
      h("div", { class: "row" }, h("button", { class: "ghost", onclick: () => attempt(async () => { const v = await api("POST", "/api/citations/validate", c); toast(v.valid ? "Valid: matches the stored document" : `Invalid: ${v.reason}`, !v.valid); }) }, "Validate"),
        h("button", { class: "ghost", onclick: () => attempt(async () => { await openSnapshot(c.snapshot_id, { node_id: c.node_id, start: c.start, end: c.end }); location.hash = "preview"; }) }, "Show in preview"))));
  };
  const draw = () => {
    view.replaceChildren();
    if (!state.snapshot) return;
    view.append(card("Select text inside one block, or click a block to cite all of it", blockList(state.snapshot, {
      onpick: (b, el) => attempt(async () => {
        const sel = window.getSelection();
        const textEl = el.querySelector(".text");
        let start = 0, end = Array.from(b.text).length;
        if (sel && !sel.isCollapsed && textEl.contains(sel.anchorNode) && textEl.contains(sel.focusNode)) {
          const range = sel.getRangeAt(0);
          const pre = document.createRange();
          pre.selectNodeContents(textEl); pre.setEnd(range.startContainer, range.startOffset);
          start = Array.from(pre.toString()).length;
          end = start + Array.from(range.toString()).length;
        }
        const c = await api("POST", "/api/cite", { snapshot_id: state.snapshot.id, node_id: b.node_id, start, end });
        showCitation(c);
      }),
    })));
  };
  const paste = h("textarea", { placeholder: "Paste a citation JSON to check it" });
  root.append(card(null, snapshotPicker(draw)), result,
    card("Check a citation", paste, h("button", { class: "ghost", onclick: () => attempt(async () => { const v = await api("POST", "/api/citations/validate", JSON.parse(paste.value)); toast(v.valid ? "Valid: matches the stored document" : `Invalid: ${v.reason}`, !v.valid); }) }, "Validate")), view);
  draw();
}

// Citation offsets count Unicode scalar values, as Array.from does.
async function jumpToCitation(c) {
  await openSnapshot(c.snapshot_id);
  state.highlight = { node_id: c.node_id, start: c.start, end: c.end };
  location.hash = "preview";
  render();
}

// 14 ----------------------------------------------------------- Workspace
async function renderWorkspace(root) {
  const title = h("input", { type: "text", placeholder: "Session title" });
  root.append(card("New session", h("div", { class: "row" }, title, h("button", { class: "primary", onclick: () => attempt(async () => { const s = await api("POST", "/api/sessions", { title: title.value }); await selectSession(s.id); }) }, "Create"))));
  root.append(card("Sessions", state.sessions.length ? h("table", {}, h("thead", {}, h("tr", {}, ["Title", "Status", "Sources", "Ready", "Failed", "Saved", "Updated", ""].map((t) => h("th", { text: t })))),
    h("tbody", {}, state.sessions.map((s) => h("tr", { class: s.id === state.sessionId ? "selected" : "" }, h("td", { text: s.title }), h("td", {}, pill(s.status)),
      ...[s.sources, s.ready, s.failed, s.saved].map((v) => h("td", { class: "num", text: v })), h("td", { class: "small-text", text: fmtTime(s.updated_ms) }),
      h("td", {}, h("button", { class: "small", onclick: () => selectSession(s.id) }, "Open"),
        h("button", { class: "small", onclick: () => attempt(async () => { const t = prompt("New title", s.title); if (t) { await api("PATCH", `/api/sessions/${s.id}`, { title: t }); await loadSessions(); render(); } }) }, "Rename"),
        h("button", { class: "small", onclick: () => attempt(async () => { if (!confirm(`Delete “${s.title}”? Saved knowledge is kept.`)) return; await api("DELETE", `/api/sessions/${s.id}`); if (s.id === state.sessionId) await selectSession(""); else { await loadSessions(); render(); } }) }, "Delete")))))) : h("p", { class: "empty", text: "No sessions yet." })));
  const s = state.session;
  if (!s) return;
  const act = (a) => attempt(async () => { await api("POST", `/api/sessions/${s.id}/control/${a}`, {}); await loadSession(); render(); });
  const jobs = (await api("GET", `/api/sessions/${s.id}/jobs`)).jobs;
  root.append(card(`Current: ${s.title}`, h("div", { class: "row" }, pill(s.status),
      h("button", { class: "ghost", disabled: s.status !== "active", onclick: () => act("pause") }, "Pause"),
      h("button", { class: "ghost", disabled: s.status !== "paused", onclick: () => act("resume") }, "Resume"),
      h("button", { class: "ghost", disabled: !["active", "paused"].includes(s.status), onclick: () => act("complete") }, "Complete"),
      h("button", { class: "danger", disabled: s.status === "cancelled", onclick: () => act("cancel") }, "Cancel"),
      h("button", { class: "ghost", disabled: !["completed", "cancelled"].includes(s.status), onclick: () => act("reopen") }, "Reopen")),
    h("p", { class: "muted small-text", text: `Limits: ${s.limits.max_sources} sources · ${s.limits.max_concurrent_extractions} concurrent · ${s.limits.max_crawl_pages} crawl pages · ${fmtBytes(s.limits.max_total_bytes)} download budget (${fmtBytes(s.bytes_downloaded)} used)` }),
    s.notices.map((n) => h("p", { class: "notice", text: n }))),
    card("Jobs", jobs.length ? h("ul", {}, jobs.map((j) => h("li", {}, pill(j.status), ` ${j.kind} · ${fmtTime(j.started_ms)} `, j.detail ? h("span", { class: "muted", text: j.detail }) : null, j.status === "running" ? h("button", { class: "small", onclick: () => attempt(() => api("POST", `/api/jobs/${j.id}/cancel`, {})) }, "Cancel") : null))) : h("p", { class: "empty", text: "No jobs yet." })),
    card("Live events", h("div", { class: "log" }, state.events.slice(0, 150).map((e) => h("div", { text: `#${e.seq} ${new Date(e.at_ms).toLocaleTimeString()} ${e.type}${e.state ? " → " + e.state : ""}${e.url ? " " + e.url : ""}${e.event ? " " + e.event.type : ""}${e.progress ? " " + e.progress.type : ""}${e.detail ? " — " + e.detail : ""}` })))));
}

// 15 ----------------------------------------------------------- Compare
async function renderCompare(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const q = h("input", { type: "text", class: "grow", placeholder: "Question to compare sources on", value: state.compareText || "" });
  const picker = sourcePicker("cmp");
  const out = h("div");
  const run = () => attempt(async () => {
    state.compareText = q.value;
    const c = await api("POST", `/api/sessions/${state.sessionId}/compare`, { query: q.value, sources: checked(root, "cmp") });
    out.replaceChildren(
      card("Across sources", h("p", {}, h("b", { text: "Shared terms: " }), c.shared_terms.join(", ") || "none"), c.unanswered_terms.length ? h("p", { class: "notice", text: "No source mentions: " + c.unanswered_terms.join(", ") }) : null),
      c.corroborations.length ? card("Near-identical statements in different sources", c.corroborations.map((x) => h("div", { class: "result" }, h("span", { class: "pill", text: `similarity ${x.similarity.toFixed(2)}` }),
        h("p", {}, `“${x.a.quote}” `, h("button", { class: "cite", onclick: () => jumpToCitation(x.a) }, "A")), h("p", {}, `“${x.b.quote}” `, h("button", { class: "cite", onclick: () => jumpToCitation(x.b) }, "B"))))) : null,
      ...c.sources.map((s) => card(s.title, h("div", { class: "url", text: s.url }), s.distinct_terms.length ? h("p", { class: "small-text" }, h("b", { text: "Only here: " }), s.distinct_terms.join(", ")) : null,
        s.top_passages.map((p) => h("div", { class: "result" }, h("div", { class: "snippet", text: p.passage.text }), h("div", { class: "badges" }, h("span", { class: "pill", text: `score ${p.score.toFixed(2)}` }), p.matched_terms.map((t) => h("span", { class: "pill", text: t }))))))));
  });
  root.append(card(null, h("div", { class: "row" }, q, h("button", { class: "primary", onclick: run }, "Compare")), h("p", { class: "muted small-text", text: "Sources (none = all extracted):" }), picker), out);
}

// 16 ----------------------------------------------------------- Summary
async function renderSummary(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const intel = await api("GET", "/api/intelligence");
  const gen = intel.providers.find((p) => p.id === "generative");
  const q = h("input", { type: "text", class: "grow", placeholder: "Question (optional)", value: state.summaryText || "" });
  const provider = h("select", {}, h("option", { value: "extractive", text: "Extractive (local, deterministic)" }), gen.configured ? h("option", { value: "generative", text: `Generated by ${gen.model} (your key)` }) : null);
  const consent = h("input", { type: "checkbox" });
  const maxS = h("input", { type: "number", min: 1, max: 20, value: 6 });
  const picker = sourcePicker("sum");
  const out = h("div");
  const run = () => attempt(async () => {
    state.summaryText = q.value;
    if (provider.value === "generative" && !consent.checked) return toast("Tick the consent box to send passages to the external provider", true);
    out.replaceChildren(h("p", { class: "muted", text: "Summarizing…" }));
    const s = await api("POST", `/api/sessions/${state.sessionId}/summary`, { query: q.value, sources: checked(root, "sum"), provider: provider.value, consent: consent.checked, options: { max_sentences: +maxS.value, max_per_source: 3, min_term_coverage: 0.5, redundancy_threshold: 0.6, candidate_passages: 40 } });
    out.replaceChildren(card(s.kind === "generative" ? "Generated summary — written by a model from the cited passages" : "Extractive summary — every sentence is copied from a document",
      h("div", { class: "badges" }, pill(s.status), h("span", { class: "pill", text: s.method }), h("span", { class: "pill", text: `${s.sources.length} sources` })),
      s.status === "insufficient_evidence" ? h("p", { class: "notice", text: `Insufficient evidence: ${s.reason}${s.missing_terms && s.missing_terms.length ? ` (missing: ${s.missing_terms.join(", ")})` : ""}` }) : null,
      h("div", { class: "summary" }, s.paragraphs.map((p) => h("p", { class: p.generated ? "generated" : "" }, p.text, p.citations.map((c, i) => h("button", { class: "cite", title: c.url, onclick: () => jumpToCitation(c) }, String(i + 1))),
        p.problems && p.problems.length ? h("span", { class: "pill bad", text: p.problems.join("; ") }) : null))),
      s.warnings.length ? h("ul", { class: "small-text" }, s.warnings.map((w) => h("li", { text: w }))) : null));
  });
  root.append(card(null, h("div", { class: "row" }, q, field("Provider", provider), field("Max sentences", maxS), h("button", { class: "primary", onclick: run }, "Summarize")),
    gen.configured ? h("label", { class: "check small-text" }, consent, "For this request, I agree to send the selected passages of my documents to Anthropic.") : null,
    h("p", { class: "muted small-text", text: "Sources (none = all extracted):" }), picker), out);
  const key = h("input", { type: "password", placeholder: "Your Anthropic API key", autocomplete: "off" });
  const model = h("input", { type: "text", placeholder: gen.default_model, value: gen.model || "" });
  root.append(card("Optional: generated summaries with your own key", h("p", { class: "muted small-text", text: gen.note }),
    gen.built ? h("div", { class: "row" }, key, model, h("button", { class: "ghost", onclick: () => attempt(async () => { await api("PUT", "/api/intelligence/generative", { key: key.value, model: model.value }); toast("Configured"); render(); }) }, "Use key"),
      gen.configured ? h("button", { class: "small", onclick: () => attempt(async () => { await api("PUT", "/api/intelligence/generative", { clear: true }); render(); }) }, "Forget key") : null) : null));
}

// 17 ----------------------------------------------------------- Cache
async function renderCache(root) {
  const c = await api("GET", "/api/cache");
  const u = c.usage;
  const out = h("div");
  root.append(card(null, h("div", { class: "row" },
    h("span", { class: "stat" }, h("b", { text: fmtBytes(u.total_bytes) }), h("span", { text: `of ${fmtBytes(c.retention.max_bytes)}` })),
    h("span", { class: "stat" }, h("b", { text: u.snapshots }), h("span", { text: "documents" })),
    h("span", { class: "stat" }, h("b", { text: u.blobs }), h("span", { text: `content files (${fmtBytes(u.blob_bytes)})` })),
    h("span", { class: "stat" }, h("b", { text: u.sessions }), h("span", { text: "sessions" })),
    h("span", { class: "stat" }, h("b", { text: Math.round(c.retention.max_age_secs / 86400) + " days" }), h("span", { text: "retention" }))),
    h("p", { class: "muted small-text", text: "Identical content is stored once. Expired and over-quota documents are removed oldest first, except those of active or paused sessions." }),
    h("button", { class: "ghost", onclick: () => attempt(async () => { const r = await api("POST", "/api/cache/collect", {}); out.replaceChildren(card("Collection report", h("pre", { class: "json", text: JSON.stringify(r, null, 2) }))); }) }, "Collect now")), out);
}

// 18 ----------------------------------------------------------- Knowledge
async function renderKnowledge(root) {
  if (state.session) {
    const picker = sourcePicker("kn");
    const tags = h("input", { type: "text", placeholder: "tags, comma separated" });
    const note = h("input", { type: "text", class: "grow", placeholder: "note (optional)" });
    const out = h("div");
    const save = (all) => attempt(async () => {
      const r = await api("POST", `/api/sessions/${state.sessionId}/save`, { source_ids: all ? [] : checked(root, "kn"), tags: lines(tags.value), note: note.value || null });
      out.replaceChildren(h("ul", { class: "small-text" }, r.results.map((x) => h("li", { text: `${x.source_id}: ${x.error || x.outcome.result}${x.outcome && x.outcome.supersedes ? " (new revision)" : ""}` }))));
      await loadSession(); render();
    });
    root.append(card(`Save from “${state.session.title}”`, picker, h("div", { class: "row" }, tags, note), h("div", { class: "row" }, h("button", { class: "primary", onclick: () => save(false) }, "Save selected"), h("button", { class: "ghost", onclick: () => save(true) }, "Save all extracted")), out));
  }
  const k = await api("GET", "/api/knowledge");
  const view = h("div");
  root.append(card(`Knowledge (${k.sink})`, k.items.length ? h("table", {}, h("thead", {}, h("tr", {}, ["Title", "Format", "Blocks", "Saved", ""].map((t) => h("th", { text: t })))),
    h("tbody", {}, k.items.map((i) => h("tr", {}, h("td", {}, h("b", { text: i.title }), h("div", { class: "url", text: i.url }), i.supersedes ? h("span", { class: "pill", text: "newer revision" }) : null), h("td", { text: i.format }), h("td", { class: "num", text: i.blocks }), h("td", { class: "small-text", text: fmtTime(i.saved_ms) }),
      h("td", {}, h("button", { class: "small", onclick: () => attempt(async () => { const item = await api("GET", `/api/knowledge/${i.id}`); view.replaceChildren(card(item.title, h("pre", { class: "text", text: item.snapshot.blocks.map((b) => b.text).join("\n\n") }))); }) }, "View"),
        h("button", { class: "small", onclick: () => attempt(async () => { if (!confirm("Delete this knowledge item?")) return; await api("DELETE", `/api/knowledge/${i.id}`); render(); }) }, "Delete")))))) : h("p", { class: "empty", text: "Nothing saved yet." })), view);
}

// 19 ----------------------------------------------------------- History
async function renderHistory(root) {
  const missing = needSession(); if (missing) return root.append(missing);
  const s = state.session;
  root.append(card("Searches", s.queries.length ? h("table", {}, h("thead", {}, h("tr", {}, ["When", "Query", "Results", "Variants", "Time", ""].map((t) => h("th", { text: t })))),
    h("tbody", {}, [...s.queries].reverse().map((q) => h("tr", {}, h("td", { class: "small-text", text: fmtTime(q.at_ms) }), h("td", {}, h("b", { text: q.query.text }), q.not_added ? h("div", { class: "muted small-text", text: `${q.not_added} not added (session full)` }) : null, q.cancelled ? pill("cancelled") : null),
      h("td", { class: "num", text: q.hits.length }), h("td", { class: "small-text", text: q.variants.map((v) => v.text).join(" | ") }), h("td", { class: "num", text: `${q.elapsed_ms} ms` }),
      h("td", {}, h("button", { class: "small", onclick: () => attempt(async () => { await api("POST", `/api/sessions/${s.id}/search`, { query: q.query, auto_extract: 0 }); toast("Search started again"); }) }, "Run again")))))) : h("p", { class: "empty", text: "No searches in this session." })),
    s.notices.length ? card("Notices", s.notices.map((n) => h("p", { class: "notice", text: n }))) : null,
    card("Sources in order added", h("table", {}, h("tbody", {}, [...s.sources].sort((a, b) => a.added_ms - b.added_ms).map((x) => h("tr", {}, h("td", { class: "small-text", text: fmtTime(x.added_ms) }), h("td", {}, pill(x.state)), h("td", {}, h("div", { text: x.title }), h("div", { class: "url", text: x.url })), h("td", { class: "small-text", text: x.origin.type + (x.origin.providers ? ` (${x.origin.providers.join(", ")})` : "") })))))));
}

// 20 ----------------------------------------------------------- Diagnostics
async function renderDiagnostics(root) {
  const d = await api("GET", "/api/diagnostics");
  root.append(card("Build and platform", h("div", { class: "row" },
    h("span", { class: "stat" }, h("b", { text: d.version }), h("span", { text: "version" })),
    h("span", { class: "stat" }, h("b", { text: `${d.platform.os}/${d.platform.arch}` }), h("span", { text: "platform" })),
    h("span", { class: "stat" }, h("b", { text: Object.entries(d.build).filter(([, v]) => v).map(([k]) => k).join(", ") || "base" }), h("span", { text: "features" })),
    h("span", { class: "stat" }, h("b", { text: `${d.uptime_secs} s` }), h("span", { text: "uptime" })))),
    card("Extraction", h("pre", { class: "json", text: JSON.stringify(d.extraction, null, 2) })),
    card("Search cache", h("pre", { class: "json", text: JSON.stringify(d.search_cache, null, 2) })),
    card("Storage", h("pre", { class: "json", text: JSON.stringify({ store: d.store, retention: d.retention, data_dir: d.data_dir }, null, 2) })));
  if (state.snapshot) {
    const r = state.snapshot.report;
    root.append(card(`Reading steps for “${state.snapshot.metadata.title || state.snapshot.url}”`,
      h("p", { class: "small-text", text: `total ${r.total_ms} ms · queued ${r.queued_ms} ms · fetch ${state.snapshot.fetch.elapsed_ms} ms (${state.snapshot.fetch.waited_ms} ms politeness wait)${r.busy_fallback ? " · fell back because slots were busy" : ""}` }),
      h("table", {}, h("thead", {}, h("tr", {}, ["Level", "Outcome", "Text chars", "Time", "Detail"].map((t) => h("th", { text: t })))),
        h("tbody", {}, r.steps.map((s) => h("tr", {}, h("td", { text: s.level }), h("td", { text: s.outcome }), h("td", { class: "num", text: s.visible_text_chars ?? "" }), h("td", { class: "num", text: `${s.elapsed_ms} ms` }), h("td", { class: "small-text", text: s.detail })))))));
  }
  root.append(card("Recent requests from this page", h("table", {}, h("tbody", {}, timings.map((t) => h("tr", {}, h("td", { class: "mono", text: t.method }), h("td", { class: "mono", text: t.path }), h("td", { class: "num", text: t.status }), h("td", { class: "num", text: `${t.ms} ms` })))))));
}

// ---------------------------------------------------------------- start

window.addEventListener("hashchange", () => { state.module = location.hash.slice(1) || "web-search"; renderSeq++; document.activeElement && document.activeElement.blur(); render(); });
document.getElementById("session-select").addEventListener("change", (e) => selectSession(e.target.value));
document.getElementById("new-session").addEventListener("click", () => attempt(async () => {
  const title = prompt("Session title", "Research");
  if (title === null) return;
  const s = await api("POST", "/api/sessions", { title });
  await selectSession(s.id);
}));

(async () => {
  buildNav();
  await attempt(loadSessions);
  await attempt(loadSession);
  if (params.get("snapshot")) await attempt(() => openSnapshot(params.get("snapshot")));
  connectEvents();
  render();
})();
