#![no_std]
#![allow(deprecated)] // env.events().publish() — codebase-wide pattern

use payroll_interface::PayrollContractClient;
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, Address, Env, Vec,
};

const BPS_DENOMINATOR: i128 = 10_000;

/// Maximum number of pending submissions in a single quorum bucket.
/// Caps storage and CPU usage from adversarial sources flooding a bucket.
const MAX_QUORUM_SUBMISSIONS: u32 = 100;

// ============================================================================
// Errors
// ============================================================================

/// @notice Exhaustive error codes emitted by the price oracle.
/// @dev Each variant maps to a unique u32 for off-chain indexing.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum OracleError {
    /// Contract has not been initialized yet.
    NotInitialized = 1,
    /// `initialize_oracle` was called more than once.
    AlreadyInitialized = 2,
    /// Caller lacks the required permission (not owner).
    NotAuthorized = 3,
    /// Caller is not a registered oracle source.
    InvalidSource = 4,
    /// The `(base, quote)` pair is not configured or is disabled.
    PairNotConfigured = 5,
    /// Submitted rate falls outside configured `[min_rate, max_rate]`.
    RateOutOfBounds = 6,
    /// Rate is stale (too old) or has a future timestamp.
    RateStale = 7,
    /// The downstream `set_exchange_rate` call on the payroll contract failed.
    FxUpdateFailed = 8,
    /// A zero or negative rate was submitted.
    ZeroRate = 9,
    /// Pair configuration parameters are invalid (e.g. min > max, zero staleness).
    InvalidPairConfig = 10,
    /// The same source attempted to vote twice in the same active quorum bucket.
    DuplicateVote = 11,
    /// Source submitted too frequently; must wait at least `min_submit_interval_secs`.
    SubmissionRateLimited = 12,
    /// Quorum bucket already has MAX_QUORUM_SUBMISSIONS pending votes; bucket full.
    TooManySources = 13,
    /// Price is older than the requested max_age threshold.
    PriceTooOld = 14,
    /// Pair has been stale for longer than
    /// `max_stale_before_halt × max_staleness_seconds`. Distinct from
    /// `PriceTooOld`, which means the price is stale but still inside that
    /// window (or halting is disabled). A successful `push_price` writes a
    /// fresh timestamp and clears the halt.
    PairHalted = 15,
    /// The payroll contract address has not been configured.
    PayrollNotConfigured = 16,
}

// ============================================================================
// Types
// ============================================================================

/// Configuration for a `(base, quote)` price pair.
///
/// @dev All rates use a fixed-point representation with 6 decimal places
///      (i.e. `1_000_000` = 1.0). This is referred to as `FX_SCALE` throughout.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairConfig {
    /// Minimum allowed scaled rate (inclusive). Must be > 0.
    pub min_rate: i128,
    /// Maximum allowed scaled rate (inclusive). Must be >= min_rate.
    pub max_rate: i128,
    /// Maximum allowed age (in seconds) of a source timestamp relative to
    /// the ledger timestamp. Updates older than this are rejected.
    pub max_staleness_seconds: u64,
    /// Whether the pair accepts new price updates.
    pub enabled: bool,
    /// Minimum number of unique authorized sources required to accept a price.
    pub quorum_n: u32,
    /// Maximum spread allowed between quorum-supporting rates, in basis points.
    pub tolerance_bps: u32,
    /// Time window used to group submissions into a single quorum bucket.
    pub quorum_window_seconds: u64,
    /// Minimum number of seconds a source must wait between consecutive submissions
    /// for this pair. Enforced per `(source, base, quote)` tuple.
    /// Set to `0` to disable the interval check (not recommended for quorum pairs).
    ///
    /// ## Anti-manipulation assumption
    /// A single source cannot submit multiple near-duplicate prices within one window
    /// to skew quorum clustering, because each submission from the same source is
    /// rejected until `min_submit_interval_secs` have elapsed since its last
    /// accepted submission timestamp. Combined with `DuplicateVote` enforcement in
    /// quorum mode, each source contributes at most one effective vote per bucket.
    pub min_submit_interval_secs: u64,
    /// How many freshness windows a price may remain stale before the pair
    /// is halted.
    ///
    /// Consecutive reads are not the signal. Soroban discards storage writes
    /// made by an invocation that returns `Err`, so a counter incremented
    /// inside `get_pair_state` cannot persist. Halt is derived from the
    /// accepted timestamp instead: the pair is halted once it has been stale
    /// for longer than `max_stale_before_halt × max_staleness_seconds`.
    ///
    /// Set to `0` to disable halting. A successful `push_price` clears the
    /// halt by writing a fresh `last_updated_ts`.
    pub max_stale_before_halt: u32,
}

/// Last accepted rate for a `(base, quote)` pair.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairState {
    /// The most recent accepted rate (scaled by FX_SCALE).
    pub rate: i128,
    /// Timestamp (seconds) of the accepted update.
    pub last_updated_ts: u64,
    /// Address of the oracle source that submitted the accepted rate.
    pub last_source: Address,
}

/// A single source's pending vote within the active quorum bucket for a pair.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingSubmission {
    /// Oracle source that submitted the vote.
    pub source: Address,
    /// Submitted scaled rate.
    pub rate: i128,
    /// Source timestamp carried with the vote.
    pub source_timestamp: u64,
}

/// Pending quorum state for the current active bucket of a pair.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingBucketState {
    /// Bucket identifier derived from `source_timestamp / quorum_window_seconds`.
    pub timestamp_bucket: u64,
    /// Distinct source votes recorded for the active bucket.
    pub submissions: Vec<PendingSubmission>,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Initialized,
    Owner,
    PendingOwner,
    /// Address of the core payroll contract to which FX rates are pushed.
    PayrollContract,
    /// Authorized oracle sources (address -> bool).
    OracleSource(Address),
    /// Static configuration for a `(base, quote)` pair.
    PairConfig(Address, Address),
    /// Last accepted state for a `(base, quote)` pair.
    PairState(Address, Address),
    /// Active pending quorum bucket for a `(base, quote)` pair.
    PendingBucket(Address, Address),
    /// Last submission timestamp for a `(source, base, quote)` triple.
    /// Used to enforce `min_submit_interval_secs`.
    LastSubmission(Address, Address, Address),
}

#[contract]
pub struct PriceOracleContract;

// ============================================================================
// Internal helpers
// ============================================================================

fn require_initialized(env: &Env) -> Result<(), OracleError> {
    let init = env
        .storage()
        .instance()
        .get::<_, bool>(&DataKey::Initialized)
        .unwrap_or(false);
    if !init {
        return Err(OracleError::NotInitialized);
    }
    Ok(())
}

fn read_owner(env: &Env) -> Result<Address, OracleError> {
    env.storage()
        .instance()
        .get(&DataKey::Owner)
        .ok_or(OracleError::NotInitialized)
}

fn read_payroll_contract(env: &Env) -> Result<Address, OracleError> {
    env.storage()
        .instance()
        .get(&DataKey::PayrollContract)
        .ok_or(OracleError::PayrollNotConfigured)
}

fn is_source(env: &Env, addr: &Address) -> bool {
    env.storage()
        .instance()
        .get::<_, bool>(&DataKey::OracleSource(addr.clone()))
        .unwrap_or(false)
}

/// @dev Requires caller to be the contract owner. Returns error otherwise.
fn require_admin(env: &Env, caller: &Address) -> Result<(), OracleError> {
    require_initialized(env)?;
    caller.require_auth();
    let owner = read_owner(env)?;
    if &owner == caller {
        Ok(())
    } else {
        Err(OracleError::NotAuthorized)
    }
}

fn bucket_for_timestamp(source_timestamp: u64, quorum_window_seconds: u64) -> u64 {
    source_timestamp / quorum_window_seconds
}

fn within_tolerance(reference_rate: i128, candidate_rate: i128, tolerance_bps: u32) -> bool {
    if reference_rate <= 0 || candidate_rate <= 0 {
        return false;
    }

    let diff = if reference_rate >= candidate_rate {
        reference_rate - candidate_rate
    } else {
        candidate_rate - reference_rate
    };

    let lhs = match diff.checked_mul(BPS_DENOMINATOR) {
        Some(value) => value,
        None => return false,
    };
    let rhs = match reference_rate.checked_mul(tolerance_bps as i128) {
        Some(value) => value,
        None => return false,
    };

    lhs <= rhs
}

/// Classify a price that is already stale (`age > max_staleness`).
///
/// Halt is not counted on the read path. Soroban discards storage writes
/// made by an invocation that returns `Err`, so a counter incremented inside
/// `get_pair_state` cannot survive the error it is trying to record.
///
/// Consecutive reads are therefore not the signal. Halt is derived from data
/// the write path already persisted: the accepted timestamp, `max_staleness`,
/// and `max_stale_before_halt`. A pair is `PairHalted` when it has been stale
/// for longer than `max_stale_before_halt × max_staleness` seconds.
///
/// `max_stale_before_halt == 0` disables halting. A product that does not fit
/// in `u64` cannot be exceeded by any ledger age, so it does not halt either:
/// the configured limit is unreachable, not wrapped.
fn stale_status(age: u64, max_staleness: u64, max_stale_before_halt: u32) -> OracleError {
    if max_stale_before_halt == 0 || max_staleness == 0 {
        return OracleError::PriceTooOld;
    }
    let stale_for = age.saturating_sub(max_staleness);
    match (max_stale_before_halt as u64).checked_mul(max_staleness) {
        Some(limit) if stale_for > limit => OracleError::PairHalted,
        _ => OracleError::PriceTooOld,
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use soroban_sdk::testutils::Address as _;

    #[test]
    fn test_within_tolerance_rejects_non_positive_inputs() {
        assert!(!within_tolerance(0, 1, 10));
        assert!(!within_tolerance(1, 0, 10));
    }

    #[test]
    fn test_within_tolerance_rejects_diff_overflow() {
        assert!(!within_tolerance(i128::MAX, 1, 10));
    }

    #[test]
    fn test_within_tolerance_rejects_rhs_overflow() {
        assert!(!within_tolerance(
            i128::MAX / 2 + 1,
            i128::MAX / 2 + 1,
            u32::MAX
        ));
    }

    #[test]
    fn stale_status_disabled_when_threshold_zero() {
        assert_eq!(stale_status(10_000, 300, 0), OracleError::PriceTooOld);
    }

    #[test]
    fn stale_status_disabled_when_window_zero() {
        assert_eq!(stale_status(10, 0, 3), OracleError::PriceTooOld);
    }

    #[test]
    fn stale_status_exact_limit_is_not_longer_than() {
        // N = 3, M = 300. stale_for == 900 is not longer than 900.
        let age = 300 + 3 * 300;
        assert_eq!(stale_status(age, 300, 3), OracleError::PriceTooOld);
    }

    #[test]
    fn stale_status_one_second_past_limit_halts() {
        let age = 300 + 3 * 300 + 1;
        assert_eq!(stale_status(age, 300, 3), OracleError::PairHalted);
    }

    #[test]
    fn stale_status_threshold_minus_one_window_does_not_halt() {
        let age = 300 + 2 * 300;
        assert_eq!(stale_status(age, 300, 3), OracleError::PriceTooOld);
    }

    #[test]
    fn stale_status_threshold_plus_one_window_already_halted() {
        // Does not wait an extra freshness window past the crossing.
        let age = 300 + 4 * 300;
        assert_eq!(stale_status(age, 300, 3), OracleError::PairHalted);
    }

    #[test]
    fn stale_status_threshold_one_halts_after_one_extra_window() {
        assert_eq!(stale_status(300 + 300, 300, 1), OracleError::PriceTooOld);
        assert_eq!(stale_status(300 + 300 + 1, 300, 1), OracleError::PairHalted);
    }

    #[test]
    fn stale_status_overflowing_limit_does_not_wrap() {
        let max_staleness = u64::MAX / 2 + 1;
        assert_eq!(
            stale_status(max_staleness + 1, max_staleness, 3),
            OracleError::PriceTooOld
        );
    }

    #[test]
    fn push_price_returns_error_when_payroll_is_not_configured() {
        let env = Env::default();
        env.mock_all_auths();
        // Instance storage only exists for a registered contract.
        let contract_id = env.register(PriceOracleContract, ());
        let source = Address::generate(&env);
        let base = Address::generate(&env);
        let quote = Address::generate(&env);

        let result = env.as_contract(&contract_id, || {
            env.storage().instance().set(&DataKey::Initialized, &true);
            env.storage()
                .instance()
                .set(&DataKey::OracleSource(source.clone()), &true);
            env.storage().instance().set(
                &DataKey::PairConfig(base.clone(), quote.clone()),
                &PairConfig {
                    min_rate: 1,
                    max_rate: 2_000_000,
                    max_staleness_seconds: 300,
                    enabled: true,
                    quorum_n: 1,
                    tolerance_bps: 0,
                    quorum_window_seconds: 60,
                    min_submit_interval_secs: 0,
                    max_stale_before_halt: 0,
                },
            );

            PriceOracleContract::push_price(
                env.clone(),
                source.clone(),
                base.clone(),
                quote.clone(),
                1_000_000,
                0,
            )
        });

        assert_eq!(result, Err(OracleError::PayrollNotConfigured));
    }
}

// ============================================================================
// Contract implementation
// ============================================================================

#[contractimpl]
impl PriceOracleContract {
    // ------------------------------------------------------------------------
    // Initialization
    // ------------------------------------------------------------------------

    /// @notice Initializes the price oracle contract.
    /// @dev Must be called exactly once by the protocol owner.
    ///      Emits event `("oracle", "init")` with the owner address.
    /// @param owner            Administrative owner address.
    /// @param payroll_contract Address of the core payroll contract that
    ///                         will consume FX rates.
    /// @return Result<(), OracleError>
    ///
    /// Access control: callable once, before an owner exists; subsequent calls are rejected.
    pub fn initialize_oracle(
        env: Env,
        owner: Address,
        payroll_contract: Address,
    ) -> Result<(), OracleError> {
        if env
            .storage()
            .instance()
            .get::<_, bool>(&DataKey::Initialized)
            .unwrap_or(false)
        {
            return Err(OracleError::AlreadyInitialized);
        }

        owner.require_auth();
        env.storage().instance().set(&DataKey::Owner, &owner);
        env.storage()
            .instance()
            .set(&DataKey::PayrollContract, &payroll_contract);
        env.storage().instance().set(&DataKey::Initialized, &true);

        env.events()
            .publish((symbol_short!("oracle"), symbol_short!("init")), &owner);

        Ok(())
    }

    // ------------------------------------------------------------------------
    // Source management
    // ------------------------------------------------------------------------

    /// @notice Adds an authorized oracle source.
    /// @dev Only the contract owner may call this.
    ///      Emits event `("oracle", "addsrc")` with the source address.
    /// @param caller Owner address authorizing the source.
    /// @param source Oracle source address (e.g. off-chain signer or feeder).
    pub fn add_source(env: Env, caller: Address, source: Address) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;
        env.storage()
            .instance()
            .set(&DataKey::OracleSource(source.clone()), &true);

        env.events()
            .publish((symbol_short!("oracle"), symbol_short!("addsrc")), &source);

        Ok(())
    }

    /// @notice Removes an authorized oracle source.
    /// @dev Only the contract owner may call this. A removed source can no
    ///      longer push prices. Existing rates published by this source remain.
    ///      Emits event `("oracle", "rmsrc")` with the source address.
    /// @param caller Owner address.
    /// @param source Oracle source to revoke.
    pub fn remove_source(env: Env, caller: Address, source: Address) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;
        env.storage()
            .instance()
            .remove(&DataKey::OracleSource(source.clone()));

        env.events()
            .publish((symbol_short!("oracle"), symbol_short!("rmsrc")), &source);

        Ok(())
    }

    // ------------------------------------------------------------------------
    // Pair management
    // ------------------------------------------------------------------------

    /// @notice Configures bounds and freshness requirements for a `(base, quote)` pair.
    /// @dev Validates that:
    ///      - `base != quote`
    ///      - `min_rate > 0` and `max_rate > 0`
    ///      - `min_rate <= max_rate`
    ///      - `max_staleness_seconds > 0`
    ///      Emits event `("oracle", "cfgpair")` with `(base, quote)`.
    ///      On (re-)configure, `max_stale_before_halt` is reset to `0`, which
    ///      disables halting until `set_stale_halt_threshold` is called again.
    /// @param caller               Owner address.
    /// @param base                 Base token address.
    /// @param quote                Quote token address.
    /// @param min_rate             Minimum allowed scaled rate (inclusive).
    /// @param max_rate             Maximum allowed scaled rate (inclusive).
    /// @param max_staleness_seconds Maximum allowed age of a rate update.
    /// @param quorum_n             Minimum number of distinct sources required.
    /// @param tolerance_bps        Maximum spread between quorum-supporting votes.
    /// @param quorum_window_seconds Time window used to bucket pending votes.
    /// @param min_submit_interval_secs Minimum seconds between consecutive
    ///        submissions from the same source for this pair. `0` disables the check.
    pub fn configure_pair(
        env: Env,
        caller: Address,
        base: Address,
        quote: Address,
        min_rate: i128,
        max_rate: i128,
        max_staleness_seconds: u64,
        quorum_n: u32,
        tolerance_bps: u32,
        quorum_window_seconds: u64,
        min_submit_interval_secs: u64,
    ) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;

        if base == quote || min_rate <= 0 || max_rate <= 0 || min_rate > max_rate {
            return Err(OracleError::InvalidPairConfig);
        }
        if max_staleness_seconds == 0 || quorum_n == 0 || quorum_window_seconds == 0 {
            return Err(OracleError::InvalidPairConfig);
        }
        if tolerance_bps > 10_000 {
            return Err(OracleError::InvalidPairConfig);
        }

        let cfg = PairConfig {
            min_rate,
            max_rate,
            max_staleness_seconds,
            enabled: true,
            quorum_n,
            tolerance_bps,
            quorum_window_seconds,
            min_submit_interval_secs,
            // Automatic stale-halt starts disabled; enable it per pair with
            // `set_stale_halt_threshold`. Keeping it out of `configure_pair`
            // holds that function at Soroban's 10-parameter ceiling.
            max_stale_before_halt: 0,
        };

        env.storage()
            .instance()
            .set(&DataKey::PairConfig(base.clone(), quote.clone()), &cfg);
        env.storage()
            .temporary()
            .remove(&DataKey::PendingBucket(base.clone(), quote.clone()));

        env.events().publish(
            (symbol_short!("oracle"), symbol_short!("cfgpair")),
            (&base, &quote),
        );

        Ok(())
    }

    /// @notice Sets how long a pair may stay stale before reads return `PairHalted`.
    /// @dev Separate from `configure_pair` because that entrypoint is already
    ///      at Soroban's 10-parameter ceiling. `configure_pair` resets this
    ///      threshold to `0`, so call this afterwards to enable the halt.
    ///
    ///      There is no read-side counter. The threshold is applied by comparing
    ///      the accepted price's age with `max_staleness_seconds`. A pair is
    ///      halted when it has been stale for longer than
    ///      `threshold × max_staleness_seconds`. `0` disables halting entirely.
    ///
    ///      The new value takes effect on the next read. Lowering it can halt
    ///      an already-stale pair immediately; raising it can clear a halt
    ///      without a new `push_price` if the price has not been stale long
    ///      enough under the new limit. A successful `push_price` always clears
    ///      a halt by writing a fresh timestamp.
    ///
    /// Access: contract owner. Requires authorisation of `caller`.
    /// @param caller    Owner address.
    /// @param base      Base token address.
    /// @param quote     Quote token address.
    /// @param threshold Stale windows before halt; `0` disables.
    /// @return `Ok(())` on success. `Err(PairNotConfigured)` if the pair does
    ///         not exist. `Err(NotAuthorized)` if `caller` is not the owner.
    pub fn set_stale_halt_threshold(
        env: Env,
        caller: Address,
        base: Address,
        quote: Address,
        threshold: u32,
    ) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;

        let mut cfg: PairConfig = env
            .storage()
            .instance()
            .get(&DataKey::PairConfig(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        cfg.max_stale_before_halt = threshold;

        env.storage()
            .instance()
            .set(&DataKey::PairConfig(base.clone(), quote.clone()), &cfg);

        Ok(())
    }

    /// @notice Disables a `(base, quote)` pair so it no longer accepts updates.
    /// @dev The configuration is preserved but `enabled` is set to false.
    ///      Emits event `("oracle", "disable")` with `(base, quote)`.
    /// @param caller Owner address.
    /// @param base   Base token address.
    /// @param quote  Quote token address.
    pub fn disable_pair(
        env: Env,
        caller: Address,
        base: Address,
        quote: Address,
    ) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;

        let mut cfg: PairConfig = env
            .storage()
            .instance()
            .get(&DataKey::PairConfig(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        cfg.enabled = false;
        env.storage()
            .instance()
            .set(&DataKey::PairConfig(base.clone(), quote.clone()), &cfg);
        env.storage()
            .temporary()
            .remove(&DataKey::PendingBucket(base.clone(), quote.clone()));
        env.storage()
            .instance()
            .remove(&DataKey::PairState(base.clone(), quote.clone()));

        env.events().publish(
            (symbol_short!("oracle"), symbol_short!("disable")),
            (&base, &quote),
        );

        Ok(())
    }

    /// @notice Re-enables a previously disabled `(base, quote)` pair.
    /// @dev Emits event `("oracle", "enable")` with `(base, quote)`.
    /// @param caller Owner address.
    /// @param base   Base token address.
    /// @param quote  Quote token address.
    pub fn enable_pair(
        env: Env,
        caller: Address,
        base: Address,
        quote: Address,
    ) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;

        let mut cfg: PairConfig = env
            .storage()
            .instance()
            .get(&DataKey::PairConfig(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        cfg.enabled = true;
        env.storage()
            .instance()
            .set(&DataKey::PairConfig(base.clone(), quote.clone()), &cfg);

        env.events().publish(
            (symbol_short!("oracle"), symbol_short!("enable")),
            (&base, &quote),
        );

        Ok(())
    }

    // ------------------------------------------------------------------------
    // Price submission
    // ------------------------------------------------------------------------

    /// @notice Pushes a new price for a `(base, quote)` pair from an authorized source.
    /// @dev On success this function:
    ///      1. Validates the source is registered.
    ///      2. Validates the pair is configured and enabled.
    ///      3. Rejects zero or negative rates.
    ///      4. Validates the rate against configured `[min_rate, max_rate]`.
    ///      5. Rejects future timestamps (`source_timestamp > ledger.timestamp`).
    ///      6. Rejects stale timestamps (age > `max_staleness_seconds`).
    ///      7. Ignores updates older than or equal to the last accepted timestamp (monotonic
    ///         ordering).
    ///      8. In quorum mode, stores the vote in the active time bucket and only accepts once
    ///         `quorum_n` distinct sources agree within `tolerance_bps`.
    ///      9. Persists the new `PairState`.
    ///      10. Calls `set_exchange_rate` on the downstream payroll contract.
    ///      Emits event `("oracle", "price")` with `(base, quote, rate)`.
    /// @param source           Oracle source address (must be pre-authorized).
    /// @param base             Base token address.
    /// @param quote            Quote token address.
    /// @param rate             Scaled exchange rate (quote_per_base * FX_SCALE).
    /// @param source_timestamp Timestamp associated with the external price (seconds).
    pub fn push_price(
        env: Env,
        source: Address,
        base: Address,
        quote: Address,
        rate: i128,
        source_timestamp: u64,
    ) -> Result<(), OracleError> {
        require_initialized(&env)?;

        if !is_source(&env, &source) {
            return Err(OracleError::InvalidSource);
        }

        // Reject zero or negative rates.
        if rate <= 0 {
            return Err(OracleError::ZeroRate);
        }

        let cfg: PairConfig = env
            .storage()
            .instance()
            .get(&DataKey::PairConfig(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        if !cfg.enabled {
            return Err(OracleError::PairNotConfigured);
        }

        // Bounds checks.
        if rate < cfg.min_rate || rate > cfg.max_rate {
            return Err(OracleError::RateOutOfBounds);
        }

        let now = env.ledger().timestamp();

        // Reject future timestamps.
        if source_timestamp > now {
            return Err(OracleError::RateStale);
        }

        // Reject stale timestamps.
        let age = now.saturating_sub(source_timestamp);
        if age > cfg.max_staleness_seconds {
            return Err(OracleError::RateStale);
        }

        // Monotonic update: ignore strictly older timestamps than the last accepted one.
        if let Some(state) = env
            .storage()
            .instance()
            .get::<_, PairState>(&DataKey::PairState(base.clone(), quote.clone()))
        {
            if source_timestamp <= state.last_updated_ts {
                // Older or equal update; treat as no-op.
                return Ok(());
            }
        }

        // Per-source submission rate limit.
        if cfg.min_submit_interval_secs > 0 {
            let last_key = DataKey::LastSubmission(source.clone(), base.clone(), quote.clone());
            if let Some(last_ts) = env.storage().temporary().get::<_, u64>(&last_key) {
                let elapsed = source_timestamp.saturating_sub(last_ts);
                if elapsed < cfg.min_submit_interval_secs {
                    return Err(OracleError::SubmissionRateLimited);
                }
            }
            env.storage().temporary().set(&last_key, &source_timestamp);
        }

        let accepted_timestamp = if cfg.quorum_n > 1 {
            let bucket = bucket_for_timestamp(source_timestamp, cfg.quorum_window_seconds);
            let pending_key = DataKey::PendingBucket(base.clone(), quote.clone());
            let mut pending = match env
                .storage()
                .temporary()
                .get::<_, PendingBucketState>(&pending_key)
            {
                Some(existing) if existing.timestamp_bucket > bucket => {
                    // Ignore late votes from an older bucket once the pair has
                    // moved on to a newer quorum window.
                    return Ok(());
                }
                Some(existing) if existing.timestamp_bucket == bucket => existing,
                _ => PendingBucketState {
                    timestamp_bucket: bucket,
                    submissions: Vec::new(&env),
                },
            };

            for existing in pending.submissions.iter() {
                if existing.source == source {
                    return Err(OracleError::DuplicateVote);
                }
            }

            if pending.submissions.len() >= MAX_QUORUM_SUBMISSIONS {
                return Err(OracleError::TooManySources);
            }
            pending.submissions.push_back(PendingSubmission {
                source: source.clone(),
                rate,
                source_timestamp,
            });

            let mut matching_votes = 0u32;
            let mut cluster_max_timestamp = source_timestamp;
            for existing in pending.submissions.iter() {
                if is_source(&env, &existing.source)
                    && within_tolerance(rate, existing.rate, cfg.tolerance_bps)
                {
                    matching_votes += 1;
                    if existing.source_timestamp > cluster_max_timestamp {
                        cluster_max_timestamp = existing.source_timestamp;
                    }
                }
            }

            if matching_votes < cfg.quorum_n {
                env.storage().temporary().set(&pending_key, &pending);
                return Ok(());
            }

            env.storage().temporary().remove(&pending_key);
            cluster_max_timestamp
        } else {
            source_timestamp
        };

        // Persist new state. This write is what clears a halt: `last_updated_ts`
        // moves inside the freshness window, so the derived condition in
        // `get_pair_state` no longer holds. Rejected pushes never reach here.
        let new_state = PairState {
            rate,
            last_updated_ts: accepted_timestamp,
            last_source: source.clone(),
        };
        env.storage()
            .instance()
            .set(&DataKey::PairState(base.clone(), quote.clone()), &new_state);

        env.events().publish(
            (symbol_short!("oracle"), symbol_short!("price")),
            (&base, &quote, rate),
        );

        // Push FX rate into the payroll contract via its client.
        let payroll_addr = read_payroll_contract(&env)?;
        let payroll_client = PayrollContractClient::new(&env, &payroll_addr);

        let oracle_addr = env.current_contract_address();
        let fx_result = payroll_client.try_set_exchange_rate(&oracle_addr, &base, &quote, &rate);

        match fx_result {
            Ok(Ok(())) => Ok(()),
            _ => Err(OracleError::FxUpdateFailed),
        }
    }

    // ------------------------------------------------------------------------
    // Queries
    // ------------------------------------------------------------------------

    /// @notice Returns the configuration for a `(base, quote)` pair, if any.
    /// @param base Base token address.
    /// @param quote Quote token address.
    pub fn get_pair_config(env: Env, base: Address, quote: Address) -> Option<PairConfig> {
        env.storage()
            .instance()
            .get(&DataKey::PairConfig(base, quote))
    }

    /// @notice Returns the last accepted state for a `(base, quote)` pair.
    /// @dev Read-only. This function does not write storage.
    ///
    ///      Freshness: returns `Ok` when
    ///      `ledger.timestamp() - last_updated_ts <= max_staleness_seconds`.
    ///
    ///      Once the price is stale, the error distinguishes a transient miss
    ///      from a dead feed:
    ///      - `PriceTooOld` while the price has been stale for at most
    ///        `max_stale_before_halt × max_staleness_seconds` seconds, and
    ///        whenever that threshold is `0` (halting disabled).
    ///      - `PairHalted` when it has been stale for longer than
    ///        `max_stale_before_halt × max_staleness_seconds`.
    ///
    ///      Consecutive reads are not the signal. Soroban discards storage
    ///      writes from an invocation that returns `Err`, so a counter
    ///      incremented here could never survive. Halt is derived from
    ///      `PairState.last_updated_ts` and the pair config, both written by
    ///      successful admin or source calls.
    ///
    ///      A successful authorised `push_price` clears the halt by advancing
    ///      `last_updated_ts` back inside the freshness window.
    ///
    /// Access: any caller. No authorisation required.
    /// @param base Base token address.
    /// @param quote Quote token address.
    /// @return `Ok(PairState)` if the price is fresh. `Err(PriceTooOld)` if it
    ///         is stale but not yet halted. `Err(PairHalted)` if the feed has
    ///         been stale longer than the configured threshold.
    ///         `Err(PairNotConfigured)` if the pair is missing or disabled.
    pub fn get_pair_state(
        env: Env,
        base: Address,
        quote: Address,
    ) -> Result<PairState, OracleError> {
        let state = env
            .storage()
            .instance()
            .get::<_, PairState>(&DataKey::PairState(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        let cfg = env
            .storage()
            .instance()
            .get::<_, PairConfig>(&DataKey::PairConfig(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        if !cfg.enabled {
            return Err(OracleError::PairNotConfigured);
        }

        let now = env.ledger().timestamp();
        let age = now.saturating_sub(state.last_updated_ts);
        if age > cfg.max_staleness_seconds {
            return Err(stale_status(
                age,
                cfg.max_staleness_seconds,
                cfg.max_stale_before_halt,
            ));
        }

        Ok(state)
    }

    /// @notice Returns the configured owner.
    pub fn get_owner(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::Owner)
    }

    /// @notice Returns whether an address is an authorized oracle source.
    /// @param addr Address to check.
    pub fn is_source_address(env: Env, addr: Address) -> bool {
        is_source(&env, &addr)
    }

    /// @notice Returns the last accepted state for a pair, or an error if
    ///         the price is older than `max_age_seconds`.
    ///
    /// The auto-generated client also exposes a panicking `get_price_checked`
    /// variant for callers that prefer a hard failure on stale prices.
    ///
    /// # Arguments
    /// * `base` - Base token address.
    /// * `quote` - Quote token address.
    /// * `max_age_seconds` - Maximum acceptable age of the price in seconds.
    ///
    /// # Returns
    /// - `Ok(PairState)` when a non-stale price exists.
    /// - `Err(PairNotConfigured)` if no price has ever been pushed.
    /// - `Err(PriceTooOld)` if `now - last_updated_ts > max_age_seconds`.
    pub fn get_price_checked(
        env: Env,
        base: Address,
        quote: Address,
        max_age_seconds: u64,
    ) -> Result<PairState, OracleError> {
        let state: PairState = env
            .storage()
            .instance()
            .get(&DataKey::PairState(base.clone(), quote.clone()))
            .ok_or(OracleError::PairNotConfigured)?;

        let age = env
            .ledger()
            .timestamp()
            .saturating_sub(state.last_updated_ts);
        if age > max_age_seconds {
            return Err(OracleError::PriceTooOld);
        }

        Ok(state)
    }

    // ------------------------------------------------------------------------
    // Admin transfer (two-step)
    // ------------------------------------------------------------------------

    /// @notice Proposes a new owner. Must be accepted via `accept_ownership`.
    /// @dev Only the current owner may call this. The pending owner is stored
    ///      but has no privileges until they accept.
    ///      Emits event `("oracle", "propose")` with the new_owner address.
    /// @param caller    Current owner; must authenticate.
    /// @param new_owner Proposed new owner address.
    pub fn propose_ownership(
        env: Env,
        caller: Address,
        new_owner: Address,
    ) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;
        env.storage()
            .instance()
            .set(&DataKey::PendingOwner, &new_owner);

        env.events().publish(
            (symbol_short!("oracle"), symbol_short!("propose")),
            &new_owner,
        );

        Ok(())
    }

    /// @notice Accepts a pending ownership transfer.
    /// @dev The caller must be the pending owner.
    ///      Emits event `("oracle", "owner")` with the new owner address.
    /// @param caller Must be the pending owner; must authenticate.
    pub fn accept_ownership(env: Env, caller: Address) -> Result<(), OracleError> {
        require_initialized(&env)?;
        caller.require_auth();

        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingOwner)
            .ok_or(OracleError::NotAuthorized)?;

        if caller != pending {
            return Err(OracleError::NotAuthorized);
        }

        env.storage().instance().set(&DataKey::Owner, &caller);
        env.storage().instance().remove(&DataKey::PendingOwner);

        env.events()
            .publish((symbol_short!("oracle"), symbol_short!("owner")), &caller);

        Ok(())
    }

    /// @notice Cancels a pending ownership transfer.
    /// @dev Only the current owner may call this.
    ///      Emits event `("oracle", "cancel")` with the pending owner address.
    /// @param caller Current owner; must authenticate.
    pub fn cancel_ownership_transfer(env: Env, caller: Address) -> Result<(), OracleError> {
        require_admin(&env, &caller)?;

        if let Some(pending) = env
            .storage()
            .instance()
            .get::<_, Address>(&DataKey::PendingOwner)
        {
            env.storage().instance().remove(&DataKey::PendingOwner);
            env.events()
                .publish((symbol_short!("oracle"), symbol_short!("cancel")), &pending);
        }

        Ok(())
    }
}
