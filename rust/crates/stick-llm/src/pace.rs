//! Learned pacing for free tiers. Each provider has a token bucket whose rate
//! halves on a 429 and climbs back after a run of successes. Background work
//! draws from its own bucket, so it never takes the token the chat needs.

use std::collections::HashMap;
use std::net::IpAddr;

use stick_core::ProviderConfig;

/// Calls a minute for a remote provider with no `rpm` set.
const START_RPM: f64 = 20.0;
/// A 429 never pushes the learned rate below this.
const FLOOR_RPM: f64 = 2.0;
/// A burst of 429s from calls already in flight is one signal, not several.
const DOWN_GAP_SECS: f64 = 30.0;
/// Successes in a row before the rate is raised.
const OK_STREAK: u32 = 10;

struct Learned {
    rate: f64,
    ok: u32,
    cut_at: f64,
}

#[derive(Default)]
pub(crate) struct Pacer {
    learned: HashMap<String, Learned>,
    /// (ceiling, background) -> (tokens, last refill)
    buckets: HashMap<(String, bool), (f64, f64)>,
}

/// Keys under one `account:` share one ceiling; otherwise each entry has its own.
fn ceiling(p: &ProviderConfig) -> String {
    if p.account.is_empty() {
        p.name.clone()
    } else {
        p.account.clone()
    }
}

/// A server on this machine or the local network has no quota to protect.
fn is_local(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    }
    .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_unspecified(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => false,
    }
}

impl Pacer {
    /// Calls a minute allowed now; `None` means no pacing.
    fn rate(&self, p: &ProviderConfig) -> Option<f64> {
        if let Some(l) = self.learned.get(&ceiling(p)) {
            return Some(l.rate);
        }
        if p.rpm > 0 {
            return Some(f64::from(p.rpm));
        }
        (!is_local(&p.base_url)).then_some(START_RPM)
    }

    fn tokens(&self, p: &ProviderConfig, background: bool, rate: f64, now: f64) -> f64 {
        let (tokens, at) = self
            .buckets
            .get(&(ceiling(p), background))
            .copied()
            .unwrap_or((rate, now));
        rate.min(tokens + (now - at).max(0.0) * rate / 60.0)
    }

    /// Seconds until this provider has a token, without taking it.
    pub(crate) fn wait(&self, p: &ProviderConfig, background: bool, now: f64) -> f64 {
        let Some(rate) = self.rate(p) else { return 0.0 };
        let tokens = self.tokens(p, background, rate, now);
        // A refill that lands a rounding error short of one token is a token.
        if tokens >= 1.0 - 1e-6 {
            0.0
        } else {
            (1.0 - tokens) * 60.0 / rate
        }
    }

    /// Take one token. Returns 0 when taken, else the seconds still to wait.
    pub(crate) fn take(&mut self, p: &ProviderConfig, background: bool, now: f64) -> f64 {
        let wait = self.wait(p, background, now);
        if wait > 0.0 {
            return wait;
        }
        if let Some(rate) = self.rate(p) {
            let tokens = self.tokens(p, background, rate, now);
            self.buckets
                .insert((ceiling(p), background), ((tokens - 1.0).max(0.0), now));
        }
        0.0
    }

    /// The provider answered 429.
    pub(crate) fn slowed(&mut self, p: &ProviderConfig, now: f64) {
        let rate = self.rate(p).unwrap_or(START_RPM);
        let learned = self.learned.entry(ceiling(p)).or_insert(Learned {
            rate,
            ok: 0,
            cut_at: 0.0,
        });
        learned.ok = 0;
        if now - learned.cut_at < DOWN_GAP_SECS {
            return;
        }
        learned.cut_at = now;
        learned.rate = (rate * 0.5).max(FLOOR_RPM);
        // One call stays allowed; the ones after it come at the lower rate.
        for background in [false, true] {
            if let Some(bucket) = self.buckets.get_mut(&(ceiling(p), background)) {
                bucket.0 = bucket.0.min(1.0);
            }
        }
    }

    /// The provider answered. Raises a learned rate, never above his `rpm`.
    pub(crate) fn served(&mut self, p: &ProviderConfig) {
        let Some(learned) = self.learned.get_mut(&ceiling(p)) else {
            return;
        };
        learned.ok += 1;
        if learned.ok < OK_STREAK {
            return;
        }
        learned.ok = 0;
        learned.rate = (learned.rate * 1.25).max(learned.rate + 1.0);
        if p.rpm > 0 {
            learned.rate = learned.rate.min(f64::from(p.rpm));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(url: &str, rpm: u32) -> ProviderConfig {
        ProviderConfig {
            name: "p".into(),
            base_url: url.into(),
            rpm,
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn a_bucket_empties_at_the_set_rate_and_refills() {
        let p = provider("https://api.example.com/v1", 2);
        let mut pacer = Pacer::default();
        assert_eq!(pacer.take(&p, false, 100.0), 0.0);
        assert_eq!(pacer.take(&p, false, 100.0), 0.0);
        assert_eq!(pacer.take(&p, false, 100.0), 30.0);
        // background work has its own bucket
        assert_eq!(pacer.take(&p, true, 100.0), 0.0);
        assert_eq!(pacer.take(&p, false, 130.0), 0.0);
    }

    #[test]
    fn keys_under_one_account_share_its_rate() {
        let mut a = provider("https://api.example.com/v1", 1);
        a.account = "mine".into();
        let mut b = a.clone();
        b.name = "q".into();
        let mut pacer = Pacer::default();
        assert_eq!(pacer.take(&a, false, 100.0), 0.0);
        assert!(pacer.wait(&b, false, 100.0) > 0.0);
    }

    #[test]
    fn a_429_halves_the_rate_once_a_window_and_successes_restore_it() {
        let p = provider("https://api.example.com/v1", 0);
        let mut pacer = Pacer::default();
        pacer.slowed(&p, 1000.0);
        pacer.slowed(&p, 1001.0);
        assert_eq!(pacer.rate(&p), Some(10.0));
        for _ in 0..OK_STREAK {
            pacer.served(&p);
        }
        assert_eq!(pacer.rate(&p), Some(12.5));
    }

    #[test]
    fn a_local_server_is_not_paced() {
        for url in [
            "http://127.0.0.1:8080/v1",
            "http://localhost/v1",
            "http://[::1]:11434/v1",
            "http://192.168.1.4:8000/v1",
        ] {
            assert_eq!(Pacer::default().rate(&provider(url, 0)), None, "{url}");
        }
        assert_eq!(
            Pacer::default().rate(&provider("https://integrate.api.nvidia.com/v1", 0)),
            Some(START_RPM)
        );
    }
}
