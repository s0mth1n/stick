//! RSS 2.0, Atom and JSON Feed read into one shape, and a feed found from a
//! site's own page.

use stick_web::feeds::{discover_feed_links, parse_feed};

const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom" xmlns:content="http://purl.org/rss/1.0/modules/content/">
<channel>
  <title>Rust Blog</title>
  <link>https://blog.rust-lang.org/</link>
  <atom:link href="https://blog.rust-lang.org/feed.xml" rel="self"/>
  <image><title>Logo title</title></image>
  <item>
    <title>Announcing Rust 1.99 &amp; more</title>
    <link>https://blog.rust-lang.org/2026/12/30/Rust-1.99.html</link>
    <guid isPermaLink="false">rust-1-99</guid>
    <pubDate>Wed, 30 Dec 2026 08:00:00 GMT</pubDate>
    <description><![CDATA[<p>The Rust team is <b>happy</b> to announce a new version.</p>]]></description>
  </item>
  <item>
    <title><![CDATA[Project goals for 2027]]></title>
    <link>https://blog.rust-lang.org/2026/12/20/goals.html</link>
    <pubDate>Sun, 20 Dec 2026 10:00:00 +0000</pubDate>
    <content:encoded>&lt;p&gt;What we plan next year.&lt;/p&gt;</content:encoded>
  </item>
</channel>
</rss>"#;

const ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title type="text">Example Dev Log</title>
  <link href="https://dev.example.org/atom.xml" rel="self"/>
  <link href="https://dev.example.org/"/>
  <updated>2026-12-31T09:00:00Z</updated>
  <entry>
    <title type="html">Faster builds &lt;em&gt;today&lt;/em&gt;</title>
    <link rel="replies" href="https://dev.example.org/builds#comments"/>
    <link rel="alternate" type="text/html" href="https://dev.example.org/builds"/>
    <id>tag:dev.example.org,2026:builds</id>
    <published>2026-12-31T09:00:00+05:30</published>
    <updated>2026-12-31T10:00:00+05:30</updated>
    <summary>Incremental builds got faster.</summary>
  </entry>
  <entry>
    <title>No date here</title>
    <link href="https://dev.example.org/undated"/>
    <id>tag:dev.example.org,2026:undated</id>
    <content type="html">&lt;p&gt;Body only.&lt;/p&gt;</content>
  </entry>
</feed>"#;

const JSON_FEED: &str = r#"{
  "version": "https://jsonfeed.org/version/1.1",
  "title": "Tiny JSON Blog",
  "home_page_url": "https://json.example.net/",
  "items": [
    {"id": "2", "url": "https://json.example.net/2", "title": "Second post", "content_text": "Plain words.", "date_published": "2026-12-29T12:00:00Z"},
    {"id": 1, "url": "https://json.example.net/1", "content_html": "<p>A post with <i>no</i> title.</p>"}
  ]
}"#;

#[test]
fn rss_atom_and_json_feed_read_into_one_shape() {
    let rss = parse_feed(RSS).expect("rss");
    assert_eq!(
        (rss.kind.as_str(), rss.title.as_str(), rss.site.as_str()),
        ("rss", "Rust Blog", "https://blog.rust-lang.org/")
    );
    assert_eq!(rss.items.len(), 2);
    let first = &rss.items[0];
    assert_eq!(first.id, "rust-1-99");
    assert_eq!(first.title, "Announcing Rust 1.99 & more");
    assert_eq!(first.link, "https://blog.rust-lang.org/2026/12/30/Rust-1.99.html");
    assert_eq!(first.summary, "The Rust team is happy to announce a new version.");
    assert_eq!(first.published, Some(1_798_617_600));
    // no guid: the link is its id; CDATA titles and escaped HTML content read
    assert_eq!(rss.items[1].id, "https://blog.rust-lang.org/2026/12/20/goals.html");
    assert_eq!(rss.items[1].title, "Project goals for 2027");
    assert_eq!(rss.items[1].summary, "What we plan next year.");

    let atom = parse_feed(ATOM).expect("atom");
    assert_eq!((atom.kind.as_str(), atom.title.as_str()), ("atom", "Example Dev Log"));
    assert_eq!(atom.site, "https://dev.example.org/");
    let e = &atom.items[0];
    assert_eq!(e.title, "Faster builds today");
    assert_eq!(e.link, "https://dev.example.org/builds");
    assert_eq!(e.id, "tag:dev.example.org,2026:builds");
    assert_eq!(e.published, Some(1_798_687_800));
    assert_eq!((atom.items[1].published, atom.items[1].summary.as_str()), (None, "Body only."));

    let json = parse_feed(JSON_FEED).expect("json feed");
    assert_eq!(
        (json.kind.as_str(), json.title.as_str(), json.site.as_str()),
        ("json", "Tiny JSON Blog", "https://json.example.net/")
    );
    assert_eq!(json.items[0].title, "Second post");
    assert_eq!(json.items[0].summary, "Plain words.");
    assert_eq!(json.items[0].published, Some(1_798_545_600));
    // a number id is kept; an untitled post still has its words
    assert_eq!(json.items[1].id, "1");
    assert_eq!(json.items[1].summary, "A post with no title.");

    // a web page is not a feed
    assert!(parse_feed("<!doctype html><html><head><title>x</title></head><body></body></html>").is_none());
    assert!(parse_feed(r#"{"name": "not a feed"}"#).is_none());
}

#[test]
fn a_site_page_names_its_feed_in_a_link_tag() {
    let page = r#"<html><head>
<link rel="stylesheet" href="/style.css">
<link rel="alternate" type="application/rss+xml" title="Posts" href="/feed.xml">
<link type="application/atom+xml" href="https://cdn.example.com/atom.xml" rel="alternate home">
<link rel="alternate" hreflang="de" href="/de/">
</head><body>Hi</body></html>"#;
    assert_eq!(
        discover_feed_links(page, "https://blog.example.com/posts/"),
        ["https://blog.example.com/feed.xml", "https://cdn.example.com/atom.xml"]
    );
    assert!(discover_feed_links("<html><head></head></html>", "https://x.example/").is_empty());
}
