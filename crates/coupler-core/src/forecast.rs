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

/// A device's drain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drain {
    /// Percent per hour, above zero.
    pub per_hour: f64,
    /// Hours of discharge the fit saw.
    pub hours: f64,
}

impl Drain {
    /// Hours until `percent` runs down to `to`.
    pub fn hours_left(&self, percent: u8, to: u8) -> f64 {
        (percent.saturating_sub(to)) as f64 / self.per_hour
    }
}

/// Fits the drain from readings, oldest first. `None` until there is
/// enough history: at least 10% dropped over at least a day of discharge.
pub fn fit(readings: &[Reading]) -> Option<Drain> {
    let (mut drop, mut ms) = (0.0f64, 0u64);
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
    (drop >= MIN_DROP && hours >= MIN_HOURS).then(|| Drain {
        per_hour: drop / hours,
        hours,
    })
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
        let d = fit(&rs).unwrap();
        assert!((d.per_hour - 0.125).abs() < 1e-9, "{d:?}");
        assert_eq!(d.hours, 120.0);
        assert!((d.hours_left(70, 0) - 560.0).abs() < 1e-6);
        assert!((d.hours_left(70, 10) - 480.0).abs() < 1e-6);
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
        let d = fit(&rs).unwrap();
        // (10 + 5) percent over (20 + 10) hours; the third has one step.
        assert!((d.per_hour - 0.5).abs() < 1e-9, "{d:?}");
        assert_eq!(d.hours, 30.0);
    }

    #[test]
    fn too_little_history() {
        assert!(fit(&[]).is_none());
        // One step: no span to measure.
        assert!(fit(&[r(0, 85, None), r(70, 80, None)]).is_none());
        // Enough drop, not a day of it.
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(10, 80, None)]).is_none());
        // A day, not enough drop.
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(40, 90, None)]).is_none());
        assert!(fit(&[r(0, 100, None), r(1, 95, None), r(40, 85, None)]).is_some());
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
