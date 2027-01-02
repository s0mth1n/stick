//! The feeds he follows (a blog, Hacker News, a project's releases): RSS,
//! Atom or JSON Feed, fetched through the guarded web client. "What's new"
//! shows what he has not been shown yet, newest first, grouped by feed and
//! capped, so a digest never repeats an item. A morning digest is a
//! `schedule_task` whose prompt asks what is new on his feeds; no scheduler
//! of its own. Titles and summaries are someone else's words: data only.

use crate::tools_approval::{clip_str, str_arg, wrap_untrusted};
use crate::web_tools::WebRuntime;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use stick_core::clock::Clock;
use stick_core::{AccessMode, FeedRow, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_web::egress::GetOptions;
use stick_web::feeds::{discover_feed_links, parse_feed, FeedItem, ParsedFeed, COMMON_FEED_PATHS};

/// Items in one digest, across all feeds.
pub(crate) const DIGEST_CAP: usize = 10;
/// Feeds he can follow at once.
const MAX_FEEDS: usize = 100;
const MAX_FEED_BYTES: usize = 3 * 1024 * 1024;
const UA: &str = "Mozilla/5.0 (compatible; StickFeeds/1.0)";

pub(crate) struct FeedsTool {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    web: Arc<WebRuntime>,
    tz: String,
}

impl FeedsTool {
    pub(crate) fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>, web: Arc<WebRuntime>, tz: String) -> Self {
        Self { store, clock, web, tz }
    }

    /// The body at `url`, and where it ended up, through the guarded client.
    async fn fetch(&self, url: &str) -> Result<(String, String), String> {
        let opts = GetOptions {
            allowed: self.web.allowed_hosts.clone(),
            timeout: Duration::from_secs(15),
            headers: vec![
                ("User-Agent".into(), UA.into()),
                (
                    "Accept".into(),
                    "application/rss+xml, application/atom+xml, application/feed+json, application/xml, text/xml, text/html;q=0.8, */*;q=0.5"
                        .into(),
                ),
            ],
            max_bytes: Some(MAX_FEED_BYTES),
            ..Default::default()
        };
        let resp = self.web.egress.guarded_get(url, &opts).await.map_err(|e| e.to_string())?;
        if resp.status >= 400 {
            return Err(format!("it answered {}", resp.status));
        }
        let final_url = if resp.final_url.is_empty() { url.to_string() } else { resp.final_url.clone() };
        Ok((final_url, resp.text()))
    }

    /// The feed at `url`: the address itself, the feed its page names, or
    /// one at a usual place on the site.
    async fn find_feed(&self, url: &str) -> Result<(String, ParsedFeed), String> {
        let (final_url, body) = self.fetch(url).await.map_err(|e| format!("I couldn't open {url}: {e}"))?;
        if let Some(feed) = parse_feed(&body) {
            return Ok((final_url, feed));
        }
        let mut tries = discover_feed_links(&body, &final_url);
        tries.truncate(3);
        if let Some(root) = origin(&final_url) {
            tries.extend(COMMON_FEED_PATHS.iter().map(|p| format!("{root}{p}")));
        }
        for t in tries {
            if let Ok((at, body)) = self.fetch(&t).await {
                if let Some(feed) = parse_feed(&body) {
                    return Ok((at, feed));
                }
            }
        }
        Err(format!("I found no RSS, Atom or JSON feed at {url} or linked from it"))
    }

    fn when(&self, item: &FeedItem) -> String {
        item.published
            .and_then(|t| stick_core::tz::fmt_in(&self.tz, t as f64, "%d %b").ok())
            .map(|d| format!(" ({d})"))
            .unwrap_or_default()
    }

    fn item_lines(&self, item: &FeedItem) -> String {
        let title = if item.title.is_empty() { clip_str(&item.summary, 90) } else { item.title.clone() };
        let mut out = format!("- {}{}", defang(&title), self.when(item));
        if !item.link.is_empty() {
            out.push_str(&format!(" {}", item.link));
        }
        if !item.summary.is_empty() && !item.title.is_empty() {
            out.push_str(&format!("\n  {}", defang(&clip_str(&item.summary, 200))));
        }
        out
    }

    async fn add(&self, raw: &str) -> Result<ToolOutput, ToolError> {
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs("url is required to follow a feed".into()));
        }
        let url = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
        let followed = self.store.feeds_list().unwrap_or_default();
        if followed.len() >= MAX_FEEDS {
            return Ok(ToolOutput::err(format!("you already follow {MAX_FEEDS} feeds; stop following one first")));
        }
        let (feed_url, feed) = match self.find_feed(&url).await {
            Ok(f) => f,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let title = clip_str(feed.title.trim(), 120);
        let (id, new) = self
            .store
            .feed_add(&feed_url, &title, &feed.site, self.clock.now_unix())
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        let name = if title.is_empty() { feed_url.clone() } else { title.clone() };
        if !new {
            return Ok(ToolOutput::ok(format!(
                "Already following that feed ({feed_url}).\n{}",
                wrap_untrusted("FEED", &format!("Feed: {}", defang(&name)))
            )));
        }
        // What is there now counts as seen: the digest brings what comes next.
        let ids: Vec<String> = feed.items.iter().map(|i| i.id.clone()).collect();
        let _ = self.store.feed_mark_seen(id, &ids, self.clock.now_unix());
        let mut latest: Vec<&FeedItem> = feed.items.iter().collect();
        latest.sort_by_key(|i| std::cmp::Reverse(i.published.unwrap_or(i64::MIN)));
        let mut body = format!("Feed: {}", defang(&name));
        if !latest.is_empty() {
            body.push_str("\nLatest:");
            for item in latest.iter().take(3) {
                body.push('\n');
                body.push_str(&self.item_lines(item));
            }
        }
        Ok(ToolOutput::ok(format!(
            "Following {feed_url} ({} items in it now; only newer ones will show as new).\n{}",
            feed.items.len(),
            wrap_untrusted("FEED", &body)
        )))
    }

    fn list(&self) -> ToolOutput {
        let feeds = self.store.feeds_list().unwrap_or_default();
        if feeds.is_empty() {
            return ToolOutput::ok("No feeds followed yet.");
        }
        let lines: Vec<String> = feeds
            .iter()
            .map(|f| {
                let broken = if f.failures >= 3 { " (failing lately)" } else { "" };
                format!("{}. {} - {}{broken}", f.id, defang(&name_of(f)), f.url)
            })
            .collect();
        ToolOutput::ok(format!(
            "You follow {} feed{}:\n{}",
            feeds.len(),
            if feeds.len() == 1 { "" } else { "s" },
            wrap_untrusted("FEED NAMES", &lines.join("\n"))
        ))
    }

    fn remove(&self, which: &str) -> ToolOutput {
        let feeds = self.store.feeds_list().unwrap_or_default();
        let low = which.trim().trim_start_matches('#').to_lowercase();
        if low.is_empty() {
            return ToolOutput::err("say which feed to stop following");
        }
        let hits: Vec<&FeedRow> = feeds
            .iter()
            .filter(|f| {
                low == "all"
                    || low.parse::<i64>().is_ok_and(|n| n == f.id)
                    || f.url.to_lowercase().contains(&low)
                    || f.title.to_lowercase().contains(&low)
                    || f.site.to_lowercase().contains(&low)
            })
            .collect();
        if hits.is_empty() {
            return ToolOutput::err(format!("no feed you follow matches '{which}'"));
        }
        if hits.len() > 1 && low != "all" {
            let names: Vec<String> = hits.iter().map(|f| format!("{}. {}", f.id, f.url)).collect();
            return ToolOutput::err(format!("'{which}' matches {} feeds; say which: {}", hits.len(), names.join("; ")));
        }
        let gone: Vec<String> =
            hits.iter().filter(|f| self.store.feed_remove(f.id).unwrap_or(false)).map(|f| f.url.clone()).collect();
        ToolOutput::ok(format!("Stopped following {}.", gone.join(", ")))
    }

    async fn whats_new(&self, limit: usize) -> ToolOutput {
        let feeds = self.store.feeds_list().unwrap_or_default();
        if feeds.is_empty() {
            return ToolOutput::ok("No feeds followed yet, so nothing is new.");
        }
        let now = self.clock.now_unix();
        let mut fresh: Vec<(FeedRow, Vec<FeedItem>)> = Vec::new();
        let mut failed = Vec::new();
        for f in feeds {
            let got = match self.fetch(&f.url).await {
                Ok((_, body)) => parse_feed(&body).ok_or_else(|| "it is no longer a feed".to_string()),
                Err(e) => Err(e),
            };
            let feed = match got {
                Ok(feed) => feed,
                Err(e) => {
                    let _ = self.store.feed_checked(f.id, false, now);
                    failed.push(format!("{} ({e})", f.url));
                    continue;
                }
            };
            let _ = self.store.feed_checked(f.id, true, now);
            let ids: Vec<String> = feed.items.iter().map(|i| i.id.clone()).collect();
            let unseen = self.store.feed_unseen(f.id, &ids).unwrap_or(ids);
            let mut items: Vec<FeedItem> = feed.items.into_iter().filter(|i| unseen.contains(&i.id)).collect();
            if items.is_empty() {
                continue;
            }
            // Everything new is marked seen now: what the cap leaves out is
            // counted, not held back to pile up for tomorrow.
            let _ = self.store.feed_mark_seen(f.id, &unseen, now);
            items.sort_by_key(|i| std::cmp::Reverse(i.published.unwrap_or(i64::MIN)));
            fresh.push((f, items));
        }
        let digest = pick_digest(fresh, limit);
        let mut out = String::new();
        if digest.is_empty() {
            out.push_str("Nothing new on your feeds since the last look.");
        } else {
            let shown: usize = digest.iter().map(|g| g.1.len()).sum();
            let total: usize = digest.iter().map(|g| g.1.len() + g.2).sum();
            let mut body = Vec::new();
            for (f, items, more) in &digest {
                let mut block = format!("{}:", defang(&name_of(f)));
                for item in items {
                    block.push('\n');
                    block.push_str(&self.item_lines(item));
                }
                if *more > 0 {
                    block.push_str(&format!("\n  (+{more} more not shown)"));
                }
                body.push(block);
            }
            let of = if total > shown { format!("{shown} of {total}") } else { shown.to_string() };
            out.push_str(&format!(
                "New on your feeds ({of}, newest first, from {} feed{}):\n{}",
                digest.len(),
                if digest.len() == 1 { "" } else { "s" },
                wrap_untrusted("FEED ITEMS", &body.join("\n\n"))
            ));
        }
        if !failed.is_empty() {
            out.push_str(&format!("\nCouldn't check: {}.", failed.join("; ")));
        }
        ToolOutput::ok(out)
    }
}

fn name_of(f: &FeedRow) -> String {
    if f.title.trim().is_empty() {
        f.url.clone()
    } else {
        f.title.clone()
    }
}

/// `scheme://host[:port]` of an address.
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
    Some(format!("{scheme}://{host}"))
}

/// Outside text can't close the box it is shown in, or open a new one.
fn defang(text: &str) -> String {
    let one_line = text.replace(['\n', '\r'], " ");
    let low = one_line.to_ascii_lowercase();
    if !low.contains("untrusted") {
        return one_line;
    }
    one_line.replace('[', "(").replace(']', ")")
}

/// The digest: feeds ordered by their newest item, items taken a feed at a
/// time so one busy feed can't fill it, at most `cap` in all. Each entry is
/// (feed, items shown, items left out).
pub(crate) fn pick_digest(
    mut fresh: Vec<(FeedRow, Vec<FeedItem>)>,
    cap: usize,
) -> Vec<(FeedRow, Vec<FeedItem>, usize)> {
    fresh.retain(|(_, items)| !items.is_empty());
    fresh.sort_by_key(|(_, items)| {
        std::cmp::Reverse(items.iter().filter_map(|i| i.published).max().unwrap_or(i64::MIN))
    });
    let mut take = vec![0usize; fresh.len()];
    let mut left = cap;
    while left > 0 {
        let mut moved = false;
        for (k, (_, items)) in fresh.iter().enumerate() {
            if left > 0 && take[k] < items.len() {
                take[k] += 1;
                left -= 1;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    fresh
        .into_iter()
        .zip(take)
        .filter(|(_, n)| *n > 0)
        .map(|((f, mut items), n)| {
            let more = items.len() - n;
            items.truncate(n);
            (f, items, more)
        })
        .collect()
}

#[async_trait]
impl Tool for FeedsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "feeds".to_string(),
            description: "The RSS, Atom or JSON feeds he follows (a blog, Hacker News at https://news.ycombinator.com/rss). follow: a feed or a site's address (its feed is found). new: what came in since he last looked, newest first, grouped by feed, about 10 items. list; unfollow. For a regular digest (\"every morning at 8\") use schedule_task with the prompt \"what's new on my feeds\".".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["follow", "new", "list", "unfollow"]},
                    "url": {"type": "string", "description": "follow: the feed or site"},
                    "which": {"type": "string", "description": "unfollow: its number, name or address"},
                    "limit": {"type": "integer", "description": "new: most items (default 10)"}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        match str_arg(&args, "action") {
            "follow" | "add" => self.add(str_arg(&args, "url")).await,
            "list" => Ok(self.list()),
            "unfollow" | "remove" => {
                let which = [str_arg(&args, "which"), str_arg(&args, "url")].into_iter().find(|s| !s.is_empty());
                Ok(self.remove(which.unwrap_or("")))
            }
            "new" | "digest" => {
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(DIGEST_CAP as u64).clamp(1, 30);
                Ok(self.whats_new(limit as usize).await)
            }
            other => Err(ToolError::InvalidArgs(format!("unknown action '{other}': follow, new, list or unfollow"))),
        }
    }
}

pub(crate) fn register(shared: &Arc<crate::AgentShared>) {
    let tool: Arc<dyn Tool> = Arc::new(FeedsTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.clock),
        Arc::clone(&shared.web_runtime),
        shared.timezone.clone(),
    ));
    for registry in [&shared.front_tools, &shared.worker_tools] {
        registry.lock().unwrap_or_else(|e| e.into_inner()).register(Arc::clone(&tool));
    }
}

#[cfg(test)]
#[path = "feeds_tests.rs"]
mod tests;
