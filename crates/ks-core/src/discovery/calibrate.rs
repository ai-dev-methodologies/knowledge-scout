//! Calibration: compare auto decisions with what people answered, and move τ_hi toward the precision target.
//!
//! Precision is measured on audit samples only (`by: audit`): they are drawn at random from the auto decisions, while
//! a person's ad-hoc override is not. Only audited auto-accepts with `S ≥ τ_hi` count, i.e. the ones the current
//! threshold would still accept. τ_hi moves at most one `tau_step` per adjustment, within
//! `[tau_hi_min, tau_hi_max]`:
//!
//! - up, when that precision is below `precision_target` on at least `calibration_min_samples` samples;
//! - down, only when the precision meets the target *and* people accepted at least the target share of the items
//!   they answered just below τ_hi (`[τ_hi − step, τ_hi)`), so lowering it is backed by direct evidence.
//!
//! Every change is a row in `calibration.jsonl` with its evidence.
use super::clock::{format_ts, Ts};
use super::store::{By, CalibrationRow, Decision, DecisionRow, State};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub tau_hi: f64,
    pub tau_lo: f64,
    /// Auto decisions a person also answered.
    pub pairs: usize,
    pub agreement: Option<f64>,
    /// Audited auto-accepts at or above τ_hi.
    pub audited_accepts: usize,
    pub auto_accept_precision: Option<f64>,
    pub audited_rejects: usize,
    /// Share of audited auto-rejects a person accepted.
    pub auto_reject_miss_rate: Option<f64>,
    pub near_band_samples: usize,
    pub near_band_accept_rate: Option<f64>,
    pub precision_target: f64,
}

fn rate(hits: usize, n: usize) -> Option<f64> {
    (n > 0).then(|| hits as f64 / n as f64)
}

pub fn report(st: &State) -> Report {
    let cfg = &st.config.selection;
    let tau = st.tau_hi();
    let mut auto: BTreeMap<&str, &DecisionRow> = BTreeMap::new();
    let mut person: BTreeMap<&str, &DecisionRow> = BTreeMap::new();
    for d in &st.decisions {
        if d.by == By::Auto {
            auto.insert(&d.id, d)
        } else {
            person.insert(&d.id, d)
        };
    }
    let (mut pairs, mut agree) = (0, 0);
    let (mut acc_n, mut acc_ok, mut rej_n, mut rej_miss) = (0, 0, 0, 0);
    for (id, a) in &auto {
        let Some(p) = person.get(id) else { continue };
        pairs += 1;
        agree += usize::from(a.decision == p.decision);
        if p.by != By::Audit {
            continue;
        }
        match a.decision {
            Decision::Accept if a.score.is_some_and(|s| s >= tau) => {
                acc_n += 1;
                acc_ok += usize::from(p.decision == Decision::Accept);
            }
            Decision::Reject => {
                rej_n += 1;
                rej_miss += usize::from(p.decision == Decision::Accept);
            }
            Decision::Accept => {}
        }
    }
    let near: Vec<&&DecisionRow> = person.values().filter(|p| p.score.is_some_and(|s| s >= tau - cfg.tau_step && s < tau)).collect();
    let near_ok = near.iter().filter(|p| p.decision == Decision::Accept).count();
    Report {
        tau_hi: tau,
        tau_lo: cfg.tau_lo,
        pairs,
        agreement: rate(agree, pairs),
        audited_accepts: acc_n,
        auto_accept_precision: rate(acc_ok, acc_n),
        audited_rejects: rej_n,
        auto_reject_miss_rate: rate(rej_miss, rej_n),
        near_band_samples: near.len(),
        near_band_accept_rate: rate(near_ok, near.len()),
        precision_target: cfg.precision_target,
    }
}

/// One τ_hi step, if the evidence asks for it.
pub fn adjust(st: &State, now: Ts) -> Option<CalibrationRow> {
    let cfg = &st.config.selection;
    let r = report(st);
    let precision = r.auto_accept_precision?;
    if r.audited_accepts < cfg.calibration_min_samples {
        return None;
    }
    let tau = r.tau_hi;
    let (new, reason) = if precision < cfg.precision_target {
        let new = (tau + cfg.tau_step).min(cfg.tau_hi_max);
        (new, format!("auto-accept precision {precision:.3} on {} audit samples is below the target {}: raise τ_hi", r.audited_accepts, cfg.precision_target))
    } else if r.near_band_samples >= cfg.calibration_min_samples && r.near_band_accept_rate.is_some_and(|x| x >= cfg.precision_target) {
        // floors: tau_hi_min and a step above tau_lo; a floor above τ_hi leaves no room, and lowering never raises it
        let new = (tau - cfg.tau_step).max(cfg.tau_hi_min).max(cfg.tau_lo + cfg.tau_step).min(tau);
        let near = r.near_band_accept_rate.unwrap_or(0.0);
        (new, format!("auto-accept precision {precision:.3} meets the target and people accepted {near:.3} of {} items just below τ_hi: lower τ_hi", r.near_band_samples))
    } else {
        return None;
    };
    // within bounds already: nothing to log
    if (new - tau).abs() < 1e-9 {
        return None;
    }
    Some(CalibrationRow {
        at: format_ts(now),
        tau_hi_old: tau,
        tau_hi_new: new,
        precision: Some(precision),
        samples: r.audited_accepts,
        near_band_accept_rate: r.near_band_accept_rate,
        near_band_samples: r.near_band_samples,
        reason,
    })
}
