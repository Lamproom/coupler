//! Time left: each device's own drain, fit from its battery history over
//! weeks rather than the last few readings.
//!
//! Batteries report in steps (the MX Master 3S in 5%, the headset in
//! eighths), so a reading says little about when the level was entered.
//! What is exact is the moment a lower step first shows. The fit takes,
//! for each discharge (a run of readings that ends at a charge or a rise),
//! the time between its first and last step down and the percent dropped
//! between them, and divides the sums: longer discharges weigh more, and a
//! discharge with a single step adds nothing.

use crate::store::Reading;

/// How far back the fit reads.
pub const WINDOW_MS: u64 = 8 * 7 * 86_400_000;
/// The least it fits from: percent dropped across every discharge.
const MIN_DROP: f64 = 10.0;
/// ... and hours of discharge.
const MIN_HOURS: f64 = 24.0;
/// ... and hours connected, for the drain in use.
const MIN_HOURS_IN_USE: f64 = 2.0;

/// A device's drain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drain {
    /// Percent per hour, above zero.
    pub per_hour: f64,
    /// Hours of discharge the fit saw.
    pub hours: f64,
    /// Percent per hour counting only the time it was connected, when the
    /// history says enough about that.
    pub in_use_per_hour: Option<f64>,
}

impl Drain {
    /// Hours until `percent` runs down to `to`.
    pub fn hours_left(&self, percent: u8, to: u8) -> f64 {
        (percent.saturating_sub(to)) as f64 / self.per_hour
    }

    /// Hours of use until `percent` runs down to `to`: what a headset that
    /// spends most of the day switched off has left on a call.
    pub fn hours_in_use(&self, percent: u8, to: u8) -> Option<f64> {
        self.in_use_per_hour
            .map(|r| (percent.saturating_sub(to)) as f64 / r)
    }
}

/// Fits the drain from readings, oldest first. `None` until there is
/// enough history: at least 10% dropped over at least a day of discharge.
///
/// `away` is when the device was disconnected (from, to), oldest first: the
/// same drop over the rest of the time is the drain in use.
pub fn fit(readings: &[Reading], away: &[(u64, u64)]) -> Option<Drain> {
    let (mut drop, mut ms, mut away_ms) = (0.0f64, 0u64, 0u64);
    // The current discharge: its first step down (at, percent), and the
    // last level and step.
    let mut first: Option<(u64, u8)> = None;
    let mut last: Option<(u64, u8)> = None;
    let mut level: Option<u8> = None;
    let mut close = |first: &mut Option<(u64, u8)>, last: &mut Option<(u64, u8)>| {
        if let (Some((t0, p0)), Some((t1, p1))) = (*first, *last)
            && t1 > t0
            && p0 > p1
        {
            drop += (p0 - p1) as f64;
            ms += t1 - t0;
            away_ms += away
                .iter()
                .map(|&(from, to)| to.min(t1).saturating_sub(from.max(t0)))
                .sum::<u64>();
        }
        *first = None;
        *last = None;
    };
    for r in readings {
        if r.charging == Some(true) {
            close(&mut first, &mut last);
            level = None;
            continue;
        }
        match level {
            Some(l) if r.percent < l => {
                if first.is_none() {
                    first = Some((r.at, r.percent));
                }
                last = Some((r.at, r.percent));
            }
            // Charged while nobody looked (or the reading wobbled up): a
            // new discharge.
            Some(l) if r.percent > l => close(&mut first, &mut last),
            _ => {}
        }
        level = Some(r.percent);
    }
    close(&mut first, &mut last);
    let hours = ms as f64 / 3_600_000.0;
    let in_use = ms.saturating_sub(away_ms) as f64 / 3_600_000.0;
    (drop >= MIN_DROP && hours >= MIN_HOURS).then_some(Drain {
        per_hour: drop / hours,
        hours,
        in_use_per_hour: (in_use >= MIN_HOURS_IN_USE).then_some(drop / in_use),
    })
}

/// Hours a full charge takes, averaged over the charges in `readings`:
/// from the first reading that says charging to the first that says it
/// stopped (or reached 100%), over the percent gained. `None` without a
/// charge of at least 20%.
pub fn charge_hours(readings: &[Reading]) -> Option<f64> {
    let (mut gained, mut ms) = (0.0f64, 0u64);
    let mut start: Option<Reading> = None;
    for r in readings {
        match (start, r.charging == Some(true)) {
            (None, true) => start = Some(*r),
            (Some(s), charging) if !charging || r.percent >= 100 => {
                if r.percent > s.percent && r.at > s.at {
                    gained += (r.percent - s.percent) as f64;
                    ms += r.at - s.at;
                }
                start = None;
            }
            _ => {}
        }
    }
    (gained >= 20.0).then_some(ms as f64 / 3_600_000.0 * 100.0 / gained)
}

/// A battery that is wearing: it drains faster and charges slower than it
/// did months ago, both by at least a fifth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wear {
    /// Percent per day, then and now.
    pub drain_then: f64,
    pub drain_now: f64,
    /// Hours for a full charge, then and now.
    pub charge_then: f64,
    pub charge_now: f64,
}

/// How far back wear looks, and how long each end of it is.
pub const WEAR_SPAN_MS: u64 = 180 * 86_400_000;
const WEAR_END_MS: u64 = 60 * 86_400_000;

/// Compares the first and last 60 days of the last 180: wear when drain
/// per day and charge time both climbed by a fifth.
pub fn wear(readings: &[Reading], now: u64) -> Option<Wear> {
    let from = now.saturating_sub(WEAR_SPAN_MS);
    let then: Vec<Reading> = readings
        .iter()
        .filter(|r| r.at >= from && r.at < from + WEAR_END_MS)
        .copied()
        .collect();
    let recent: Vec<Reading> = readings
        .iter()
        .filter(|r| r.at >= now.saturating_sub(WEAR_END_MS))
        .copied()
        .collect();
    let w = Wear {
        drain_then: fit(&then, &[])?.per_hour * 24.0,
        drain_now: fit(&recent, &[])?.per_hour * 24.0,
        charge_then: charge_hours(&then)?,
        charge_now: charge_hours(&recent)?,
    };
    (w.drain_now >= w.drain_then * 1.2 && w.charge_now >= w.charge_then * 1.2).then_some(w)
}

/// `40 minutes`, `5 hours`, `3 days`: how long, in the largest unit that
/// reads naturally.
pub fn words(hours: f64) -> String {
    if hours < 1.0 {
        let m = (hours * 60.0).round().max(1.0) as u64;
        return format!("{m} minute{}", if m == 1 { "" } else { "s" });
    }
    if hours < 48.0 {
        let h = hours.round() as u64;
        return format!("{h} hour{}", if h == 1 { "" } else { "s" });
    }
    let d = (hours / 24.0).round() as u64;
    format!("{d} days")
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;

    fn r(hour: u64, percent: u8, charging: Option<bool>) -> Reading {
        Reading {
            at: hour * H,
            percent,
            charging,
        }
    }

    #[test]
    fn steps_not_points() {
        // 5% steps every 40 hours: 0.125% an hour, whatever the reconnects
        // in between say.
        let mut rs = vec![r(0, 90, Some(false))];
        for i in 1..=4u64 {
            let p = 90 - 5 * i as u8;
            rs.push(r(i * 40, p, None));
            rs.push(r(i * 40 + 20, p, Some(false)));
        }
        let d = fit(&rs, &[]).unwrap();
        assert!((d.per_hour - 0.125).abs() < 1e-9, "{d:?}");
        assert_eq!(d.hours, 120.0);
        assert!((d.hours_left(70, 0) - 560.0).abs() < 1e-6);
        assert!((d.hours_left(70, 10) - 480.0).abs() < 1e-6);
    }

    /// Six hours of use a day: the headset drops 40% over 24 hours of use,
    /// not over the four days they were spread across.
    #[test]
    fn time_switched_off_is_not_use() {
        let mut rs = vec![r(0, 100, Some(false))];
        let mut away = vec![];
        for day in 0..5u64 {
            rs.push(r(day * 24, 90 - 10 * day as u8, Some(false)));
            away.push(((day * 24 + 6) * H, (day * 24 + 24) * H));
        }
        let d = fit(&rs, &away).unwrap();
        assert!((d.per_hour - 40.0 / 96.0).abs() < 1e-9, "{d:?}");
        assert!((d.in_use_per_hour.unwrap() - 40.0 / 24.0).abs() < 1e-9);
        assert!((d.hours_in_use(50, 0).unwrap() - 30.0).abs() < 1e-6);
        // Hardly connected at all: no drain in use to trust.
        assert_eq!(fit(&rs, &[(0, 200 * H)]).unwrap().in_use_per_hour, None);
    }

    #[test]
    fn discharges_add_and_charges_split() {
        let rs = vec![
            // Discharge 1: 100 to 80 over 20 hours of steps (90 at 10h).
            r(0, 100, Some(false)),
            r(10, 90, Some(false)),
            r(30, 80, Some(false)),
            // Charging, then a discharge from the top.
            r(31, 85, Some(true)),
            r(33, 100, Some(false)),
            r(40, 95, Some(false)),
            r(50, 90, Some(false)),
            // A rise with no charge seen: a third discharge.
            r(60, 100, Some(false)),
            r(70, 90, Some(false)),
        ];
        let d = fit(&rs, &[]).unwrap();
        // (10 + 5) percent over (20 + 10) hours; the third has one step.
        assert!((d.per_hour - 0.5).abs() < 1e-9, "{d:?}");
        assert_eq!(d.hours, 30.0);
    }

    #[test]
    fn too_little_history() {
        assert!(fit(&[], &[]).is_none());
        // One step: no span to measure.
        assert!(fit(&[r(0, 85, None), r(70, 80, None)], &[]).is_none());
        // Enough drop, not a day of it.
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(10, 80, None)], &[]).is_none());
        // A day, not enough drop.
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(40, 90, None)], &[]).is_none());
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(40, 85, None)], &[]).is_some());
    }

    #[test]
    fn charges_and_wear() {
        // 20 to 100 in 2 hours: 2.5 hours a full charge.
        let rs = vec![
            r(0, 20, Some(true)),
            r(1, 60, Some(true)),
            r(2, 100, Some(true)),
            r(3, 100, Some(false)),
        ];
        assert!((charge_hours(&rs).unwrap() - 2.5).abs() < 1e-9);
        assert!(charge_hours(&rs[..2]).is_none());
        // A month of use 180 days ago, and one now that drains and
        // charges 50% slower.
        let day = 24;
        let month = |start: u64, step_hours: u64, charge_hours: u64| {
            let mut v = vec![r(start, 100, Some(false))];
            for i in 1..=8u64 {
                v.push(r(start + i * step_hours, 100 - 10 * i as u8, Some(false)));
            }
            let c = start + 9 * step_hours;
            v.push(r(c, 20, Some(true)));
            v.push(r(c + charge_hours, 100, Some(false)));
            v
        };
        let now_h = 200 * day;
        let mut rs = month(now_h - 175 * day, 48, 2);
        rs.extend(month(now_h - 40 * day, 32, 3));
        let w = wear(&rs, now_h * H).unwrap();
        assert!((w.drain_then - 5.0).abs() < 1e-9, "{w:?}");
        assert!((w.drain_now - 7.5).abs() < 1e-9, "{w:?}");
        assert!(w.charge_now > w.charge_then);
        // Same pace now: no wear.
        let mut rs = month(now_h - 175 * day, 48, 2);
        rs.extend(month(now_h - 40 * day, 48, 2));
        assert!(wear(&rs, now_h * H).is_none());
    }

    #[test]
    fn words_read_naturally() {
        assert_eq!(words(0.2), "12 minutes");
        assert_eq!(words(0.001), "1 minute");
        assert_eq!(words(1.2), "1 hour");
        assert_eq!(words(30.0), "30 hours");
        assert_eq!(words(24.0 * 19.4), "19 days");
    }
}
