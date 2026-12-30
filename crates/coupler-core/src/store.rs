//! The history: every device Coupler has seen, every battery reading that
//! changed and every connect and disconnect, in one SQLite file
//! (`~/.local/state/coupler/history.db`) kept for `history.keep_days`. The
//! daemon writes; the drawer and the CLI read the same file (WAL).
//!
//! 0.1 only records. The forecasts in later releases (time left, charge-by
//! dates, wear) read these tables, so they start from day one. The schema
//! has a version (`PRAGMA user_version`) and grows by migrations.

use crate::headset::Tuning;
use crate::model::Device;
use crate::yard::Change;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;

/// The schema, one migration per version.
const MIGRATIONS: &[&str] = &[
    "
CREATE TABLE devices (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL,
  name        TEXT NOT NULL,
  via         TEXT NOT NULL,
  first_seen  INTEGER NOT NULL,
  last_seen   INTEGER NOT NULL
);
CREATE TABLE readings (
  device    TEXT NOT NULL,
  at        INTEGER NOT NULL,
  percent   INTEGER NOT NULL,
  charging  INTEGER
);
CREATE INDEX readings_device_at ON readings(device, at);
CREATE TABLE events (
  device  TEXT NOT NULL,
  at      INTEGER NOT NULL,
  what    TEXT NOT NULL
);
CREATE INDEX events_at ON events(at);
",
    "
CREATE TABLE alerts (
  device   TEXT PRIMARY KEY,
  at       INTEGER NOT NULL,
  percent  INTEGER NOT NULL
);
",
    "
CREATE TABLE wear_reported (
  device  TEXT PRIMARY KEY,
  at      INTEGER NOT NULL
);
",
    "
CREATE TABLE tuning (
  device    TEXT PRIMARY KEY,
  sidetone  INTEGER,
  eq        INTEGER
);
",
];

pub struct Store {
    conn: Connection,
}

/// One battery reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub at: u64,
    pub percent: u8,
    pub charging: Option<bool>,
}

/// A connect or disconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub device: String,
    pub name: String,
    pub at: u64,
    /// `connected` or `disconnected`.
    pub what: String,
}

impl Store {
    /// Opens (or makes) the history for writing.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            crate::paths::private_dir(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    /// A history kept in memory for this run, when the file cannot be used:
    /// alerts and forecasts still work, and nothing is written.
    pub fn in_memory() -> Result<Store> {
        let store = Store {
            conn: Connection::open_in_memory()?,
        };
        store.migrate()?;
        Ok(store)
    }

    /// Opens the history to read, or `None` when there is none yet.
    pub fn open_read(path: &Path) -> Result<Option<Store>> {
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            return Ok(None);
        }
        Ok(Some(Store { conn }))
    }

    fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version.max(0) as usize) {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i as i64 + 1)?;
            tx.commit()?;
        }
        Ok(())
    }

    fn seen(&self, d: &Device, now: u64) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO devices (id, kind, name, via, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   kind = excluded.kind, name = excluded.name, via = excluded.via,
                   last_seen = excluded.last_seen",
            )?
            .execute(params![
                d.id,
                d.kind.as_str(),
                d.name,
                d.via.as_str(),
                now as i64
            ])?;
        Ok(())
    }

    /// Writes what a refresh changed. A device seen for the first time
    /// since the daemon started has a reading but no event; the lights' on
    /// and off are not connections and are not kept.
    pub fn record(&self, changes: &[Change], now: u64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for c in changes {
            let d = &c.device;
            if d.kind == crate::model::Kind::Lights {
                continue;
            }
            self.seen(d, now)?;
            if c.connection && !c.first {
                tx.prepare_cached("INSERT INTO events (device, at, what) VALUES (?1, ?2, ?3)")?
                    .execute(params![
                        d.id,
                        now as i64,
                        if d.connected {
                            "connected"
                        } else {
                            "disconnected"
                        }
                    ])?;
            }
            if let Some(p) = d.battery_percent
                && (c.battery || c.connection)
            {
                tx.prepare_cached(
                    "INSERT INTO readings (device, at, percent, charging) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![d.id, now as i64, p, d.charging])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Drops readings and events older than `before`.
    pub fn prune(&self, before: u64) -> Result<usize> {
        let a = self
            .conn
            .execute("DELETE FROM readings WHERE at < ?1", params![before as i64])?;
        let b = self
            .conn
            .execute("DELETE FROM events WHERE at < ?1", params![before as i64])?;
        Ok(a + b)
    }

    /// A device's readings since `since`, oldest first.
    pub fn readings(&self, device: &str, since: u64) -> Result<Vec<Reading>> {
        let mut st = self.conn.prepare_cached(
            "SELECT at, percent, charging FROM readings WHERE device = ?1 AND at >= ?2 ORDER BY at",
        )?;
        let rows = st.query_map(params![device, since as i64], |r| {
            Ok(Reading {
                at: r.get::<_, i64>(0)? as u64,
                percent: r.get(1)?,
                charging: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The percent a device alerted at this discharge, if it did.
    pub fn alerted(&self, device: &str) -> Result<Option<u8>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .prepare_cached("SELECT percent FROM alerts WHERE device = ?1")?
            .query_row(params![device], |r| r.get(0))
            .optional()?)
    }

    /// Remembers an alert, or forgets it (`None`: it charged).
    pub fn set_alerted(&self, device: &str, alert: Option<(u64, u8)>) -> Result<()> {
        match alert {
            Some((at, percent)) => self.conn.execute(
                "INSERT OR REPLACE INTO alerts (device, at, percent) VALUES (?1, ?2, ?3)",
                params![device, at as i64, percent],
            )?,
            None => self
                .conn
                .execute("DELETE FROM alerts WHERE device = ?1", params![device])?,
        };
        Ok(())
    }

    /// Whether a device's wear was reported already.
    pub fn wear_reported(&self, device: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM wear_reported WHERE device = ?1")?
            .exists(params![device])?)
    }

    pub fn set_wear_reported(&self, device: &str, at: u64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO wear_reported (device, at) VALUES (?1, ?2)",
            params![device, at as i64],
        )?;
        Ok(())
    }

    /// The sidetone and EQ preset last set on a headset.
    pub fn tuning(&self, device: &str) -> Result<Tuning> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .prepare_cached("SELECT sidetone, eq FROM tuning WHERE device = ?1")?
            .query_row(params![device], |r| {
                Ok(Tuning {
                    sidetone: r.get(0)?,
                    eq: r.get(1)?,
                })
            })
            .optional()?
            .unwrap_or_default()
            .valid())
    }

    pub fn set_tuning(&self, device: &str, t: Tuning) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO tuning (device, sidetone, eq) VALUES (?1, ?2, ?3)",
            params![device, t.sidetone, t.eq],
        )?;
        Ok(())
    }

    /// A device's wear over the last months, if it is wearing.
    pub fn wear(&self, device: &str, now: u64) -> Result<Option<crate::forecast::Wear>> {
        let since = now.saturating_sub(crate::forecast::WEAR_SPAN_MS);
        Ok(crate::forecast::wear(&self.readings(device, since)?, now))
    }

    /// Every device the history has seen.
    pub fn device_ids(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT id FROM devices ORDER BY id")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Last known display name for every device in the history.
    pub fn device_names(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut st = self.conn.prepare_cached("SELECT id, name FROM devices")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A device's drain, fit from its readings over the last weeks.
    pub fn drain(&self, device: &str, now: u64) -> Result<Option<crate::forecast::Drain>> {
        let since = now.saturating_sub(crate::forecast::WINDOW_MS);
        Ok(crate::forecast::fit(
            &self.readings(device, since)?,
            &self.away(device, since)?,
        ))
    }

    /// When a device was disconnected since `since`, oldest first.
    fn away(&self, device: &str, since: u64) -> Result<Vec<(u64, u64)>> {
        let mut out = vec![];
        // The first thing known being a connect means it was away until then.
        let mut from = None;
        let mut first = true;
        for e in self
            .events_for(device, since, usize::MAX >> 1)?
            .iter()
            .rev()
        {
            if e.what == "disconnected" {
                from.get_or_insert(e.at);
            } else if let Some(f) = from.take().or(first.then_some(0)) {
                out.push((f, e.at));
            }
            first = false;
        }
        Ok(out)
    }

    /// Connects and disconnects, newest first.
    pub fn events(&self, since: u64, limit: usize) -> Result<Vec<Event>> {
        let mut st = self.conn.prepare_cached(
            "SELECT e.device, COALESCE(d.name, e.device), e.at, e.what
             FROM events e LEFT JOIN devices d ON d.id = e.device
             WHERE e.at >= ?1 ORDER BY e.at DESC, e.rowid DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![since as i64, limit as i64], |r| {
            Ok(Event {
                device: r.get(0)?,
                name: r.get(1)?,
                at: r.get::<_, i64>(2)? as u64,
                what: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Connects and disconnects for one device id, newest first.
    pub fn events_for(&self, device: &str, since: u64, limit: usize) -> Result<Vec<Event>> {
        let mut st = self.conn.prepare_cached(
            "SELECT e.device, COALESCE(d.name, e.device), e.at, e.what
             FROM events e LEFT JOIN devices d ON d.id = e.device
             WHERE e.device = ?1 AND e.at >= ?2 ORDER BY e.at DESC, e.rowid DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![device, since as i64, limit as i64], |r| {
            Ok(Event {
                device: r.get(0)?,
                name: r.get(1)?,
                at: r.get::<_, i64>(2)? as u64,
                what: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Via};

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("coupler-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn change(connected: bool, percent: Option<u8>, connection: bool, battery: bool) -> Change {
        Change {
            device: Device {
                id: "bt:aa".into(),
                kind: Kind::Mouse,
                name: "Mouse".into(),
                connected,
                battery_percent: percent,
                charging: Some(false),
                via: Via::Bluetooth,
                ..Default::default()
            },
            connection,
            battery,
            first: false,
            removed: false,
        }
    }

    #[test]
    fn records_and_reads() {
        let d = dir("rw");
        let path = d.join("history.db");
        assert!(Store::open_read(&path).unwrap().is_none());
        let s = Store::open(&path).unwrap();
        let mut first = change(true, Some(85), true, false);
        first.first = true;
        s.record(&[first], 500).unwrap();
        s.record(&[change(true, Some(85), true, false)], 1000)
            .unwrap();
        s.record(&[change(true, Some(80), false, true)], 2000)
            .unwrap();
        s.record(&[change(false, None, true, false)], 3000).unwrap();
        let r = Store::open_read(&path).unwrap().unwrap();
        let readings = r.readings("bt:aa", 0).unwrap();
        assert_eq!(
            readings
                .iter()
                .map(|x| (x.at, x.percent))
                .collect::<Vec<_>>(),
            vec![(500, 85), (1000, 85), (2000, 80)]
        );
        let ev = r.events(0, 10).unwrap();
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].what, "disconnected");
        assert_eq!(ev[0].name, "Mouse");
        assert_eq!(r.events_for("bt:aa", 0, 10).unwrap().len(), 2);
        assert!(r.events_for("bt:other", 0, 10).unwrap().is_empty());
        assert_eq!(s.prune(2500).unwrap(), 4);
        assert_eq!(r.readings("bt:aa", 0).unwrap().len(), 0);
        // Reopening keeps the schema.
        drop(s);
        Store::open(&path).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn alerts_survive_a_restart() {
        let d = dir("alerts");
        let path = d.join("h.db");
        let s = Store::open(&path).unwrap();
        assert_eq!(s.alerted("bt:aa").unwrap(), None);
        s.set_alerted("bt:aa", Some((5, 24))).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.alerted("bt:aa").unwrap(), Some(24));
        s.set_alerted("bt:aa", None).unwrap();
        assert_eq!(s.alerted("bt:aa").unwrap(), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tuning_survives_a_restart() {
        let d = dir("tuning");
        let path = d.join("h.db");
        let s = Store::open(&path).unwrap();
        assert_eq!(s.tuning("hid:x").unwrap(), Tuning::default());
        let t = Tuning {
            sidetone: Some(64),
            eq: None,
        };
        s.set_tuning("hid:x", t).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.tuning("hid:x").unwrap(), t);
        // Out of range in the file is unknown, never shown or sent.
        s.set_tuning(
            "hid:x",
            Tuning {
                sidetone: Some(200),
                eq: Some(9),
            },
        )
        .unwrap();
        assert_eq!(s.tuning("hid:x").unwrap(), Tuning::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lights_are_not_history() {
        let d = dir("lights");
        let s = Store::open(&d.join("h.db")).unwrap();
        let mut c = change(true, None, true, false);
        c.device.kind = Kind::Lights;
        s.record(&[c], 1).unwrap();
        assert!(s.events(0, 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
