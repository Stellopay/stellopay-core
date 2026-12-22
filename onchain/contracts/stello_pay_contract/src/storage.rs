//! Storage layout and the contract's Soroban state-archival strategy.
//!
//! # Archival prevention
//!
//! Soroban archives ledger entries whose time-to-live (TTL) lapses. An archived
//! persistent entry is not readable until it is explicitly restored, and an
//! archived instance entry takes the whole contract with it. Because escrow
//! balances and agreement records live in persistent storage, an entry that is
//! allowed to lapse can make a claim fail against a live, funded agreement.
//!
//! To prevent that, every persistent read and write in this crate is routed
//! through the TTL-bumping accessors in this module:
//!
//! * [`persistent_get`] — reads a value and, when present, bumps its TTL.
//! * [`persistent_set`] — writes a value and bumps its TTL.
//! * [`persistent_has`] / [`persistent_remove`] — presence checks and deletes
//!   (neither has a TTL to extend).
//! * [`extend_instance_ttl`] — bumps the contract instance entry, called from
//!   every `#[contractimpl]` entrypoint.
//!
//! The thresholds [`PERSISTENT_TTL_THRESHOLD`] and [`PERSISTENT_BUMP_AMOUNT`]
//! are the single source of truth for both persistent and instance entries.
//! [`extend_persistent_ttl`] remains the low-level primitive and is a no-op for
//! absent keys.
//!
//! # Enforcement
//!
//! `tests/test_state_archival_ttl.rs` scans `src/` and fails if any production
//! module touches `env.storage().persistent()` or `env.storage().instance()`
//! outside this file, so new code cannot silently bypass the layer.
//!
//! # Rent and abuse
//!
//! TTL extensions only ever extend keys the contract itself already owns and
//! writes; a caller cannot make the contract pay to keep an arbitrary
//! adversarial entry alive, and the caller's transaction fee covers the rent of
//! every extension. The same is true of the instance bump: it extends only the
//! contract's own instance entry.

use soroban_sdk::{contracterror, contracttype, Address, Env, Vec};

/// Maximum caller-supplied batch size accepted by batch entrypoints.
///
/// The ceiling is intentionally set to 20 because `tests/gas_benchmarks.rs`
/// measures `batch_claim_milestones` at N = 20 and keeps that path under the
/// committed regression threshold. Keeping all batch creation and claim
/// entrypoints at the same cap gives callers one documented limit and prevents
/// late Soroban resource exhaustion after partial state changes.
pub const MAX_BATCH_SIZE: u32 = 20;

/// Number of ledgers below which a long-lived persistent entry is bumped.
///
/// Under Soroban's state-archival model, persistent entries that are not bumped
/// can be archived once their time-to-live (TTL) lapses, which would make active
/// payroll agreements, escrow balances, and employee records inaccessible
/// mid-lifecycle. When a long-lived key's remaining TTL drops below this
/// threshold, [`extend_persistent_ttl`] extends it back up to
/// [`PERSISTENT_BUMP_AMOUNT`].
///
/// ~30 days at 5s/ledger (≈ 17,280 ledgers/day).
pub const PERSISTENT_TTL_THRESHOLD: u32 = 30 * 17_280;

/// Target TTL (in ledgers) that long-lived persistent keys are extended to.
///
/// ~90 days at 5s/ledger. Kept comfortably above [`PERSISTENT_TTL_THRESHOLD`] so
/// that a single access well before expiry restores a long runway without
/// bumping on every read.
pub const PERSISTENT_BUMP_AMOUNT: u32 = 90 * 17_280;

/// Bumps the TTL of a single long-lived persistent entry if it exists.
///
/// This is a no-op when the entry is absent. Centralizing the thresholds here
/// keeps the archival strategy consistent across agreements, escrow balances,
/// and employee records. TTL bumps cannot be used to keep adversarial entries
/// alive cheaply: they only ever extend keys the contract itself already owns
/// and writes, and the caller pays the rent for the extension.
pub fn extend_persistent_ttl<K>(env: &Env, key: &K)
where
    K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
{
    let storage = env.storage().persistent();
    if storage.has(key) {
        storage.extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_BUMP_AMOUNT);
    }
}

/// Bumps the contract instance TTL.
///
/// The instance entry encompasses the contract code and all instance-scoped storage.
/// Archival of the instance takes the whole contract with it, so this must be called
/// on every entrypoint that mutates meaningful state. The same thresholds as for
/// persistent entries are reused so there is a single source of truth.
pub fn extend_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(PERSISTENT_TTL_THRESHOLD, PERSISTENT_BUMP_AMOUNT);
}

// ============================================================================
// Generic TTL-bumping persistent access layer
// ============================================================================
//
// Approach A: every persistent read and write in the contract is routed
// through these four helpers so the archival strategy cannot be forgotten at a
// call site. They are the only place outside this module that is allowed to
// touch `env.storage().persistent()`; `tests/test_state_archival_ttl.rs`
// enforces that rule against the whole `src/` tree.

/// Read a persistent entry and bump its TTL when the entry exists.
///
/// Mirrors [`soroban_sdk::storage::Persistent::get`] exactly, adding a TTL
/// extension after a successful read. The extension is skipped when the key is
/// absent, preserving [`extend_persistent_ttl`]'s documented no-op behaviour.
pub fn persistent_get<K, V>(env: &Env, key: &K) -> Option<V>
where
    K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
    V: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>,
    V::Error: core::fmt::Debug,
{
    let storage = env.storage().persistent();
    let value = storage.get::<K, V>(key);
    if value.is_some() {
        storage.extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_BUMP_AMOUNT);
    }
    value
}

/// Write a persistent entry and bump its TTL.
///
/// The entry exists immediately after `set`, so the TTL extension is
/// unconditional and does not need a preceding `has` probe.
pub fn persistent_set<K, V>(env: &Env, key: &K, value: &V)
where
    K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
    V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
{
    let storage = env.storage().persistent();
    storage.set(key, value);
    storage.extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_BUMP_AMOUNT);
}

/// Returns whether a persistent entry exists.
///
/// No TTL extension is performed here: a key that is absent has no TTL to
/// extend, and a key that is present is either about to be written (which bumps
/// it via [`persistent_set`]) or only probed for existence.
pub fn persistent_has<K>(env: &Env, key: &K) -> bool
where
    K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
{
    env.storage().persistent().has(key)
}

/// Remove a persistent entry.
///
/// Deleting an entry makes its TTL irrelevant, so no extension is performed.
pub fn persistent_remove<K>(env: &Env, key: &K)
where
    K: soroban_sdk::IntoVal<Env, soroban_sdk::Val>,
{
    env.storage().persistent().remove(key);
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Milestone {
    pub id: u32,
    pub amount: i128,
    pub approved: bool,
    pub claimed: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaymentType {
    LumpSum,
    MilestoneBased,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RateLimiterContractState {
    Uninitialized,
    Unset,
    Set(Address),
}

/// Core milestone agreement structure
#[contracttype]
#[derive(Clone, Debug)]
pub struct MilestoneAgreement {
    pub id: u128,
    pub employer: Address,
    pub contributor: Address,
    pub token: Address,
    pub payment_type: PaymentType,
    pub status: AgreementStatus,
    pub total_amount: i128,
}

#[contracttype]
#[derive(Clone)]
pub enum MilestoneKey {
    /// Counter for agreement IDs
    AgreementCounter,
    /// Agreement data: agreement_id -> MilestoneAgreement
    Agreement(u128),
    /// Employer address: agreement_id -> Address
    Employer(u128),
    /// Contributor address: agreement_id -> Address
    Contributor(u128),
    /// Token address: agreement_id -> Address
    Token(u128),
    /// Payment type: agreement_id -> PaymentType
    PaymentType(u128),
    /// Agreement status: agreement_id -> AgreementStatus
    Status(u128),
    /// Total amount: agreement_id -> i128
    TotalAmount(u128),

    // Milestone-specific keys
    /// Number of milestones: agreement_id -> u32
    MilestoneCount(u128),
    /// Milestone amount: (agreement_id, milestone_id) -> i128
    MilestoneAmount(u128, u32),
    /// Milestone approval status: (agreement_id, milestone_id) -> bool
    MilestoneApproved(u128, u32),
    /// Milestone claim status: (agreement_id, milestone_id) -> bool
    MilestoneClaimed(u128, u32),
    /// Milestone rejection status: (agreement_id, milestone_id) -> bool
    ///
    /// Set to `true` by `reject_milestone`. A rejected milestone cannot be
    /// approved or claimed and cannot be rejected again.
    MilestoneRejected(u128, u32),
    /// Milestone expiry status: (agreement_id, milestone_id) -> bool
    ///
    /// Set to `true` by `expire_milestone`. An expired milestone was neither
    /// approved nor claimed before expiry was recorded. It cannot subsequently
    /// be approved, claimed, or rejected, and cannot be expired again.
    MilestoneExpired(u128, u32),
    /// Accounted escrow balance for a milestone agreement: agreement_id -> i128
    ///
    /// Tracks only tokens explicitly deposited via `fund_milestone_agreement`.
    /// Invariant checks use this value so that unrelated token transfers into
    /// the contract address cannot inflate claimable funds.
    MilestoneEscrowBalance(u128),
}

impl Milestone {
    pub fn new(id: u32, amount: i128) -> Self {
        Self {
            id,
            amount,
            approved: false,
            claimed: false,
        }
    }

    pub fn can_claim(&self) -> bool {
        self.approved && !self.claimed
    }
}

/// Operating mode for agreements
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgreementMode {
    /// Escrow mode for freelance/contract work
    Escrow,
    /// Payroll mode for traditional employee payroll
    Payroll,
}

/// Lifecycle states for agreements
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgreementStatus {
    /// Agreement created but not yet funded/activated
    Created,
    /// Agreement is active and payments can be processed
    Active,
    /// Agreement temporarily paused
    Paused,
    /// Agreement cancelled by employer
    Cancelled,
    /// Agreement completed successfully
    Completed,
    /// Agreement in dispute
    Disputed,
}

/// Core agreement structure
#[contracttype]
#[derive(Clone, Debug)]
pub struct Agreement {
    pub id: u128,
    pub employer: Address,
    pub token: Address,
    pub mode: AgreementMode,
    pub status: AgreementStatus,
    pub total_amount: i128,
    pub paid_amount: i128,
    pub created_at: u64,
    pub activated_at: Option<u64>,
    pub cancelled_at: Option<u64>,
    pub grace_period_seconds: u64,
    pub dispute_status: DisputeStatus,
    pub dispute_raised_at: Option<u64>,
    // Time-based payment fields (for escrow mode)
    pub amount_per_period: Option<i128>,
    pub period_seconds: Option<u64>,
    pub num_periods: Option<u32>,
    pub claimed_periods: Option<u32>,
}

/// Employee info within an agreement
#[contracttype]
#[derive(Clone, Debug)]
pub struct EmployeeInfo {
    pub address: Address,
    pub salary_per_period: i128,
    pub added_at: u64,
}

/// Storage keys
#[contracttype]
#[derive(Clone)]
pub enum StorageKey {
    /// Contract owner
    Owner,
    /// Linked RBAC contract address (source of truth for Admin authorization).
    RbacContract,
    /// Storage schema version for upgrade/migration coordination.
    ContractVersion,
    /// Agreement by ID
    Agreement(u128),
    /// List of employees for an agreement
    AgreementEmployees(u128),
    /// Next agreement ID counter
    NextAgreementId,
    /// List of agreement IDs for an employer
    EmployerAgreements(Address),
    /// Dispute Status
    DisputeStatus(u128),
    DisputeRaisedAt(u128),
    Arbiter,
    /// Emergency pause state
    EmergencyPause,
    /// Emergency guardians (multi-sig addresses)
    EmergencyGuardians,
    /// Pending emergency pause proposal
    PendingPause,
    /// Pause approvals
    PauseApprovals,
    /// Global admin allowed to update FX rates (e.g. an oracle contract)
    ExchangeRateAdmin,
    /// Optional max age (seconds) for using an FX rate. If set, any rate older
    /// than this value (based on stored `updated_at`) will be considered stale.
    ExchangeRateMaxAgeSeconds,
    /// Optional max single-update deviation expressed in basis points (10000 = 100%).
    /// If set, a new update that changes the rate by more than this fraction
    /// relative to the previous stored rate will be rejected.
    ExchangeRateMaxDeviationBps,
    /// Optional absolute upper-bound on any FX rate (inclusive). If set, any
    /// `set_exchange_rate` call with a rate above this value is rejected as
    /// a sanity guard against oracle bugs or mis-configured rates.
    ExchangeRateMaxRateSanityBound,
    /// Cumulative grace extension (seconds) applied on top of `Agreement::grace_period_seconds`
    /// for cancelled agreements (`agreement_id` -> u64).
    GracePeriodExtensionSeconds(u128),
    /// Owner-configurable caps for `extend_grace_period` (singleton).
    GracePeriodExtensionPolicy,
    /// Address of the deployed multisig contract used for threshold checks.
    MultisigContract,
    /// Minimum payout amount (inclusive) that requires multisig approval for LargePayment.
    LargePaymentThreshold,
    /// Minimum total payout amount (inclusive) that requires multisig approval for
    /// DisputeResolution.
    DisputeResolutionThreshold,
    /// Optional rate limiter contract address for throttling claims.
    RateLimiterContract,
    /// Optional salary adjustment contract address for dynamic salary overrides.
    SalaryAdjustmentContract,
    /// Optional hook contract address that implements MilestoneContractInterface.
    ///
    /// When set, `expire_milestone` calls `on_milestone_expired` on this address
    /// after persisting the expiry flag and emitting `MilestoneExpiredEvent`.
    /// The default no-op on the interface means contracts without an override
    /// are unaffected.  Clear this key to disable hook invocation entirely.
    MilestoneHookContract,
    /// Transient reentrancy guard for the claim paths. Stored in temporary
    /// storage so it is automatically cleared at the end of each transaction;
    /// a panic mid-transfer therefore cannot strand the guard.
    ReentrancyGuard,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum DisputeStatus {
    None,
    Raised,
    Resolved,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PayrollClaimResult {
    pub employee_index: u32,
    pub success: bool,
    pub amount_claimed: i128,
    /// Mirrors the PayrollError discriminant value; 0 = success
    pub error_code: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct BatchPayrollResult {
    pub agreement_id: u128,
    pub total_claimed: i128,
    pub successful_claims: u32,
    pub failed_claims: u32,
    pub results: Vec<PayrollClaimResult>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct MilestoneClaimResult {
    pub milestone_id: u32,
    pub success: bool,
    pub amount_claimed: i128,
    /// 0 = success | 1 = duplicate | 2 = invalid ID | 3 = not approved | 4 = already claimed
    pub error_code: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct BatchMilestoneResult {
    pub agreement_id: u128,
    pub total_claimed: i128,
    pub successful_claims: u32,
    pub failed_claims: u32,
    pub results: Vec<MilestoneClaimResult>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PayrollCreateParams {
    pub token: Address,
    pub grace_period_seconds: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EscrowCreateParams {
    pub contributor: Address,
    pub token: Address,
    pub amount_per_period: i128,
    pub period_seconds: u64,
    pub num_periods: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PayrollCreateResult {
    pub agreement_id: Option<u128>,
    pub success: bool,
    /// Mirrors PayrollError discriminant where applicable; 0 = success
    pub error_code: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExchangeRateInfo {
    pub rate: i128,
    pub updated_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EscrowCreateResult {
    pub agreement_id: Option<u128>,
    pub success: bool,
    /// Mirrors PayrollError discriminant where applicable; 0 = success
    pub error_code: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct BatchPayrollCreateResult {
    pub total_created: u32,
    pub total_failed: u32,
    pub agreement_ids: Vec<u128>,
    pub results: Vec<PayrollCreateResult>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct BatchEscrowCreateResult {
    pub total_created: u32,
    pub total_failed: u32,
    pub agreement_ids: Vec<u128>,
    pub results: Vec<EscrowCreateResult>,
}

/// Error types for payroll operations.
///
/// # Discriminant stability (append-only convention)
///
/// Every variant is assigned an **explicit `u32` discriminant** that must
/// **never be changed or re-used**.  New variants **must always be appended**
/// with the next available integer — never inserted between or before existing
/// variants — because off-chain indexers, clients, and on-chain error-code
/// fields match on these numeric values across contract upgrades.
///
/// A silently renumbered or repurposed discriminant would cause a downstream
/// system to misinterpret one failure type as another.  The companion test
/// [`test_payroll_error_discriminants_stable`] (in the `tests` module below)
/// locks every current variant's value and will fail if any is altered.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum PayrollError {
    /// A dispute has already been raised for this agreement (code 1).
    ///
    /// Raised when `raise_dispute` is called on an agreement that already has
    /// an active or previously raised dispute.
    DisputeAlreadyRaised = 1,
    /// The agreement is not currently within its post-cancellation grace period (code 2).
    ///
    /// Raised when a grace-period-only operation (such as raising a dispute or
    /// claiming during grace) is attempted before cancellation or after the
    /// grace window has elapsed.
    NotInGracePeriod = 2,
    /// The caller is neither the employer nor an employee/contributor of the agreement (code 3).
    ///
    /// Raised by party-restricted entrypoints such as `raise_dispute`.
    NotParty = 3,
    /// The caller is not the configured dispute arbiter (code 4).
    ///
    /// Raised when a non-arbiter attempts to invoke `resolve_dispute`.
    NotArbiter = 4,
    /// The requested dispute payout or refund amounts are invalid (code 5).
    ///
    /// Raised when `pay_employee` or `refund_employer` is negative, overflows,
    /// or exceeds the available escrow balance for the agreement.
    InvalidPayout = 5,
    /// The agreement currently has an unresolved dispute (code 6).
    ///
    /// Raised when an operation that cannot proceed while a dispute is active
    /// (such as finalizing the grace period or claiming) is attempted.
    ActiveDispute = 6,
    /// No agreement exists for the supplied `agreement_id` (code 7).
    AgreementNotFound = 7,
    /// No active dispute exists for the agreement (code 8).
    ///
    /// Raised when `resolve_dispute` or `resolve_dispute_multisig` is called
    /// on an agreement that is not in a disputed state.
    NoDispute = 8,
    /// The agreement has no employee/contributor assigned (code 9).
    ///
    /// Raised when an operation requires a contributor or employee record that
    /// is missing on the agreement.
    NoEmployee = 9,
    /// The agreement has not been activated yet (code 10).
    ///
    /// Raised when an operation requiring an active agreement is called while
    /// the agreement is still in its initial created state.
    NotActivated = 10,
    /// The caller is not authorized to perform this operation (code 11).
    ///
    /// Raised when owner-, employer-, or role-restricted entrypoints are called
    /// by an unauthorized address.
    Unauthorized = 11,
    /// The supplied employee index is out of bounds for the agreement (code 12).
    ///
    /// Raised when claiming or querying an employee index that does not exist
    /// in the agreement's employee list.
    InvalidEmployeeIndex = 12,
    /// Supplied input parameters or stored agreement data failed validation (code 13).
    InvalidData = 13,
    /// A token transfer failed during funding, claiming, or refunding (code 14).
    TransferFailed = 14,
    /// The agreement's escrow balance is insufficient to cover the requested payout (code 15).
    InsufficientEscrowBalance = 15,
    /// No elapsed, unclaimed payroll periods are currently available to claim (code 16).
    NoPeriodsToClaim = 16,
    /// The agreement is not in the activated state required for claiming or lifecycle actions (code 17).
    AgreementNotActivated = 17,
    /// The agreement's mode does not support the requested operation (code 18).
    ///
    /// Raised, for example, when a payroll-only entrypoint is called on an
    /// escrow agreement or vice versa.
    InvalidAgreementMode = 18,
    /// The agreement is currently paused and cannot be claimed from (code 19).
    AgreementPaused = 19,
    /// All scheduled periods for the agreement or employee have already been claimed (code 20).
    AllPeriodsClaimed = 20,
    /// The per-period payment amount must be strictly positive (code 21).
    ///
    /// Raised when creating an agreement or adding an employee with
    /// `amount_per_period <= 0`.
    ZeroAmountPerPeriod = 21,
    /// The period duration in seconds must be strictly positive (code 22).
    ///
    /// Raised when creating a payroll or escrow agreement with `period_seconds == 0`.
    ZeroPeriodDuration = 22,
    /// The number of payment periods must be strictly positive (code 23).
    ///
    /// Raised when creating an agreement with `num_periods == 0`.
    ZeroNumPeriods = 23,
    /// The contract is currently halted by an emergency pause (code 24).
    ///
    /// Raised when state-mutating entrypoints are called while emergency pause
    /// is active.
    EmergencyPaused = 24,
    /// The caller is not a configured emergency guardian (code 25).
    ///
    /// Raised when a non-guardian attempts to trigger `emergency_pause`.
    NotGuardian = 25,
    /// The emergency-pause timelock has not yet elapsed (code 26).
    ///
    /// Raised when `emergency_unpause` is called before `timelock_end`.
    TimelockActive = 26,
    /// The supplied emergency-pause timelock duration is invalid (code 27).
    ///
    /// Raised when `emergency_pause` is called with an out-of-range timelock.
    InvalidTimelock = 27,
    /// The operation exceeds the configured multisig threshold and requires multisig approval (code 28).
    ///
    /// Raised when a high-value claim or dispute resolution is invoked directly
    /// without going through the configured multisig contract.
    MultisigApprovalRequired = 28,
    /// Missing or unconfigured FX rate for a currency pair
    ExchangeRateNotFound = 29,
    /// Arithmetic overflow/underflow during FX conversion
    ExchangeRateOverflow = 30,
    /// Invalid, stale, or out-of-bounds FX rate or conversion output
    ExchangeRateInvalid = 31,
    /// Grace extension arguments invalid (zero, overflow, wrong status, unauthorized)
    GraceExtensionInvalid = 32,
    /// Extension would exceed owner-configured cumulative cap
    GraceExtensionCapExceeded = 33,
    /// Rate limiter rejected the call (too many requests for the caller).
    RateLimited = 34,
    /// Caller supplied more than `MAX_BATCH_SIZE` batch items.
    BatchTooLarge = 35,
    /// Milestone amount must be strictly positive.
    MilestoneAmountInvalid = 36,
    /// Milestone agreement is not in a valid status for the requested operation.
    MilestoneAgreementInvalidStatus = 37,
    /// Referenced milestone (or its agreement record) was not found.
    MilestoneNotFound = 38,
    /// Milestone has already been approved.
    MilestoneAlreadyApproved = 39,
    /// Milestone has not been approved yet.
    MilestoneNotApproved = 40,
    /// Milestone has already been claimed.
    MilestoneAlreadyClaimed = 41,
    /// An employee with the same address is already present in the agreement's
    /// employee list. Adding it again would create two salary entries and break
    /// the 1:1 employee-to-index mapping, so the duplicate add is rejected.
    EmployeeAlreadyExists = 42,
    /// A reentrant call into a guarded claim path was detected. The transient
    /// reentrancy guard was already set, indicating an in-progress claim
    /// re-entered (e.g. via a hostile or hook-enabled token during transfer).
    ReentrancyDetected = 43,
    /// `set_arbiter` rejected the assignment: the caller attempted to
    /// self-appoint (caller == arbiter), or the supplied arbiter is identical
    /// to the currently-set arbiter (no-op duplicate assignment).
    InvalidArbiter = 44,
    /// The milestone has already been rejected by the employer.
    /// Re-rejecting is idempotent-safe via an error so callers know the
    /// milestone was not transitioned again.
    MilestoneAlreadyRejected = 45,
    /// Cannot reject a milestone that has already been approved.
    MilestoneApprovedCannotReject = 46,
    /// Cannot reject a milestone that has already been claimed.
    MilestoneClaimedCannotReject = 47,
    /// The milestone has already been expired via `expire_milestone`.
    /// Re-expiring is idempotent-safe via an error so callers know the
    /// milestone was not transitioned again.
    MilestoneAlreadyExpired = 48,
    /// The rejection reason must be non-empty and contain at least one
    /// non-whitespace character.  Callers must provide a meaningful
    /// justification so that off-chain indexers and dispute reviewers
    /// can reconstruct the audit trail.
    MilestoneRejectionReasonEmpty = 49,
    /// Milestone agreement must have at least one milestone. Creating an
    /// agreement without milestones leaves storage waste with no possible
    /// payout path, so the operation is rejected at creation time.
    EmptyMilestoneList = 50,
}

/// Caps for how much a cancelled agreement's grace/dispute window may be extended on-chain.
///
/// Extensions are stored separately from `Agreement::grace_period_seconds` so existing
/// agreements keep their original base grace while allowing audited, bounded extensions.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GracePeriodExtensionPolicy {
    /// Maximum cumulative extra seconds as basis points of the agreement's base
    /// `grace_period_seconds` at extension time (e.g. `10000` = up to 100% extra).
    pub max_cumulative_extension_bps: u32,
    /// Upper bound on `additional_seconds` for a single `extend_grace_period` call.
    pub max_extension_per_call_seconds: u64,
}

/// Emergency pause state
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmergencyPause {
    pub is_paused: bool,
    pub paused_at: Option<u64>,
    pub paused_by: Option<Address>,
    pub timelock_end: Option<u64>,
}

/// Storage keys for the payroll claiming system.
#[derive(Clone)]
#[contracttype]
pub enum DataKey {
    /// Maps agreement ID to the number of employees in that agreement
    /// Key: AgreementEmployeeCount(u128)
    /// Value: u32
    AgreementEmployeeCount(u128),

    /// Maps agreement ID and employee index to employee address
    /// Key: AgreementEmployee(u128, u32)
    /// Value: Address
    AgreementEmployee(u128, u32),

    /// Maps agreement ID and employee index to salary per period
    /// Key: EmployeeSalary(u128, u32)
    /// Value: i128
    EmployeeSalary(u128, u32),

    /// Maps agreement ID and employee index to number of claimed periods
    /// Key: EmployeeClaimedPeriods(u128, u32)
    /// Value: u32
    EmployeeClaimedPeriods(u128, u32),

    /// Maps agreement ID to activation timestamp
    /// Key: AgreementActivationTime(u128)
    /// Value: u64
    AgreementActivationTime(u128),

    /// Maps agreement ID to period duration in seconds
    /// Key: AgreementPeriodDuration(u128)
    /// Value: u64
    AgreementPeriodDuration(u128),

    /// Maps agreement ID to token address
    /// Key: AgreementToken(u128)
    /// Value: Address
    AgreementToken(u128),

    /// Maps agreement ID to total paid amount
    /// Key: AgreementPaidAmount(u128)
    /// Value: i128
    AgreementPaidAmount(u128),

    /// Maps agreement ID and token to escrow balance
    /// Key: AgreementEscrowBalance(u128, Address)
    /// Value: i128
    AgreementEscrowBalance(u128, Address),

    /// Maps a currency pair (base, quote) to a fixed-point exchange rate.
    ///
    /// The stored value represents `quote_per_base * FX_SCALE`, where
    /// `FX_SCALE` is a global fixed-point scaling factor used by the
    /// multi-currency conversion helpers.
    ///
    /// Key: ExchangeRate(Address, Address)
    /// Value: ExchangeRateInfo { rate: i128, updated_at: u64 }
    ExchangeRate(Address, Address),

    /// Tracks whether the grace period for an agreement has been finalized.
    ///
    /// Once set, `finalize_grace_period` becomes a no-op for that agreement,
    /// preventing duplicate refunds and duplicate event emissions.
    /// Key: AgreementGracePeriodFinalized(u128)
    /// Value: ()  (presence = finalized)
    AgreementGracePeriodFinalized(u128),
}

impl DataKey {
    /// Get the number of employees in an agreement
    pub fn get_employee_count(env: &Env, agreement_id: u128) -> u32 {
        let key: DataKey = DataKey::AgreementEmployeeCount(agreement_id);
        env.storage().persistent().get(&key).unwrap_or(0u32)
    }

    /// Set the number of employees in an agreement
    pub fn set_employee_count(env: &Env, agreement_id: u128, count: u32) {
        let key: DataKey = DataKey::AgreementEmployeeCount(agreement_id);
        env.storage().persistent().set(&key, &count);
        extend_persistent_ttl(env, &key);
    }

    /// Get employee address at a specific index in an agreement
    pub fn get_employee(env: &Env, agreement_id: u128, employee_index: u32) -> Option<Address> {
        let key: DataKey = DataKey::AgreementEmployee(agreement_id, employee_index);
        env.storage().persistent().get(&key)
    }

    /// Set employee address at a specific index in an agreement
    pub fn set_employee(env: &Env, agreement_id: u128, employee_index: u32, employee: &Address) {
        let key: DataKey = DataKey::AgreementEmployee(agreement_id, employee_index);
        env.storage().persistent().set(&key, employee);
        extend_persistent_ttl(env, &key);
    }

    /// Get salary per period for an employee at a specific index
    pub fn get_employee_salary(env: &Env, agreement_id: u128, employee_index: u32) -> Option<i128> {
        let key: DataKey = DataKey::EmployeeSalary(agreement_id, employee_index);
        env.storage().persistent().get(&key)
    }

    /// Set salary per period for an employee at a specific index, bumping its TTL.
    pub fn set_employee_salary(env: &Env, agreement_id: u128, employee_index: u32, salary: i128) {
        let key: DataKey = DataKey::EmployeeSalary(agreement_id, employee_index);
        env.storage().persistent().set(&key, &salary);
        extend_persistent_ttl(env, &key);
    }

    /// Get number of claimed periods for an employee at a specific index
    pub fn get_employee_claimed_periods(env: &Env, agreement_id: u128, employee_index: u32) -> u32 {
        let key: DataKey = DataKey::EmployeeClaimedPeriods(agreement_id, employee_index);
        env.storage().persistent().get(&key).unwrap_or(0u32)
    }

    /// Set number of claimed periods for an employee at a specific index
    pub fn set_employee_claimed_periods(
        env: &Env,
        agreement_id: u128,
        employee_index: u32,
        periods: u32,
    ) {
        let key: DataKey = DataKey::EmployeeClaimedPeriods(agreement_id, employee_index);
        env.storage().persistent().set(&key, &periods);
        extend_persistent_ttl(env, &key);
    }

    /// Get activation timestamp for an agreement
    pub fn get_agreement_activation_time(env: &Env, agreement_id: u128) -> Option<u64> {
        let key: DataKey = DataKey::AgreementActivationTime(agreement_id);
        env.storage().persistent().get(&key)
    }

    /// Set activation timestamp for an agreement
    pub fn set_agreement_activation_time(env: &Env, agreement_id: u128, timestamp: u64) {
        let key: DataKey = DataKey::AgreementActivationTime(agreement_id);
        env.storage().persistent().set(&key, &timestamp);
        extend_persistent_ttl(env, &key);
    }

    /// Get period duration in seconds for an agreement
    pub fn get_agreement_period_duration(env: &Env, agreement_id: u128) -> Option<u64> {
        let key: DataKey = DataKey::AgreementPeriodDuration(agreement_id);
        env.storage().persistent().get(&key)
    }

    /// Set period duration in seconds for an agreement
    pub fn set_agreement_period_duration(env: &Env, agreement_id: u128, duration: u64) {
        let key: DataKey = DataKey::AgreementPeriodDuration(agreement_id);
        env.storage().persistent().set(&key, &duration);
        extend_persistent_ttl(env, &key);
    }

    /// Get token address for an agreement
    pub fn get_agreement_token(env: &Env, agreement_id: u128) -> Option<Address> {
        let key: DataKey = DataKey::AgreementToken(agreement_id);
        env.storage().persistent().get(&key)
    }

    /// Set token address for an agreement
    pub fn set_agreement_token(env: &Env, agreement_id: u128, token: &Address) {
        let key: DataKey = DataKey::AgreementToken(agreement_id);
        env.storage().persistent().set(&key, token);
        extend_persistent_ttl(env, &key);
    }

    /// Get total paid amount for an agreement
    pub fn get_agreement_paid_amount(env: &Env, agreement_id: u128) -> i128 {
        let key: DataKey = DataKey::AgreementPaidAmount(agreement_id);
        env.storage().persistent().get(&key).unwrap_or(0i128)
    }

    /// Set total paid amount for an agreement
    pub fn set_agreement_paid_amount(env: &Env, agreement_id: u128, amount: i128) {
        let key: DataKey = DataKey::AgreementPaidAmount(agreement_id);
        env.storage().persistent().set(&key, &amount);
        extend_persistent_ttl(env, &key);
    }

    /// Get escrow balance for an agreement and token.
    ///
    /// Bumps the entry's TTL on read so an escrow balance that is referenced but
    /// not rewritten for a long time does not get archived.
    pub fn get_agreement_escrow_balance(env: &Env, agreement_id: u128, token: &Address) -> i128 {
        let key: DataKey = DataKey::AgreementEscrowBalance(agreement_id, token.clone());
        let balance = env.storage().persistent().get(&key).unwrap_or(0i128);
        extend_persistent_ttl(env, &key);
        balance
    }

    /// Set escrow balance for an agreement and token, bumping its TTL.
    pub fn set_agreement_escrow_balance(
        env: &Env,
        agreement_id: u128,
        token: &Address,
        amount: i128,
    ) {
        let key: DataKey = DataKey::AgreementEscrowBalance(agreement_id, token.clone());
        env.storage().persistent().set(&key, &amount);
        extend_persistent_ttl(env, &key);
    }

    /// Get the configured FX rate for a `(base, quote)` currency pair, if any.
    ///
    /// The returned value is an `ExchangeRateInfo` containing the fixed-point
    /// rate `quote_per_base * FX_SCALE` and the `updated_at` ledger timestamp.
    pub fn get_exchange_rate(
        env: &Env,
        base: &Address,
        quote: &Address,
    ) -> Option<ExchangeRateInfo> {
        let key: DataKey = DataKey::ExchangeRate(base.clone(), quote.clone());
        env.storage().persistent().get(&key)
    }

    /// Set the FX rate for a `(base, quote)` currency pair.
    ///
    /// Callers are responsible for enforcing any necessary access control;
    /// this helper writes the rate together with the current ledger timestamp.
    pub fn set_exchange_rate(env: &Env, base: &Address, quote: &Address, rate: i128) {
        let key: DataKey = DataKey::ExchangeRate(base.clone(), quote.clone());
        let info = ExchangeRateInfo {
            rate,
            updated_at: env.ledger().timestamp(),
        };
        env.storage().persistent().set(&key, &info);
        extend_persistent_ttl(env, &key);
    }

    /// Get optional configured max-age (seconds) for FX rates.
    pub fn get_exchange_rate_max_age_seconds(env: &Env) -> Option<u64> {
        env.storage()
            .persistent()
            .get(&StorageKey::ExchangeRateMaxAgeSeconds)
    }

    /// Set optional configured max-age (seconds) for FX rates.
    pub fn set_exchange_rate_max_age_seconds(env: &Env, seconds: u64) {
        env.storage()
            .persistent()
            .set(&StorageKey::ExchangeRateMaxAgeSeconds, &seconds);
        extend_persistent_ttl(env, &StorageKey::ExchangeRateMaxAgeSeconds);
    }

    /// Get optional configured max single-update deviation in basis points.
    pub fn get_exchange_rate_max_deviation_bps(env: &Env) -> Option<u32> {
        env.storage()
            .persistent()
            .get(&StorageKey::ExchangeRateMaxDeviationBps)
    }

    /// Set optional configured max single-update deviation in basis points.
    pub fn set_exchange_rate_max_deviation_bps(env: &Env, bps: u32) {
        env.storage()
            .persistent()
            .set(&StorageKey::ExchangeRateMaxDeviationBps, &bps);
        extend_persistent_ttl(env, &StorageKey::ExchangeRateMaxDeviationBps);
    }

    /// Get optional absolute upper-bound sanity limit for FX rates.
    pub fn get_exchange_rate_max_rate_sanity_bound(env: &Env) -> Option<i128> {
        env.storage()
            .persistent()
            .get(&StorageKey::ExchangeRateMaxRateSanityBound)
    }

    /// Set optional absolute upper-bound sanity limit for FX rates.
    pub fn set_exchange_rate_max_rate_sanity_bound(env: &Env, max_rate: i128) {
        env.storage()
            .persistent()
            .set(&StorageKey::ExchangeRateMaxRateSanityBound, &max_rate);
        extend_persistent_ttl(env, &StorageKey::ExchangeRateMaxRateSanityBound);
    }

    /// Marks an agreement's grace period as finalized.
    pub fn set_agreement_grace_period_finalized(env: &Env, agreement_id: u128) {
        let key = DataKey::AgreementGracePeriodFinalized(agreement_id);
        env.storage().persistent().set(&key, &());
        extend_persistent_ttl(env, &key);
    }

    /// Returns `true` if the agreement's grace period has been finalized.
    pub fn is_agreement_grace_period_finalized(env: &Env, agreement_id: u128) -> bool {
        let key = DataKey::AgreementGracePeriodFinalized(agreement_id);
        env.storage().persistent().has(&key)
    }
}

// ============================================================================
// MilestoneKey typed accessors (TTL-bumped writes)
// ============================================================================

impl MilestoneKey {
    /// Write `AgreementCounter` and bump its TTL.
    pub fn set_agreement_counter(env: &Env, counter: u128) {
        env.storage()
            .persistent()
            .set(&MilestoneKey::AgreementCounter, &counter);
        extend_persistent_ttl(env, &MilestoneKey::AgreementCounter);
    }

    /// Write the employer for a milestone agreement and bump TTL.
    pub fn set_employer(env: &Env, agreement_id: u128, employer: &Address) {
        let key = MilestoneKey::Employer(agreement_id);
        env.storage().persistent().set(&key, employer);
        extend_persistent_ttl(env, &key);
    }

    /// Write the contributor for a milestone agreement and bump TTL.
    pub fn set_contributor(env: &Env, agreement_id: u128, contributor: &Address) {
        let key = MilestoneKey::Contributor(agreement_id);
        env.storage().persistent().set(&key, contributor);
        extend_persistent_ttl(env, &key);
    }

    /// Write the token address for a milestone agreement and bump TTL.
    pub fn set_token(env: &Env, agreement_id: u128, token: &Address) {
        let key = MilestoneKey::Token(agreement_id);
        env.storage().persistent().set(&key, token);
        extend_persistent_ttl(env, &key);
    }

    /// Write the payment type for a milestone agreement and bump TTL.
    pub fn set_payment_type(env: &Env, agreement_id: u128, payment_type: &PaymentType) {
        let key = MilestoneKey::PaymentType(agreement_id);
        env.storage().persistent().set(&key, payment_type);
        extend_persistent_ttl(env, &key);
    }

    /// Write the status for a milestone agreement and bump TTL.
    pub fn set_status(env: &Env, agreement_id: u128, status: &AgreementStatus) {
        let key = MilestoneKey::Status(agreement_id);
        env.storage().persistent().set(&key, status);
        extend_persistent_ttl(env, &key);
    }

    /// Write the total amount for a milestone agreement and bump TTL.
    pub fn set_total_amount(env: &Env, agreement_id: u128, total: i128) {
        let key = MilestoneKey::TotalAmount(agreement_id);
        env.storage().persistent().set(&key, &total);
        extend_persistent_ttl(env, &key);
    }

    /// Write the milestone count for a milestone agreement and bump TTL.
    pub fn set_milestone_count(env: &Env, agreement_id: u128, count: u32) {
        let key = MilestoneKey::MilestoneCount(agreement_id);
        env.storage().persistent().set(&key, &count);
        extend_persistent_ttl(env, &key);
    }

    /// Write a milestone amount and bump its TTL.
    pub fn set_milestone_amount(env: &Env, agreement_id: u128, milestone_id: u32, amount: i128) {
        let key = MilestoneKey::MilestoneAmount(agreement_id, milestone_id);
        env.storage().persistent().set(&key, &amount);
        extend_persistent_ttl(env, &key);
    }

    /// Write a milestone approved flag and bump its TTL.
    pub fn set_milestone_approved(env: &Env, agreement_id: u128, milestone_id: u32, value: bool) {
        let key = MilestoneKey::MilestoneApproved(agreement_id, milestone_id);
        env.storage().persistent().set(&key, &value);
        extend_persistent_ttl(env, &key);
    }

    /// Write a milestone claimed flag and bump its TTL.
    pub fn set_milestone_claimed(env: &Env, agreement_id: u128, milestone_id: u32, value: bool) {
        let key = MilestoneKey::MilestoneClaimed(agreement_id, milestone_id);
        env.storage().persistent().set(&key, &value);
        extend_persistent_ttl(env, &key);
    }

    /// Write a milestone rejected flag and bump its TTL.
    pub fn set_milestone_rejected(env: &Env, agreement_id: u128, milestone_id: u32, value: bool) {
        let key = MilestoneKey::MilestoneRejected(agreement_id, milestone_id);
        env.storage().persistent().set(&key, &value);
        extend_persistent_ttl(env, &key);
    }

    /// Write a milestone expired flag and bump its TTL.
    pub fn set_milestone_expired(env: &Env, agreement_id: u128, milestone_id: u32, value: bool) {
        let key = MilestoneKey::MilestoneExpired(agreement_id, milestone_id);
        env.storage().persistent().set(&key, &value);
        extend_persistent_ttl(env, &key);
    }

    /// Write the escrow balance for a milestone agreement and bump its TTL.
    pub fn set_milestone_escrow_balance(env: &Env, agreement_id: u128, balance: i128) {
        let key = MilestoneKey::MilestoneEscrowBalance(agreement_id);
        env.storage().persistent().set(&key, &balance);
        extend_persistent_ttl(env, &key);
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// Asserts that every [`PayrollError`] variant retains its expected `u32`
    /// discriminant.  If this test fails after a code change it means a variant
    /// was renumbered, inserted between existing variants, or a previously
    /// assigned value was re-used — all of which break the append-only
    /// convention for off-chain error-code consumers.
    ///
    /// When adding a new error variant, add a corresponding assertion here
    /// with the next integer discriminant.
    #[test]
    fn test_payroll_error_discriminants_stable() {
        assert_eq!(PayrollError::DisputeAlreadyRaised as u32, 1);
        assert_eq!(PayrollError::NotInGracePeriod as u32, 2);
        assert_eq!(PayrollError::NotParty as u32, 3);
        assert_eq!(PayrollError::NotArbiter as u32, 4);
        assert_eq!(PayrollError::InvalidPayout as u32, 5);
        assert_eq!(PayrollError::ActiveDispute as u32, 6);
        assert_eq!(PayrollError::AgreementNotFound as u32, 7);
        assert_eq!(PayrollError::NoDispute as u32, 8);
        assert_eq!(PayrollError::NoEmployee as u32, 9);
        assert_eq!(PayrollError::NotActivated as u32, 10);
        assert_eq!(PayrollError::Unauthorized as u32, 11);
        assert_eq!(PayrollError::InvalidEmployeeIndex as u32, 12);
        assert_eq!(PayrollError::InvalidData as u32, 13);
        assert_eq!(PayrollError::TransferFailed as u32, 14);
        assert_eq!(PayrollError::InsufficientEscrowBalance as u32, 15);
        assert_eq!(PayrollError::NoPeriodsToClaim as u32, 16);
        assert_eq!(PayrollError::AgreementNotActivated as u32, 17);
        assert_eq!(PayrollError::InvalidAgreementMode as u32, 18);
        assert_eq!(PayrollError::AgreementPaused as u32, 19);
        assert_eq!(PayrollError::AllPeriodsClaimed as u32, 20);
        assert_eq!(PayrollError::ZeroAmountPerPeriod as u32, 21);
        assert_eq!(PayrollError::ZeroPeriodDuration as u32, 22);
        assert_eq!(PayrollError::ZeroNumPeriods as u32, 23);
        assert_eq!(PayrollError::EmergencyPaused as u32, 24);
        assert_eq!(PayrollError::NotGuardian as u32, 25);
        assert_eq!(PayrollError::TimelockActive as u32, 26);
        assert_eq!(PayrollError::InvalidTimelock as u32, 27);
        assert_eq!(PayrollError::MultisigApprovalRequired as u32, 28);
        assert_eq!(PayrollError::ExchangeRateNotFound as u32, 29);
        assert_eq!(PayrollError::ExchangeRateOverflow as u32, 30);
        assert_eq!(PayrollError::ExchangeRateInvalid as u32, 31);
        assert_eq!(PayrollError::GraceExtensionInvalid as u32, 32);
        assert_eq!(PayrollError::GraceExtensionCapExceeded as u32, 33);
        assert_eq!(PayrollError::RateLimited as u32, 34);
        assert_eq!(PayrollError::BatchTooLarge as u32, 35);
        assert_eq!(PayrollError::MilestoneAmountInvalid as u32, 36);
        assert_eq!(PayrollError::MilestoneAgreementInvalidStatus as u32, 37);
        assert_eq!(PayrollError::MilestoneNotFound as u32, 38);
        assert_eq!(PayrollError::MilestoneAlreadyApproved as u32, 39);
        assert_eq!(PayrollError::MilestoneNotApproved as u32, 40);
        assert_eq!(PayrollError::MilestoneAlreadyClaimed as u32, 41);
        assert_eq!(PayrollError::EmployeeAlreadyExists as u32, 42);
        assert_eq!(PayrollError::ReentrancyDetected as u32, 43);
        assert_eq!(PayrollError::InvalidArbiter as u32, 44);
        assert_eq!(PayrollError::MilestoneAlreadyRejected as u32, 45);
        assert_eq!(PayrollError::MilestoneApprovedCannotReject as u32, 46);
        assert_eq!(PayrollError::MilestoneClaimedCannotReject as u32, 47);
        assert_eq!(PayrollError::MilestoneAlreadyExpired as u32, 48);
        assert_eq!(PayrollError::MilestoneRejectionReasonEmpty as u32, 49);
        assert_eq!(PayrollError::EmptyMilestoneList as u32, 50);
    }
}
