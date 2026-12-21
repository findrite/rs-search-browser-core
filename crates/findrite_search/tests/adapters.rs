//! Adapter tests against a local fixture server: each checks the request the
//! adapter sends (path, parameters, headers) and how it reads the answer.
//! The fixtures follow the documented response shapes; the opt-in live tests
//! check them against the real APIs.

use std::sync::{Arc, Mutex};

use findrite_research_core::query::{Filters, Period, SearchKind, TimeFilter};
use findrite_research_core::time::Date;
use findrite_search::http::{ApiClient, ClientOptions};
use findrite_search::providers::*;
use findrite_search::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Default, Clone)]
struct Seen {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn query(&self) -> Vec<(String, String)> {
        let target = self.request_line.split(' ').nth(1).unwrap_or("");
        let url = url::Url::parse(&format!("http://x{target}")).unwrap();
        url.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }
    fn param(&self, name: &str) -> Option<String> {
        self.query()
            .into_iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }
}

/// Serves one canned answer per connection and records each request.
async fn serve(
    status: u16,
    content_type: &'static str,
    body: String,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(at);
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            let mut lines = head.split("\r\n");
            let request_line = lines.next().unwrap_or("").to_string();
            let headers: Vec<(String, String)> = lines
                .filter_map(|l| {
                    l.split_once(':')
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                })
                .collect();
            let length: usize = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            let mut request_body = buf[header_end + 4..].to_vec();
            while request_body.len() < length {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                request_body.extend_from_slice(&chunk[..n]);
            }
            log.lock().unwrap().push(Seen {
                request_line,
                headers,
                body: String::from_utf8_lossy(&request_body).into_owned(),
            });
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (format!("http://{addr}"), seen)
}

fn client() -> ApiClient {
    ApiClient::new(&ClientOptions::default()).unwrap()
}

fn query(text: &str, kind: SearchKind) -> ProviderQuery {
    ProviderQuery {
        text: text.into(),
        kind,
        page: 1,
        limit: 5,
        filters: Filters::default(),
        today: Date {
            year: 2026,
            month: 12,
            day: 21,
        },
    }
}

fn last(seen: &Arc<Mutex<Vec<Seen>>>) -> Seen {
    seen.lock()
        .unwrap()
        .last()
        .cloned()
        .expect("the adapter sent a request")
}

#[tokio::test]
async fn github_request_and_parsing() {
    let body = r#"{"total_count":2,"incomplete_results":false,"items":[
        {"full_name":"tokio-rs/tokio","html_url":"https://github.com/tokio-rs/tokio","description":"Async runtime","stargazers_count":30000,"pushed_at":"2026-12-01T00:00:00Z","language":"Rust","topics":["async","io"]}
    ]}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = github::GitHubProvider::new(client(), Some("ghp_test".into()))
        .with_endpoint(format!("{base}/search/repositories"));
    let mut q = query("async runtime", SearchKind::Code);
    q.filters.time = Some(TimeFilter::Last {
        period: Period::Week,
    });
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert!(s.request_line.starts_with("GET /search/repositories?"));
    assert_eq!(
        s.param("q").as_deref(),
        Some("async runtime pushed:>=2026-12-14")
    );
    assert_eq!(s.param("per_page").as_deref(), Some("5"));
    assert_eq!(s.header("authorization"), Some("Bearer ghp_test"));
    assert_eq!(s.header("accept"), Some("application/vnd.github+json"));
    assert_eq!(
        s.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("accept"))
            .count(),
        1
    );
    assert!(s
        .header("user-agent")
        .unwrap()
        .starts_with("FindriteResearch/"));
    assert!(
        !s.request_line.contains("ghp_test"),
        "the token never goes in the URL"
    );
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title, "tokio-rs/tokio");
    assert!(page.items[0].snippet.contains("★ 30000"));
    assert_eq!(page.total, Some(2));
    assert!(!page.more);
    assert!(page.applied_filters.contains(&"time".to_string()));
}

#[tokio::test]
async fn arxiv_request_and_parsing() {
    let feed = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">
      <opensearch:totalResults>7</opensearch:totalResults>
      <entry><id>http://arxiv.org/abs/2401.00001v2</id><published>2024-01-01T00:00:00Z</published>
      <title>Attention</title><summary>All you need.</summary><author><name>A. Author</name></author></entry></feed>"#;
    let (base, seen) = serve(200, "application/atom+xml", feed.into()).await;
    let p = arxiv::ArxivProvider::new(client()).with_endpoint(format!("{base}/api/query"));
    let mut q = query("transformer attention", SearchKind::Academic);
    q.filters.time = Some(TimeFilter::Between {
        from: Some("2024-01-01".into()),
        to: Some("2024-12-31".into()),
    });
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert_eq!(
        s.param("search_query").as_deref(),
        Some("all:transformer AND all:attention AND submittedDate:[202401010000 TO 202412312359]")
    );
    assert_eq!(s.param("max_results").as_deref(), Some("5"));
    assert_eq!(page.items[0].url, "https://arxiv.org/abs/2401.00001v2");
    assert_eq!(page.items[0].snippet, "A. Author. All you need.");
    assert_eq!(page.total, Some(7));
    assert!(page.more);
}

#[tokio::test]
async fn arxiv_error_entries_become_failures() {
    let feed = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>http://arxiv.org/api/errors#incorrect_id_format</id><title>Error</title><summary>incorrect id format</summary></entry></feed>"#;
    let (base, _) = serve(200, "application/atom+xml", feed.into()).await;
    let p = arxiv::ArxivProvider::new(client()).with_endpoint(format!("{base}/api/query"));
    let err = p
        .search(&query("x", SearchKind::Academic))
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::InvalidRequest);
}

#[tokio::test]
async fn openalex_request_and_parsing() {
    let body = r#"{"meta":{"count":1},"results":[{"id":"https://openalex.org/W1","doi":"https://doi.org/10.1/x","display_name":"Deep learning","publication_date":"2015-05-28","cited_by_count":50000,
        "primary_location":{"landing_page_url":"https://www.nature.com/articles/nature14539","source":{"display_name":"Nature"}},
        "abstract_inverted_index":{"Deep":[0],"learning":[1],"allows":[2]}}]}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = openalex::OpenAlexProvider::new(client(), Some("oa_key".into()))
        .with_endpoint(format!("{base}/works"));
    let mut q = query("deep learning", SearchKind::Academic);
    q.filters.language = Some("en-GB".into());
    q.filters.time = Some(TimeFilter::Between {
        from: Some("2015-01-01".into()),
        to: None,
    });
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert_eq!(s.param("search").as_deref(), Some("deep learning"));
    assert_eq!(
        s.param("filter").as_deref(),
        Some("from_publication_date:2015-01-01,language:en")
    );
    assert_eq!(s.header("authorization"), Some("Bearer oa_key"));
    assert!(!s.request_line.contains("oa_key"));
    let item = &page.items[0];
    assert_eq!(item.url, "https://www.nature.com/articles/nature14539");
    assert_eq!(
        item.snippet,
        "Nature, cited by 50000 — Deep learning allows"
    );
    assert_eq!(item.published.as_deref(), Some("2015-05-28"));
}

#[tokio::test]
async fn openalex_without_a_key_fails_without_a_request() {
    let (base, seen) = serve(200, "application/json", "{}".into()).await;
    let p = openalex::OpenAlexProvider::new(client(), None).with_endpoint(format!("{base}/works"));
    let err = p
        .search(&query("x", SearchKind::Academic))
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::Authentication);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stackexchange_request_parsing_and_backoff() {
    let body = r#"{"items":[{"title":"How do I use &quot;async&quot; in Rust?","link":"https://stackoverflow.com/q/1","tags":["rust","async"],"score":42,"answer_count":3,"is_answered":true,"creation_date":1700000000}],"has_more":true,"quota_remaining":299,"backoff":30}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = stackexchange::StackExchangeProvider::new(client(), None)
        .with_endpoint(format!("{base}/2.3/search/advanced"));
    let mut q = query("rust async", SearchKind::Code);
    q.filters.time = Some(TimeFilter::Between {
        from: Some("2024-01-01".into()),
        to: None,
    });
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert_eq!(s.param("site").as_deref(), Some("stackoverflow"));
    assert_eq!(s.param("fromdate").as_deref(), Some("1704067200"));
    assert_eq!(s.param("sort").as_deref(), Some("relevance"));
    assert_eq!(page.items[0].title, "How do I use \"async\" in Rust?");
    assert_eq!(
        page.items[0].published.as_deref(),
        Some("2023-11-14T22:13:20.000Z")
    );
    assert_eq!(page.quota_remaining, Some(299));
    assert!(page.more);
    // The API asked for a 30 s pause: the next call must not reach it.
    let err = p.search(&q).await.unwrap_err();
    assert_eq!(err.kind, FailureKind::RateLimited);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn commons_request_and_parsing() {
    let body = r#"{"continue":{"gsroffset":5},"query":{"pages":{
        "2":{"title":"File:B.jpg","index":2,"imageinfo":[{"thumburl":"https://upload.wikimedia.org/b.jpg","descriptionurl":"https://commons.wikimedia.org/wiki/File:B.jpg","extmetadata":{}}]},
        "1":{"title":"File:A.jpg","index":1,"imageinfo":[{"thumburl":"https://upload.wikimedia.org/a.jpg","descriptionurl":"https://commons.wikimedia.org/wiki/File:A.jpg",
            "extmetadata":{"ImageDescription":{"value":"<b>Red</b> panda"},"LicenseShortName":{"value":"CC BY-SA 4.0"},"DateTimeOriginal":{"value":"2020-05-01"}}}]}}}}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = commons::CommonsProvider::new(client()).with_endpoint(format!("{base}/w/api.php"));
    let page = p
        .search(&query("red panda", SearchKind::Images))
        .await
        .unwrap();
    let s = last(&seen);
    assert_eq!(s.param("generator").as_deref(), Some("search"));
    assert_eq!(s.param("gsrnamespace").as_deref(), Some("6"));
    let titles: Vec<&str> = page.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["A.jpg", "B.jpg"], "kept in search order");
    assert_eq!(page.items[0].snippet, "Red panda [CC BY-SA 4.0]");
    assert_eq!(
        page.items[0].thumbnail.as_deref(),
        Some("https://upload.wikimedia.org/a.jpg")
    );
    assert!(page.more);
}

#[tokio::test]
async fn commons_errors_in_a_200_answer_are_failures_not_empty_results() {
    let body = r#"{"error":{"code":"cirrussearch-too-busy-error","info":"Search is currently too busy. Please try again later."}}"#;
    let (base, _) = serve(200, "application/json", body.into()).await;
    let p = commons::CommonsProvider::new(client()).with_endpoint(format!("{base}/w/api.php"));
    let err = p
        .search(&query("red panda", SearchKind::Images))
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::Unavailable);
    assert!(err.message.contains("too busy"));
}

#[tokio::test]
async fn brave_request_and_parsing() {
    let body = r#"{"type":"search","query":{"original":"rust","more_results_available":true},"web":{"results":[
        {"title":"Rust <strong>Programming</strong>","url":"https://www.rust-lang.org/","description":"A language","page_age":"2026-12-01T00:00:00","thumbnail":{"src":"https://imgs.search.brave.com/x"}}]}}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = brave::BraveProvider::new(client(), Some("brave_key".into()))
        .with_endpoint(format!("{base}/res/v1/web/search"));
    let mut q = query("rust", SearchKind::Web);
    q.page = 2;
    q.filters.time = Some(TimeFilter::Last {
        period: Period::Day,
    });
    q.filters.region = Some("in".into());
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert_eq!(s.header("x-subscription-token"), Some("brave_key"));
    assert_eq!(
        s.param("offset").as_deref(),
        Some("1"),
        "offset is a page index"
    );
    assert_eq!(s.param("freshness").as_deref(), Some("pd"));
    assert_eq!(s.param("country").as_deref(), Some("IN"));
    assert!(!s.request_line.contains("brave_key"));
    assert_eq!(page.items[0].title, "Rust Programming");
    assert_eq!(
        page.items[0].thumbnail.as_deref(),
        Some("https://imgs.search.brave.com/x")
    );
    assert!(page.more);
}

#[tokio::test]
async fn exa_request_and_parsing() {
    let body = r#"{"requestId":"req_1","results":[{"id":"x","url":"https://example.org/a","title":"A","publishedDate":"2026-11-01T00:00:00.000Z","author":"Jane","highlights":["first","second"]}],"costDollars":{"total":0.005}}"#;
    let (base, seen) = serve(200, "application/json", body.into()).await;
    let p = exa::ExaProvider::new(client(), Some("exa_key".into()))
        .with_endpoint(format!("{base}/search"));
    let mut q = query("rust news", SearchKind::News);
    q.filters.include_domains = vec!["example.org".into()];
    q.filters.time = Some(TimeFilter::Between {
        from: Some("2026-11-01".into()),
        to: Some("2026-11-30".into()),
    });
    let page = p.search(&q).await.unwrap();
    let s = last(&seen);
    assert!(s.request_line.starts_with("POST /search"));
    assert_eq!(s.header("x-api-key"), Some("exa_key"));
    let sent: serde_json::Value = serde_json::from_str(&s.body).unwrap();
    assert_eq!(sent["category"], "news");
    assert_eq!(sent["includeDomains"][0], "example.org");
    assert_eq!(sent["startPublishedDate"], "2026-11-01T00:00:00Z");
    assert_eq!(sent["endPublishedDate"], "2026-11-30T23:59:59Z");
    assert_eq!(sent["numResults"], 5);
    assert_eq!(page.items[0].snippet, "Jane. first … second");
    assert_eq!(page.cost_usd, Some(0.005));
    assert_eq!(page.request_id.as_deref(), Some("req_1"));
    let mut q2 = q.clone();
    q2.page = 2;
    assert_eq!(
        p.search(&q2).await.unwrap_err().kind,
        FailureKind::Unsupported
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "later pages are never bought"
    );
}

#[tokio::test]
async fn http_statuses_become_typed_failures() {
    for (status, kind) in [
        (401, FailureKind::Authentication),
        (402, FailureKind::Quota),
        (429, FailureKind::RateLimited),
        (503, FailureKind::Unavailable),
        (302, FailureKind::InvalidResponse),
    ] {
        let (base, _) = serve(status, "application/json", "{}".into()).await;
        let p = github::GitHubProvider::new(client(), None)
            .with_endpoint(format!("{base}/search/repositories"));
        let err = p.search(&query("x", SearchKind::Code)).await.unwrap_err();
        assert_eq!(err.kind, kind, "HTTP {status}");
    }
}

#[tokio::test]
async fn oversized_responses_are_refused() {
    let big = format!("{{\"items\":[],\"pad\":\"{}\"}}", "x".repeat(64 * 1024));
    let (base, _) = serve(200, "application/json", big).await;
    let small = ApiClient::new(&ClientOptions {
        max_response_bytes: 16 * 1024,
        ..ClientOptions::default()
    })
    .unwrap();
    let p = github::GitHubProvider::new(small, None)
        .with_endpoint(format!("{base}/search/repositories"));
    let err = p.search(&query("x", SearchKind::Code)).await.unwrap_err();
    assert_eq!(err.kind, FailureKind::InvalidResponse);
}
