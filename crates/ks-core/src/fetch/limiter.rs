//! The persistent per-host rate limiter. All times are Unix milliseconds passed in by the caller, so tests run on a
//! fake clock. State lives in a JSON file under the discovery directory and survives between runs: a run that
//! stops on a backoff or a cap leaves the host blocked until the stated time.
use crate::discovery::config::RateConfig;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub type Ms = i64;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostState {
    /// Earliest time the next request may start (last start + min interval + jitter).
    #[serde(default)]
    pub next_at: Ms,
    /// Start times of requests in the last 24 h.
    #[serde(default)]
    pub requests: Vec<Ms>,
    /// No request before this time (backoff after a throttle).
    #[serde(default)]
    pub blocked_until: Ms,
    /// Throttles in a row.
    #[serde(default)]
    pub throttles: u32,
    /// Why the last run stopped working on this host (cleared by the next normal answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<HostStop>,
}

/// A per-host stop: the run left this host's rows pending and went on with other hosts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostStop {
    pub at: Ms,
    /// `deferred` (robots.txt or the network failed), `blocked` (throttled again and again), `rate_stop` (a cap or a
    /// backoff longer than the run may wait)
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Limiter {
    #[serde(default)]
    pub hosts: BTreeMap<String, HostState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Interval,
    Backoff,
    HourCap,
    DayCap,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::Interval => "interval",
            Why::Backoff => "backoff",
            Why::HourCap => "hourly_cap",
            Why::DayCap => "daily_cap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Go,
    /// Not before this time.
    Wait(Ms, Why),
}

const HOUR_MS: Ms = 3_600_000;
const DAY_MS: Ms = 86_400_000;

fn ms(secs: f64) -> Ms {
    (secs * 1000.0).round() as Ms
}

impl Limiter {
    /// May `host` be requested at `now`? When not, the earliest time and the reason (the longest wait wins).
    pub fn check(&self, host: &str, now: Ms, cfg: &RateConfig) -> Verdict {
        let Some(h) = self.hosts.get(host) else { return Verdict::Go };
        let mut worst: Option<(Ms, Why)> = None;
        let mut note = |t: Ms, w: Why| {
            if t > now && worst.is_none_or(|(b, _)| t > b) {
                worst = Some((t, w));
            }
        };
        note(h.next_at, Why::Interval);
        note(h.blocked_until, Why::Backoff);
        let in_hour: Vec<Ms> = h.requests.iter().copied().filter(|&t| t > now - HOUR_MS).collect();
        if in_hour.len() >= cfg.per_hour as usize {
            // the request that must leave the window for a slot to open
            let k = in_hour.len() - cfg.per_hour as usize;
            note(in_hour[k] + HOUR_MS, Why::HourCap);
        }
        let in_day: Vec<Ms> = h.requests.iter().copied().filter(|&t| t > now - DAY_MS).collect();
        if in_day.len() >= cfg.per_day as usize {
            let k = in_day.len() - cfg.per_day as usize;
            note(in_day[k] + DAY_MS, Why::DayCap);
        }
        match worst {
            Some((t, w)) => Verdict::Wait(t, w),
            None => Verdict::Go,
        }
    }

    /// A request to `host` starts at `now`; the next may start after the interval plus `jitter_ms`.
    pub fn record_request(&mut self, host: &str, now: Ms, jitter_ms: Ms, cfg: &RateConfig) {
        let h = self.hosts.entry(host.to_string()).or_default();
        h.requests.retain(|&t| t > now - DAY_MS);
        h.requests.push(now);
        h.requests.sort_unstable();
        h.next_at = now + ms(cfg.min_interval_secs) + jitter_ms.max(0);
    }

    /// A 429/403/challenge at `now`. Returns the time before which `host` is not requested again.
    pub fn record_throttle(&mut self, host: &str, now: Ms, cfg: &RateConfig) -> Ms {
        let h = self.hosts.entry(host.to_string()).or_default();
        let secs = (cfg.backoff_base_secs * 2f64.powi(h.throttles.min(30) as i32)).min(cfg.backoff_max_secs);
        h.throttles += 1;
        h.blocked_until = now + ms(secs);
        h.blocked_until
    }

    /// Undo a clock that jumped forward and came back: request times in the future are dropped, and `next_at` and
    /// `blocked_until` are clamped to the most this config could have set from `now` (one interval plus jitter, the
    /// longest backoff). The clamp is stored, so it expires like any wait. Returns whether anything changed.
    pub fn repair(&mut self, host: &str, now: Ms, cfg: &RateConfig) -> bool {
        let Some(h) = self.hosts.get_mut(host) else { return false };
        let before = (h.requests.len(), h.next_at, h.blocked_until);
        h.requests.retain(|&t| t <= now);
        h.next_at = h.next_at.min(now + ms(cfg.min_interval_secs) + ms(cfg.jitter_secs));
        h.blocked_until = h.blocked_until.min(now + ms(cfg.backoff_max_secs));
        before != (h.requests.len(), h.next_at, h.blocked_until)
    }

    /// A normal answer: the run of throttles ends.
    pub fn record_ok(&mut self, host: &str) {
        if let Some(h) = self.hosts.get_mut(host) {
            h.throttles = 0;
            h.stop = None;
        }
    }

    /// Remember why a run stopped working on `host`.
    pub fn record_stop(&mut self, host: &str, stop: HostStop) {
        self.hosts.entry(host.to_string()).or_default().stop = Some(stop);
    }

    /// A missing file is an empty state; a damaged one is an error (resetting it would forget a backoff).
    pub fn load(path: &Path) -> Result<Limiter> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| Error::msg(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Limiter::default()),
            Err(e) => Err(Error::msg(format!("{}: {e}", path.display()))),
        }
    }

    /// Written to a temporary file, synced, and renamed (then the directory is synced), so neither a kill nor a power
    /// loss leaves half a state or an empty file.
    pub fn save(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        let tmp = path.with_extension("json.tmp");
        let io = |e: std::io::Error| Error::msg(format!("{}: {e}", path.display()));
        let mut f = std::fs::File::create(&tmp).map_err(io)?;
        f.write_all(&serde_json::to_vec_pretty(self).expect("state serializes")).map_err(io)?;
        f.sync_all().map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)?;
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(io)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: Ms = 1000;
    fn cfg() -> RateConfig {
        RateConfig { min_interval_secs: 5.0, jitter_secs: 3.0, per_hour: 3, per_day: 5, backoff_base_secs: 60.0, backoff_max_secs: 200.0, max_throttles: 2, max_wait_secs: 120.0 }
    }

    #[test]
    fn times_left_in_the_future_by_a_clock_jump_are_clamped_once_and_then_expire() {
        let year: Ms = 365 * 86_400 * S;
        let now: Ms = 1_800_000_000 * S;
        let mut l = Limiter::default();
        l.hosts.insert("h".into(), HostState { next_at: now + year, requests: vec![now + year; 5], blocked_until: now + year, throttles: 2, stop: None });
        assert!(l.repair("h", now, &cfg()), "something was clamped");
        let h = &l.hosts["h"];
        assert!(h.requests.is_empty(), "requests from the future do not fill the caps");
        assert_eq!((h.next_at, h.blocked_until), (now + 8 * S, now + 200 * S), "at most one interval plus jitter, one longest backoff");
        assert!(!l.repair("h", now + 100 * S, &cfg()), "a clamped time is not pushed forward again");
        assert_eq!(l.check("h", now + 201 * S, &cfg()), Verdict::Go, "and it expires");
        // ordinary state is left alone
        let mut ok = Limiter::default();
        ok.record_request("h", now, 0, &cfg());
        ok.record_throttle("h", now, &cfg());
        assert!(!ok.repair("h", now, &cfg()));
    }

    #[test]
    fn a_new_host_may_go_then_waits_the_interval_plus_jitter() {
        let mut l = Limiter::default();
        assert_eq!(l.check("a.com", 0, &cfg()), Verdict::Go);
        l.record_request("a.com", 10 * S, 2 * S, &cfg());
        assert_eq!(l.check("a.com", 11 * S, &cfg()), Verdict::Wait(17 * S, Why::Interval));
        assert_eq!(l.check("a.com", 17 * S, &cfg()), Verdict::Go);
        assert_eq!(l.check("b.com", 11 * S, &cfg()), Verdict::Go, "hosts are independent");
    }

    #[test]
    fn the_hourly_cap_blocks_until_the_oldest_request_leaves_the_hour() {
        let mut l = Limiter::default();
        let c = RateConfig { min_interval_secs: 0.0, jitter_secs: 0.0, ..cfg() };
        for t in [0, 100, 200] {
            l.record_request("a.com", t * S, 0, &c);
        }
        assert_eq!(l.check("a.com", 300 * S, &c), Verdict::Wait(3600 * S, Why::HourCap));
        assert_eq!(l.check("a.com", 3600 * S, &c), Verdict::Go, "only two requests are left in the hour");
    }

    #[test]
    fn the_daily_cap_blocks_until_the_oldest_request_leaves_the_day() {
        let mut l = Limiter::default();
        let c = RateConfig { min_interval_secs: 0.0, jitter_secs: 0.0, per_hour: 100, ..cfg() };
        for t in [0, 4000, 8000, 12000, 16000] {
            l.record_request("a.com", t * S, 0, &c);
        }
        assert_eq!(l.check("a.com", 20000 * S, &c), Verdict::Wait(86_400 * S, Why::DayCap));
        assert_eq!(l.check("a.com", 86_401 * S, &c), Verdict::Go);
    }

    #[test]
    fn throttles_back_off_exponentially_to_the_bound_and_success_resets() {
        let mut l = Limiter::default();
        let c = cfg();
        assert_eq!(l.record_throttle("a.com", 0, &c), 60 * S);
        assert_eq!(l.check("a.com", 10 * S, &c), Verdict::Wait(60 * S, Why::Backoff));
        assert_eq!(l.record_throttle("a.com", 60 * S, &c), 60 * S + 120 * S);
        assert_eq!(l.record_throttle("a.com", 200 * S, &c), 200 * S + 200 * S, "bounded by backoff_max_secs");
        assert_eq!(l.hosts["a.com"].throttles, 3);
        l.record_ok("a.com");
        assert_eq!(l.hosts["a.com"].throttles, 0);
    }

    #[test]
    fn the_state_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("ks-limiter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("collect-state.json");
        assert!(Limiter::load(&p).unwrap().hosts.is_empty(), "a missing file is an empty state");
        let mut l = Limiter::default();
        l.record_request("a.com", 10 * S, 0, &cfg());
        l.record_throttle("a.com", 11 * S, &cfg());
        l.save(&p).unwrap();
        let back = Limiter::load(&p).unwrap();
        assert_eq!(back.hosts, l.hosts);
        std::fs::write(&p, "{broken").unwrap();
        assert!(Limiter::load(&p).is_err(), "a damaged state is an error, never reset silently");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
