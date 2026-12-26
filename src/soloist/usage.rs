//! Estimates the encoded audio played, including cache hits. Soloist does
//! not expose transferred bytes. Never persist song IDs or listening events.
use crate::paths::AppDirs;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Default, Serialize, Deserialize)]
struct Totals {
    days: BTreeMap<String, u64>,
    total: u64,
    #[serde(skip)]
    session: u64,
}

impl Totals {
    fn add(&mut self, day: Date, bytes: u64) {
        self.session = self.session.saturating_add(bytes);
        self.total = self.total.saturating_add(bytes);
        let day_bytes = self.days.entry(day.to_string()).or_default();
        *day_bytes = day_bytes.saturating_add(bytes);
        // The current calendar month and last seven days fit in 31 dates.
        while self.days.len() > 31 {
            self.days.pop_first();
        }
    }

    fn periods(&self, today: Date) -> [u64; 5] {
        let start = (0..6).fold(today, |d, _| d.yesterday().unwrap_or(d));
        let sum = |from: Date| {
            self.days
                .range(from.to_string()..=today.to_string())
                .fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes))
        };
        [
            self.session,
            sum(today),
            sum(start),
            sum(today.first_of_month()),
            self.total,
        ]
    }
}

#[derive(Default)]
pub struct Usage {
    accounts: BTreeMap<String, Totals>,
    account: Option<String>,
    key: String,
    previous: Option<(Instant, u32)>,
    dirty: Option<Instant>,
    pub unavailable: bool,
}

impl Usage {
    pub fn load(dirs: &AppDirs) -> Self {
        let mut usage = Self::default();
        match std::fs::read(dirs.state.join("soloist-usage.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(accounts) => usage.accounts = accounts,
                Err(_) => usage.unavailable = true,
            },
            Err(e) => usage.unavailable = e.kind() != std::io::ErrorKind::NotFound,
        }
        usage
    }

    pub fn save(&mut self, dirs: &AppDirs, writer: &fastframe_file::Writer) {
        if self.dirty.is_some()
            && !self.unavailable
            && let Ok(text) = serde_json::to_string_pretty(&self.accounts)
        {
            writer.write(
                &dirs.state.join("soloist-usage.json"),
                text,
                fastframe_file::Access::Default,
            );
            self.dirty = None;
        }
    }

    pub fn changed(&self, account: Option<&str>) -> bool {
        self.account.as_deref() != account
    }

    pub fn due(&self) -> bool {
        self.dirty
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(30))
    }

    pub fn periods(&self) -> [u64; 5] {
        self.accounts.get(&self.key).map_or([0; 5], |totals| {
            totals.periods(jiff::ZonedDateTime::now().date())
        })
    }

    pub fn reset(&mut self, account: &str) {
        self.accounts.remove(&super::account_key(account));
        self.previous = None;
        self.dirty = Some(Instant::now());
    }

    pub fn sample(&mut self, account: Option<&str>, rate: u32, now: Instant) {
        if self.account.as_deref() != account {
            self.account = account.map(str::to_owned);
            self.key = account.map(super::account_key).unwrap_or_default();
            self.previous = None;
        }
        if self.unavailable || account.is_none() || rate == 0 {
            self.previous = None;
            return;
        }
        if let Some((last, previous_rate)) = self.previous {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < Duration::from_secs(1) {
                return;
            }
            // Don't charge for a suspended computer or a stale snapshot.
            if elapsed <= Duration::from_secs(10) {
                let bytes = elapsed.as_micros() * u128::from(previous_rate) / 8_000_000;
                self.accounts
                    .entry(self.key.clone())
                    .or_default()
                    .add(jiff::ZonedDateTime::now().date(), bytes as u64);
                self.dirty.get_or_insert(now);
            }
        }
        self.previous = Some((now, rate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_windows_cross_year_and_keep_lifetime() {
        let mut t = Totals::default();
        for (day, bytes) in [
            ("2025-12-26", 1),
            ("2025-12-27", 2),
            ("2026-01-01", 4),
            ("2026-01-02", 8),
        ] {
            t.add(day.parse().unwrap(), bytes);
        }
        let today = "2026-01-02".parse().unwrap();
        assert_eq!(t.periods(today), [15, 8, 14, 12, 15]);
        let restored: Totals = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(restored.periods(today), [0, 8, 14, 12, 15]);
    }

    #[test]
    fn pause_sleep_switch_and_reset_do_not_add_time() {
        let mut usage = Usage::default();
        let start = Instant::now();
        let t = |s| start + Duration::from_secs(s);
        usage.sample(Some("a"), 160000, t(0));
        usage.sample(Some("a"), 160000, t(2));
        usage.sample(Some("a"), 0, t(3));
        usage.sample(Some("a"), 320000, t(7));
        usage.sample(Some("a"), 320000, t(90));
        assert_eq!(usage.periods()[0], 40000);
        usage.sample(Some("b"), 320000, t(91));
        assert_eq!(usage.periods()[0], 0);
        usage.sample(Some("b"), 320000, t(92));
        assert_eq!(usage.periods()[0], 40000);
        usage.reset("b");
        assert_eq!(usage.periods(), [0; 5]);
        usage.sample(Some("a"), 0, t(95));
        assert_eq!(usage.periods()[4], 40000);
    }
}
