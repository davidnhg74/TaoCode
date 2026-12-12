//! Running cost, computed locally from each response's `usage`.
//!
//! Chutes bills per token with no free tier, so an agent loop is a thing that
//! spends money on its own initiative. This module is what lets a user watch
//! that happen and put a ceiling on it.
//!
//! # What this number is, exactly
//!
//! An estimate derived from token counts the *server* reports, multiplied by
//! prices the server also reports. It is not a bill. It can drift from the
//! Chutes dashboard for reasons outside our reach: a price change mid-session,
//! a model that under-reports `cached_tokens`, rounding, or a request that was
//! billed but whose response never arrived. The README says so, and so does
//! the type's own docs, because a cap that is quietly trusted as a guarantee
//! is worse than no cap at all.
//!
//! The cap is checked *after* each response, which means the request that
//! crosses the line still gets paid for. Checking before would require
//! predicting the response size, which cannot be done. So the real guarantee
//! is "stops within one request of the cap", and
//! [`CostTracker::would_exceed`] exists for callers that want to refuse a
//! turn rather than discover the overrun afterwards.

use crate::models::Price;
use crate::wire::Usage;

/// Cost of a single response, broken out so a UI can show where money went.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TurnCost {
    pub uncached_input_usd: f64,
    pub cached_input_usd: f64,
    pub output_usd: f64,
}

impl TurnCost {
    pub fn total_usd(&self) -> f64 {
        self.uncached_input_usd + self.cached_input_usd + self.output_usd
    }
}

/// Cost of one response under `price`.
pub fn turn_cost(usage: &Usage, price: &Price) -> TurnCost {
    const PER_MTOK: f64 = 1_000_000.0;
    TurnCost {
        uncached_input_usd: usage.uncached_prompt_tokens() as f64 * price.input_per_mtok / PER_MTOK,
        cached_input_usd: usage.cached_tokens() as f64 * price.cache_read_per_mtok / PER_MTOK,
        output_usd: usage.completion_tokens as f64 * price.output_per_mtok / PER_MTOK,
    }
}

/// Spend by work this tracker did not do itself.
///
/// Subagents run their own loop with their own tracker. Without a shared
/// counter the parent's ceiling would not see that spend at all, and the cap
/// would stop meaning anything the moment a subagent was used — the user
/// would have set a $5 limit and could be billed any amount above it.
pub type SharedSpend = std::sync::Arc<std::sync::Mutex<f64>>;

/// Accumulated spend for a session, with a ceiling.
#[derive(Debug, Clone)]
pub struct CostTracker {
    cap_usd: Option<f64>,
    spent_usd: f64,
    prompt_tokens: u64,
    cached_tokens: u64,
    completion_tokens: u64,
    requests: u32,
    /// Spend by nested agents, counted against the same ceiling.
    external: Option<SharedSpend>,
}

/// Default session ceiling, in dollars.
///
/// Chosen to be roughly ten substantial tasks on the default model (measured
/// at about $0.58 each), so it is generous for one sitting while still being a
/// number a person would notice losing.
pub const DEFAULT_CAP_USD: f64 = 5.00;

impl Default for CostTracker {
    fn default() -> Self {
        Self::with_cap(Some(DEFAULT_CAP_USD))
    }
}

impl CostTracker {
    /// `None` disables the ceiling. The meter still runs.
    pub fn with_cap(cap_usd: Option<f64>) -> Self {
        Self {
            cap_usd,
            spent_usd: 0.0,
            prompt_tokens: 0,
            cached_tokens: 0,
            completion_tokens: 0,
            requests: 0,
            external: None,
        }
    }

    /// Counts a shared external total against this ceiling.
    ///
    /// Used to make subagent spend visible to the parent's cap. The same
    /// handle is given to the `task` tool, which adds to it.
    pub fn with_external(mut self, external: SharedSpend) -> Self {
        self.external = Some(external);
        self
    }

    /// Spend recorded by nested agents through the shared counter.
    pub fn external_usd(&self) -> f64 {
        self.external
            .as_ref()
            .and_then(|e| e.lock().ok())
            .map(|g| *g)
            .unwrap_or(0.0)
    }

    /// Fold in one response. Returns that response's cost.
    pub fn record(&mut self, usage: &Usage, price: &Price) -> TurnCost {
        let c = turn_cost(usage, price);
        self.spent_usd += c.total_usd();
        self.prompt_tokens += usage.prompt_tokens;
        self.cached_tokens += usage.cached_tokens();
        self.completion_tokens += usage.completion_tokens;
        self.requests += 1;
        c
    }

    /// Everything spent against this ceiling, nested agents included.
    pub fn spent_usd(&self) -> f64 {
        self.spent_usd + self.external_usd()
    }

    /// Spend by this tracker's own requests only.
    pub fn own_usd(&self) -> f64 {
        self.spent_usd
    }

    pub fn cap_usd(&self) -> Option<f64> {
        self.cap_usd
    }

    pub fn requests(&self) -> u32 {
        self.requests
    }

    pub fn prompt_tokens(&self) -> u64 {
        self.prompt_tokens
    }

    pub fn completion_tokens(&self) -> u64 {
        self.completion_tokens
    }

    /// Share of prompt tokens served from cache, across the session.
    ///
    /// Worth surfacing: a collapse here is the main reason a session gets
    /// expensive, and it usually means something is churning early context.
    pub fn cache_hit_rate(&self) -> f64 {
        if self.prompt_tokens == 0 {
            return 0.0;
        }
        self.cached_tokens as f64 / self.prompt_tokens as f64
    }

    /// Whether the ceiling has been reached. Checked after a response.
    ///
    /// Compares against [`Self::spent_usd`], which includes nested agents.
    /// Reading the field directly here would make the cap unenforceable for
    /// a session that spends through subagents.
    pub fn over_cap(&self) -> bool {
        self.cap_usd.is_some_and(|cap| self.spent_usd() >= cap)
    }

    /// Whether spending roughly `estimate_usd` more would cross the ceiling.
    ///
    /// For callers that would rather refuse a turn than overshoot. The estimate
    /// is the caller's problem; this only does the comparison.
    pub fn would_exceed(&self, estimate_usd: f64) -> bool {
        self.cap_usd
            .is_some_and(|cap| self.spent_usd() + estimate_usd >= cap)
    }

    /// Remaining headroom, or `None` when uncapped.
    pub fn remaining_usd(&self) -> Option<f64> {
        self.cap_usd.map(|cap| (cap - self.spent_usd()).max(0.0))
    }

    /// Raise or remove the ceiling after a user confirms they want to continue.
    pub fn set_cap(&mut self, cap_usd: Option<f64>) {
        self.cap_usd = cap_usd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::PromptDetails;

    /// Spend by a nested agent must count against the ceiling the user set.
    ///
    /// Written after finding that `over_cap` read the field rather than the
    /// method, so a session spending entirely through subagents would never
    /// have been stopped. Every other cost test passed throughout.
    #[test]
    fn subagent_spend_counts_against_the_cap() {
        let external: SharedSpend = std::sync::Arc::new(std::sync::Mutex::new(0.0));
        let tracker =
            CostTracker::with_cap(Some(1.00)).with_external(std::sync::Arc::clone(&external));

        assert!(!tracker.over_cap());
        assert_eq!(tracker.remaining_usd(), Some(1.00));

        // A subagent reports a dollar of spend. The parent made no requests
        // of its own.
        *external.lock().unwrap() = 1.50;

        assert_eq!(tracker.own_usd(), 0.0, "the parent itself spent nothing");
        assert!(
            tracker.over_cap(),
            "a cap that ignores nested spend is not a cap"
        );
        assert_eq!(tracker.remaining_usd(), Some(0.0));
        assert!(tracker.would_exceed(0.0));
    }

    #[test]
    fn a_tracker_without_a_shared_counter_is_unaffected() {
        let tracker = CostTracker::with_cap(Some(1.00));
        assert_eq!(tracker.external_usd(), 0.0);
        assert!(!tracker.over_cap());
    }

    /// GLM-5.3, the shipped default.
    const GLM: Price = Price {
        input_per_mtok: 1.225,
        cache_read_per_mtok: 0.245,
        output_per_mtok: 3.85,
    };

    fn usage(prompt: u64, cached: u64, completion: u64) -> Usage {
        Usage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            prompt_tokens_details: PromptDetails {
                cached_tokens: cached,
            },
        }
    }

    #[test]
    fn cached_tokens_are_billed_at_the_cache_rate() {
        // The whole point of the module: if this split is wrong, every number
        // the user sees is wrong. 2368 uncached @ 1.225 + 6656 cached @ 0.245.
        let c = turn_cost(&usage(9024, 6656, 505), &GLM);
        assert!((c.uncached_input_usd - 0.00290_08).abs() < 1e-7, "{c:?}");
        assert!((c.cached_input_usd - 0.00163_072).abs() < 1e-7, "{c:?}");
        assert!((c.output_usd - 0.00194_425).abs() < 1e-7, "{c:?}");
        // Matches the Phase 0 measurement for GLM-5.3 ($0.00648).
        assert!((c.total_usd() - 0.0064_7577).abs() < 1e-6, "{c:?}");
    }

    #[test]
    fn ignoring_the_cache_split_would_overcharge_fivefold() {
        // Guards the reason this complexity exists at all.
        let with_cache = turn_cost(&usage(9024, 6656, 505), &GLM).total_usd();
        let as_if_uncached = turn_cost(&usage(9024, 0, 505), &GLM).total_usd();
        assert!(
            as_if_uncached > with_cache * 1.5,
            "{as_if_uncached} vs {with_cache}"
        );
    }

    #[test]
    fn zero_usage_costs_nothing() {
        assert_eq!(turn_cost(&usage(0, 0, 0), &GLM).total_usd(), 0.0);
    }

    #[test]
    fn tracker_accumulates_across_requests() {
        let mut t = CostTracker::with_cap(None);
        t.record(&usage(1000, 0, 100), &GLM);
        t.record(&usage(1000, 500, 100), &GLM);
        assert_eq!(t.requests(), 2);
        assert_eq!(t.prompt_tokens(), 2000);
        assert_eq!(t.completion_tokens(), 200);
        assert!(t.spent_usd() > 0.0);
    }

    #[test]
    fn cap_trips_only_once_reached() {
        let mut t = CostTracker::with_cap(Some(0.01));
        t.record(&usage(1000, 0, 100), &GLM); // ~$0.0016
        assert!(!t.over_cap(), "spent {}", t.spent_usd());
        for _ in 0..10 {
            t.record(&usage(1000, 0, 100), &GLM);
        }
        assert!(t.over_cap(), "spent {}", t.spent_usd());
    }

    #[test]
    fn uncapped_tracker_never_trips() {
        let mut t = CostTracker::with_cap(None);
        for _ in 0..1000 {
            t.record(&usage(100_000, 0, 10_000), &GLM);
        }
        assert!(!t.over_cap());
        assert_eq!(t.remaining_usd(), None);
    }

    #[test]
    fn would_exceed_lets_a_caller_refuse_before_spending() {
        let t = CostTracker::with_cap(Some(1.00));
        assert!(!t.would_exceed(0.50));
        assert!(t.would_exceed(1.50));
    }

    #[test]
    fn remaining_never_goes_negative() {
        let mut t = CostTracker::with_cap(Some(0.001));
        t.record(&usage(1_000_000, 0, 0), &GLM);
        assert_eq!(t.remaining_usd(), Some(0.0));
    }

    #[test]
    fn cache_hit_rate_matches_phase_0_measurement() {
        let mut t = CostTracker::with_cap(None);
        t.record(&usage(9024, 6656, 505), &GLM);
        assert!(
            (t.cache_hit_rate() - 0.7375).abs() < 0.001,
            "{}",
            t.cache_hit_rate()
        );
    }

    #[test]
    fn cache_hit_rate_is_zero_before_any_request() {
        assert_eq!(CostTracker::default().cache_hit_rate(), 0.0);
    }

    #[test]
    fn raising_the_cap_resumes() {
        let mut t = CostTracker::with_cap(Some(0.001));
        t.record(&usage(100_000, 0, 0), &GLM);
        assert!(t.over_cap());
        t.set_cap(Some(100.0));
        assert!(!t.over_cap());
    }

    #[test]
    fn default_cap_is_five_dollars() {
        assert_eq!(CostTracker::default().cap_usd(), Some(5.00));
    }
}
