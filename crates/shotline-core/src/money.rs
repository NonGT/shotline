use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use shotline_ledger::{Books, Entry, GlobalLimit, Ledger, Rates, open_reservations};
use shotline_protocol::Rate;

use crate::error::invalid;
use crate::{Error, Job, JobStatus, Money, Project, Result, fsx};

/// `~/.config/shotline/config.toml`: what applies across all films.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub money: Money,
    pub budget: UserBudget,
    pub rates: BTreeMap<String, String>,
    /// Every film's model options, by plugin then model; a film's own win over them.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: crate::project::Params,
    /// The agent's chat model for every film; a film's own `[assistant]` wins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant: Option<crate::ModelRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserBudget {
    /// Across all films, in the user's currency.
    pub per_day: Option<f64>,
}

impl UserConfig {
    pub fn load(user_dir: &Path) -> Result<UserConfig> {
        let path = user_dir.join("config.toml");
        if !path.exists() {
            return Ok(UserConfig::default());
        }
        fsx::read_toml(&path)
    }

    /// Sets the daily limit across all films, leaving the rest of config.toml as it was.
    pub fn set_per_day(user_dir: &Path, per_day: Option<f64>) -> Result<()> {
        if per_day.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return invalid("a budget can't be below zero");
        }
        let path = user_dir.join("config.toml");
        let mut t: toml::Table = if path.exists() {
            fsx::read_toml(&path)?
        } else {
            toml::Table::new()
        };
        let b = t
            .entry("budget")
            .or_insert_with(|| toml::Table::new().into());
        let Some(b) = b.as_table_mut() else {
            return invalid("[budget] in config.toml isn't a table");
        };
        match per_day {
            Some(v) => {
                b.insert("per_day".into(), v.into());
            }
            None => {
                b.remove("per_day");
            }
        }
        if b.is_empty() {
            t.remove("budget");
        }
        fsx::write_toml(&path, &t)
    }

    /// Sets the agent's model for every film, or with None takes it out.
    pub fn set_assistant(user_dir: &Path, to: Option<&crate::ModelRef>) -> Result<()> {
        let path = user_dir.join("config.toml");
        let mut t: toml::Table = if path.exists() {
            fsx::read_toml(&path)?
        } else {
            fsx::mkdir(user_dir)?;
            toml::Table::new()
        };
        match to {
            Some(m) => {
                let v = toml::Value::try_from(m).map_err(|e| Error::Invalid(e.to_string()))?;
                t.insert("assistant".into(), v);
            }
            None => {
                t.remove("assistant");
            }
        }
        fsx::write_toml(&path, &t)
    }

    /// Sets one of a model's options for every film, or with None takes it out, leaving the
    /// rest of config.toml as it was.
    pub fn set_param(
        user_dir: &Path,
        plugin: &str,
        model: &str,
        key: &str,
        value: Option<toml::Value>,
    ) -> Result<()> {
        let path = user_dir.join("config.toml");
        let mut t: toml::Table = if path.exists() {
            fsx::read_toml(&path)?
        } else {
            fsx::mkdir(user_dir)?;
            toml::Table::new()
        };
        crate::project::put_param(&mut t, plugin, model, key, value);
        fsx::write_toml(&path, &t)
    }
}

/// `~/.config/shotline/measured-rates.toml`: what units turned out to cost, worked out from
/// provider balances read before and after jobs. Kept apart from the rates you set and the ones
/// providers publish, and only used for units neither has a rate for.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeasuredRates {
    pub rates: BTreeMap<String, Measured>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    pub currency: String,
    /// Units used and what they cost over every sample, so the rate is the average.
    pub units: f64,
    pub cost: f64,
    pub samples: u32,
    pub updated: jiff::Timestamp,
}

impl Measured {
    pub fn rate(&self) -> f64 {
        self.cost / self.units
    }
}

impl MeasuredRates {
    fn path(user_dir: &Path) -> std::path::PathBuf {
        user_dir.join("measured-rates.toml")
    }

    pub fn load(user_dir: &Path) -> Result<MeasuredRates> {
        let path = Self::path(user_dir);
        if !path.exists() {
            return Ok(MeasuredRates::default());
        }
        fsx::read_toml(&path)
    }

    /// Adds a sample: `units` of `unit` cost `cost` in `currency`. A sample far off the rate so
    /// far is more likely another job or the website spending at the same time, so it's left out
    /// and `false` returned.
    pub fn add(
        user_dir: &Path,
        unit: &str,
        units: f64,
        cost: f64,
        currency: &str,
        now: jiff::Timestamp,
    ) -> Result<bool> {
        if !(units > 0.0 && cost > 0.0) {
            return Ok(false);
        }
        let mut all = Self::load(user_dir)?;
        match all.rates.get_mut(unit) {
            Some(m) if m.currency == currency => {
                let r = cost / units;
                if r > m.rate() * 2.0 || r < m.rate() / 2.0 {
                    return Ok(false);
                }
                m.units += units;
                m.cost += cost;
                m.samples += 1;
                m.updated = now;
            }
            _ => {
                all.rates.insert(
                    unit.to_string(),
                    Measured {
                        currency: currency.to_string(),
                        units,
                        cost,
                        samples: 1,
                        updated: now,
                    },
                );
            }
        }
        fsx::mkdir(user_dir)?;
        fsx::write_toml(&Self::path(user_dir), &all)?;
        Ok(true)
    }
}

fn ledger_err(e: shotline_ledger::Error) -> Error {
    Error::Invalid(e.to_string())
}

impl Project {
    pub fn ledger(&self) -> Ledger {
        Ledger::new(self.root.join(".shotline").join("ledger.jsonl"))
    }

    /// Measured rates, then plugins', then the user's config, then the film's; later ones win.
    pub fn rates(
        &self,
        user: &UserConfig,
        measured: &MeasuredRates,
        plugin_rates: &[Rate],
    ) -> Result<Rates> {
        let mut r = Rates::default();
        for (unit, m) in &measured.rates {
            r.add(unit, m.rate(), &m.currency, "measured");
        }
        for x in plugin_rates {
            r.add(&x.unit, x.amount, &x.currency, "plugin");
        }
        r.add_table(&user.rates, "config").map_err(ledger_err)?;
        r.add_table(&self.config.rates, "config")
            .map_err(ledger_err)?;
        Ok(r)
    }

    /// The film's ledger with its currency, rates and budgets, tied to the user's cross-film
    /// ledger in `user_dir`.
    pub fn books(
        &self,
        user_dir: &Path,
        user: &UserConfig,
        plugin_rates: &[Rate],
    ) -> Result<Books> {
        Ok(Books {
            ledger: self.ledger(),
            currency: self.config.money.currency.clone(),
            rates: self.rates(user, &MeasuredRates::load(user_dir)?, plugin_rates)?,
            budgets: self.config.budget.clone(),
            tz: jiff::tz::TimeZone::system(),
            project: self.root.display().to_string(),
            global: Some(GlobalLimit {
                ledger: Ledger::new(user_dir.join("spend.jsonl")),
                currency: user.money.currency.clone(),
                per_day: user.budget.per_day,
            }),
        })
    }

    /// Money still held for jobs, oldest first, each with its job as job.toml has it (None if
    /// there's no job.toml for it).
    pub fn held(&self, books: &Books) -> Result<Vec<(Entry, Option<Job>)>> {
        let entries = books.ledger.entries().map_err(ledger_err)?;
        Ok(open_reservations(&entries)
            .into_iter()
            .map(|e| {
                let job = e.job.as_deref().and_then(|j| self.job(j).ok());
                (e.clone(), job)
            })
            .collect())
    }

    /// Lets go of the money held for `job` (an id or the start of one). Unless `sure`, only for
    /// a job that has finished: one still running would find nothing to charge against. A job
    /// that never finished is marked cancelled.
    pub fn release_held(&self, books: &Books, job: &str, note: &str, sure: bool) -> Result<Entry> {
        let want = job.to_ascii_uppercase();
        let held = self.held(books)?;
        let mut hits = held
            .iter()
            .filter(|(e, _)| e.job.as_deref().is_some_and(|j| j.starts_with(&want)));
        let Some((e, j)) = hits.next() else {
            return invalid(format!("nothing is held for job {job}"));
        };
        if hits.next().is_some() {
            return invalid(format!(
                "{job} starts more than one held job id; give more of it"
            ));
        }
        if let Some(j) = j
            && !j.status.is_finished()
            && !sure
        {
            return invalid(format!(
                "job {} is still {} as far as its job.toml says; if nothing is running it any \
                 more, say you're sure",
                j.id, j.status
            ));
        }
        let id = e.job.clone().unwrap_or_default();
        let note = if note.trim().is_empty() {
            "released by hand"
        } else {
            note
        };
        let out = books
            .let_go(self.clock.now(), &id, note)
            .map_err(ledger_err)?;
        if let Some(j) = j
            && !j.status.is_finished()
        {
            let mut j = j.clone();
            j.status = JobStatus::Cancelled;
            j.error = Some(note.into());
            self.save_job(&j)?;
        }
        Ok(out)
    }

    /// Ids of every selected take, i.e. what's in the cut.
    pub fn selected_take_ids(&self) -> Result<HashSet<String>> {
        Ok(self
            .shots(None)?
            .into_iter()
            .filter_map(|(_, s)| s.selected_take)
            .collect())
    }

    /// Length of the cut so far: shots with a selected take, at their planned duration.
    pub fn cut_seconds(&self) -> Result<f64> {
        Ok(self
            .shots(None)?
            .into_iter()
            .filter(|(_, s)| s.selected_take.is_some())
            .map(|(_, s)| s.duration.unwrap_or(self.config.duration))
            .sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_rates_average_and_skip_outliers() {
        let dir = tempfile::tempdir().unwrap();
        let now: jiff::Timestamp = "2026-10-30T10:00:00Z".parse().unwrap();
        let add = |units, cost| MeasuredRates::add(dir.path(), "x-sec", units, cost, "USD", now);
        assert!(add(4.0, 0.12).unwrap());
        assert!(add(6.0, 0.20).unwrap());
        assert!(
            !add(4.0, 1.0).unwrap(),
            "0.25 a second is someone else spending"
        );
        assert!(!add(0.0, 1.0).unwrap());
        let m = &MeasuredRates::load(dir.path()).unwrap().rates["x-sec"];
        assert_eq!(m.samples, 2);
        assert!((m.rate() - 0.032).abs() < 1e-12);
    }
}
