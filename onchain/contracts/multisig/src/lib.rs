#![no_std]
#![allow(deprecated)] // env.events().publish() — codebase-wide pattern

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, token, Address, BytesN,
    Env, Vec,
};

/// Errors emitted by the multisig contract.
///
/// Uses `#[contracterror]` so that `panic_with_error!` can convert values of
/// this type into the host's `soroban_sdk::Error` representation.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MultisigError {
    /// The WASM hash presented at execution time does not match the hash that
    /// was approved and stored in the original `ContractUpgrade` proposal.
    ContractUpgradeHashMismatch = 1,

    /// A `LargePayment` was proposed with a non-positive amount.
    ///
    /// Amounts must be strictly positive (`amount > 0`).  A zero or negative
    /// value indicates a misconfigured payload and is rejected at proposal
    /// time before any signer can accumulate approvals for it.
    InvalidAmount = 2,

    /// A `LargePayment` or `ContractUpgrade` payload names the multisig
    /// contract itself as the recipient or upgrade target.
    ///
    /// Using the contract's own address as the destination is almost certainly
    /// a configuration error (sending tokens to yourself, or upgrading yourself
    /// through the same contract instance).  These payloads are rejected at
    /// proposal time.
    SelfReferentialRecipient = 3,

    /// A signer set update was attempted to be executed before its timelock delay elapsed.
    TimelockNotElapsed = 4,

    /// No pending signer update proposal exists to execute or cancel.
    NoPendingProposal = 5,

    /// A signer update threshold is zero or exceeds the number of signers.
    InvalidThreshold = 6,

    /// An entry point requiring initialization was called before initialization.
    NotInitialized = 7,

    /// The contract was initialized more than once.
    AlreadyInitialized = 8,

    /// The stored owner is missing.
    OwnerNotSet = 9,

    /// The stored signer set is missing.
    SignersNotSet = 10,

    /// The stored default threshold is missing.
    ThresholdNotSet = 11,

    /// An operation identifier does not refer to a stored operation.
    OperationNotFound = 12,

    /// The operation identifier counter cannot be incremented.
    OperationIdOverflow = 13,

    /// The ledger timestamp plus the configured signer-change delay overflowed.
    TimestampOverflow = 14,

    /// A signer set is empty or contains duplicate addresses.
    InvalidSignerSet = 15,

    /// A guardian set is empty, contains duplicate addresses, or has an invalid threshold.
    InvalidGuardianSet = 16,

    /// A threshold override operation does not have the active quorum.
    ThresholdOverrideRequiresCurrentThreshold = 17,

    /// An operation is no longer pending.
    OperationNotPending = 18,

    /// The caller is neither a current signer nor the owner.
    UnauthorizedSignerOrOwner = 19,

    /// The caller is neither the operation creator nor the owner.
    UnauthorizedOperationCancellation = 20,

    /// A signer-change delay must be greater than zero.
    InvalidDelay = 21,

    /// The caller is not the contract owner.
    UnauthorizedOwner = 22,

    /// The caller is not a configured signer.
    UnauthorizedSigner = 23,

    /// The caller is not a configured emergency guardian.
    UnauthorizedGuardian = 24,

    /// The operation kind is not eligible for emergency execution.
    EmergencyOperationNotEligible = 25,

    /// The required emergency guardian quorum has not approved the operation.
    EmergencyQuorumNotMet = 26,

    /// The signer-set epoch counter cannot be incremented.
    SignerEpochOverflow = 27,
}

#[contract]
pub struct MultisigContract;

/// Stable identifiers used to configure per-operation thresholds.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationType {
    ContractUpgrade,
    LargePayment,
    DisputeResolution,
}

/// Operation kinds supported by the multisig.
///
/// These are intentionally generic so that off-chain automation or
/// higher-level contracts can interpret and act on approved operations.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationKind {
    /// Multi-sig approval for a contract upgrade.
    ///
    /// Tuple layout: (target, new_wasm_hash)
    ContractUpgrade(Address, BytesN<32>),
    /// Direct token payment executed from the multisig wallet.
    ///
    /// Tuple layout: (token, to, amount)
    LargePayment(Address, Address, i128),
    /// Dispute resolution intent for an external payroll-style contract.
    ///
    /// Tuple layout: (payroll_contract, agreement_id, pay_employee, refund_employer)
    DisputeResolution(Address, u128, i128, i128),
    /// Sets or removes the signer threshold override for an operation type.
    ///
    /// Tuple layout: (operation_type, threshold). A `None` threshold removes
    /// the override and restores the default threshold.
    SetThresholdOverride(OperationType, Option<u32>),
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationStatus {
    Pending,
    Executed,
    Cancelled,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operation {
    pub id: u128,
    pub kind: OperationKind,
    pub creator: Address,
    pub status: OperationStatus,
    pub created_at: u64,
    pub executed_at: Option<u64>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignerChangeProposal {
    pub new_signers: Vec<Address>,
    pub new_threshold: u32,
    pub proposed_at: u64,
    pub activation_timestamp: u64,
}

#[contracttype]
#[derive(Clone)]
enum StorageKey {
    Initialized,
    Owner,
    EmergencyGuardians,
    EmergencyThreshold,
    EmergencyApprovals(u128),
    Signers,
    Threshold,
    OperationCounter,
    Operation(u128),
    Approvals(u128),
    ThresholdOverride(OperationType),
    SignerChangeDelay,
    SignerChangeProposal,
    /// Number of signer-set updates executed so far (starts at 0).
    SignerSetEpoch,
    /// Signer-set epoch at which an address most recently joined the set.
    /// Absent for the initial signers (epoch 0).
    SignerJoinedEpoch(Address),
    /// Signer-set epoch at which each entry of `Approvals(id)` was cast, in the
    /// same order. Missing entries (operations approved before this key
    /// existed) read as epoch 0.
    ApprovalEpochs(u128),
}

/// Emitted when a signer proposes a new multisig operation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationProposedEvent {
    /// Unique identifier assigned to the newly proposed operation.
    pub operation_id: u128,
    /// Signer address that proposed the operation.
    pub creator: Address,
}

/// Emitted when a signer approves a pending multisig operation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationApprovedEvent {
    /// Identifier of the pending operation that was approved.
    pub operation_id: u128,
    /// Signer address whose approval produced this event.
    pub signer: Address,
    /// Total approvals recorded for the operation so far, including this one.
    pub approvals: u32,
    /// Effective approval threshold required before the operation may execute.
    pub threshold: u32,
}

/// Emitted when an approved multisig operation is executed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationExecutedEvent {
    /// Identifier of the operation that was executed.
    pub operation_id: u128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmergencyGuardiansUpdatedEvent {
    /// Full guardian set after the update, replacing any previous set.
    pub guardians: Vec<Address>,
    /// Number of guardian approvals now required for an emergency operation.
    pub threshold: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmergencyApprovedEvent {
    /// Identifier of the emergency operation that was approved.
    pub operation_id: u128,
    /// Guardian address whose approval produced this event.
    pub guardian: Address,
    /// Approvals recorded for the operation so far, including this one.
    pub approvals: u32,
    /// Approvals required before the operation may execute.
    pub threshold: u32,
}

/// Emitted when a pending multisig operation is cancelled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationCancelledEvent {
    /// Identifier of the operation that was cancelled.
    pub operation_id: u128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignerUpdateProposedEvent {
    /// List of new signer addresses proposed.
    pub new_signers: Vec<Address>,
    /// New default threshold proposed.
    pub new_threshold: u32,
    /// Timelock delay in seconds required before activation.
    pub delay: u64,
    /// Ledger timestamp at which the proposal becomes executable.
    pub activation_timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignerUpdateExecutedEvent {
    /// Activated list of new signers.
    pub new_signers: Vec<Address>,
    /// Activated new threshold.
    pub new_threshold: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignerUpdateCancelledEvent {
    /// Address of the signer or owner that cancelled the proposal.
    pub cancelled_by: Address,
}

pub const DEFAULT_SIGNER_CHANGE_DELAY: u64 = 7 * 24 * 3600;

fn require_initialized(env: &Env) {
    let initialized = env
        .storage()
        .persistent()
        .get::<_, bool>(&StorageKey::Initialized)
        .unwrap_or(false);
    if !initialized {
        panic_with_error!(env, MultisigError::NotInitialized);
    }
}

fn read_owner(env: &Env) -> Address {
    match env
        .storage()
        .persistent()
        .get::<_, Address>(&StorageKey::Owner)
    {
        Some(owner) => owner,
        None => panic_with_error!(env, MultisigError::OwnerNotSet),
    }
}

fn read_signer_change_delay(env: &Env) -> u64 {
    env.storage()
        .persistent()
        .get::<_, u64>(&StorageKey::SignerChangeDelay)
        .unwrap_or(DEFAULT_SIGNER_CHANGE_DELAY)
}

fn write_signer_change_delay(env: &Env, delay: u64) {
    env.storage()
        .persistent()
        .set(&StorageKey::SignerChangeDelay, &delay);
}

fn read_signer_change_proposal(env: &Env) -> Option<SignerChangeProposal> {
    env.storage()
        .persistent()
        .get::<_, SignerChangeProposal>(&StorageKey::SignerChangeProposal)
}

fn write_signer_change_proposal(env: &Env, proposal: &SignerChangeProposal) {
    env.storage()
        .persistent()
        .set(&StorageKey::SignerChangeProposal, proposal);
}

fn remove_signer_change_proposal(env: &Env) {
    env.storage()
        .persistent()
        .remove(&StorageKey::SignerChangeProposal);
}

fn validate_signers_and_threshold(env: &Env, new_signers: &Vec<Address>, new_threshold: u32) {
    let signer_count = new_signers.len();
    if signer_count == 0 {
        panic_with_error!(env, MultisigError::InvalidSignerSet);
    }
    if new_threshold == 0 || new_threshold > signer_count {
        panic_with_error!(env, MultisigError::InvalidThreshold);
    }

    // Ensure signer list has no duplicates.
    for (i, signer) in new_signers.iter().enumerate() {
        for other in new_signers.iter().skip(i + 1) {
            if signer == other {
                panic_with_error!(env, MultisigError::InvalidSignerSet);
            }
        }
    }
}

fn read_signers(env: &Env) -> Vec<Address> {
    match env
        .storage()
        .persistent()
        .get::<_, Vec<Address>>(&StorageKey::Signers)
    {
        Some(signers) => signers,
        None => panic_with_error!(env, MultisigError::SignersNotSet),
    }
}

fn read_threshold(env: &Env) -> u32 {
    match env
        .storage()
        .persistent()
        .get::<_, u32>(&StorageKey::Threshold)
    {
        Some(threshold) => threshold,
        None => panic_with_error!(env, MultisigError::ThresholdNotSet),
    }
}

fn read_threshold_override(env: &Env, operation_type: &OperationType) -> Option<u32> {
    env.storage()
        .persistent()
        .get(&StorageKey::ThresholdOverride(operation_type.clone()))
}

fn read_effective_threshold(env: &Env, operation_type: &OperationType) -> u32 {
    read_threshold_override(env, operation_type).unwrap_or_else(|| read_threshold(env))
}

fn operation_type(kind: &OperationKind) -> OperationType {
    match kind {
        OperationKind::ContractUpgrade(_, _) => OperationType::ContractUpgrade,
        OperationKind::LargePayment(_, _, _) => OperationType::LargePayment,
        OperationKind::DisputeResolution(_, _, _, _) => OperationType::DisputeResolution,
        OperationKind::SetThresholdOverride(operation_type, _) => operation_type.clone(),
    }
}

fn validate_threshold_override(env: &Env, threshold: &Option<u32>) {
    if let Some(threshold) = threshold {
        let signer_count = read_signers(env).len();
        if *threshold == 0 || *threshold > signer_count {
            panic_with_error!(env, MultisigError::InvalidThreshold);
        }
    }
}

/// Validates the payload of an `OperationKind` at proposal time.
///
/// Rules enforced before any signer approval is recorded:
///
/// | Kind              | Rule                                                          | Error                  |
/// |-------------------|---------------------------------------------------------------|------------------------|
/// | `LargePayment`    | `amount` must be strictly positive (`amount > 0`)            | `InvalidAmount`        |
/// | `LargePayment`    | `to` must not be the multisig contract itself                 | `SelfReferentialRecipient` |
/// | `ContractUpgrade` | `target` must not be the multisig contract itself            | `SelfReferentialRecipient` |
///
/// All other `OperationKind` variants have no payload constraints at proposal
/// time and pass through unconditionally.
fn validate_operation_kind(env: &Env, kind: &OperationKind) {
    match kind {
        OperationKind::LargePayment(_token, to, amount) => {
            if *amount <= 0 {
                panic_with_error!(env, MultisigError::InvalidAmount);
            }
            if to == &env.current_contract_address() {
                panic_with_error!(env, MultisigError::SelfReferentialRecipient);
            }
        }
        OperationKind::ContractUpgrade(target, _hash) => {
            if target == &env.current_contract_address() {
                panic_with_error!(env, MultisigError::SelfReferentialRecipient);
            }
        }
        // DisputeResolution and SetThresholdOverride have no payload
        // constraints enforced at proposal time.
        OperationKind::DisputeResolution(_, _, _, _)
        | OperationKind::SetThresholdOverride(_, _) => {}
    }
}

fn is_signer(env: &Env, addr: &Address) -> bool {
    read_signers(env).iter().any(|signer| signer == *addr)
}

fn next_operation_id(env: &Env) -> u128 {
    let current = env
        .storage()
        .persistent()
        .get::<_, u128>(&StorageKey::OperationCounter)
        .unwrap_or(0);
    let next = match current.checked_add(1) {
        Some(next) => next,
        None => panic_with_error!(env, MultisigError::OperationIdOverflow),
    };
    env.storage()
        .persistent()
        .set(&StorageKey::OperationCounter, &next);
    next
}

fn read_operation(env: &Env, operation_id: u128) -> Operation {
    match env
        .storage()
        .persistent()
        .get::<_, Operation>(&StorageKey::Operation(operation_id))
    {
        Some(operation) => operation,
        None => panic_with_error!(env, MultisigError::OperationNotFound),
    }
}

fn write_operation(env: &Env, op: &Operation) {
    env.storage()
        .persistent()
        .set(&StorageKey::Operation(op.id), op);
}

fn read_approvals(env: &Env, operation_id: u128) -> Vec<Address> {
    env.storage()
        .persistent()
        .get::<_, Vec<Address>>(&StorageKey::Approvals(operation_id))
        .unwrap_or(Vec::new(env))
}

fn write_approvals(env: &Env, operation_id: u128, approvals: &Vec<Address>) {
    env.storage()
        .persistent()
        .set(&StorageKey::Approvals(operation_id), approvals);
}

fn read_signer_epoch(env: &Env) -> u32 {
    env.storage()
        .persistent()
        .get::<_, u32>(&StorageKey::SignerSetEpoch)
        .unwrap_or(0)
}

fn read_joined_epoch(env: &Env, addr: &Address) -> u32 {
    env.storage()
        .persistent()
        .get::<_, u32>(&StorageKey::SignerJoinedEpoch(addr.clone()))
        .unwrap_or(0)
}

fn read_approval_epochs(env: &Env, operation_id: u128) -> Vec<u32> {
    env.storage()
        .persistent()
        .get::<_, Vec<u32>>(&StorageKey::ApprovalEpochs(operation_id))
        .unwrap_or(Vec::new(env))
}

/// An approval is live when it was cast no earlier than the signer's most
/// recent (re)joining of the signer set.
///
/// A signer that is removed and later re-added gets a new joined epoch, so an
/// approval it cast before the removal stays stale: a signer update can never
/// resurrect an approval given under a signer set that no longer exists.
fn is_live_approval(env: &Env, addr: &Address, cast_at_epoch: u32) -> bool {
    cast_at_epoch >= read_joined_epoch(env, addr)
}

/// Whether `signer` holds a live approval for the operation.
fn has_approved(env: &Env, operation_id: u128, signer: &Address) -> bool {
    let epochs = read_approval_epochs(env, operation_id);
    for (i, approved) in read_approvals(env, operation_id).iter().enumerate() {
        if &approved == signer {
            let cast_at = epochs.get(i as u32).unwrap_or(0);
            return is_live_approval(env, signer, cast_at);
        }
    }
    false
}

/// Records `signer`'s approval at the current signer-set epoch.
///
/// Each address appears at most once in `Approvals(id)`; re-approving after a
/// stale approval refreshes its epoch in place. Returns the number of entries.
fn record_approval(env: &Env, operation_id: u128, signer: &Address) -> u32 {
    let mut approvals = read_approvals(env, operation_id);
    let mut epochs = read_approval_epochs(env, operation_id);
    while epochs.len() < approvals.len() {
        epochs.push_back(0);
    }
    let epoch = read_signer_epoch(env);
    match approvals.first_index_of(signer.clone()) {
        Some(i) => epochs.set(i, epoch),
        None => {
            approvals.push_back(signer.clone());
            epochs.push_back(epoch);
            write_approvals(env, operation_id, &approvals);
        }
    }
    env.storage()
        .persistent()
        .set(&StorageKey::ApprovalEpochs(operation_id), &epochs);
    approvals.len()
}

/// Counts live approvals cast by addresses still in the signer set.
fn approval_count(env: &Env, operation_id: u128) -> u32 {
    let approvals = read_approvals(env, operation_id);
    let epochs = read_approval_epochs(env, operation_id);
    let mut count = 0;
    for (i, addr) in approvals.iter().enumerate() {
        let cast_at = epochs.get(i as u32).unwrap_or(0);
        if is_signer(env, &addr) && is_live_approval(env, &addr, cast_at) {
            count += 1;
        }
    }
    count
}

fn read_emergency_guardians(env: &Env) -> Vec<Address> {
    env.storage()
        .persistent()
        .get::<_, Vec<Address>>(&StorageKey::EmergencyGuardians)
        .unwrap_or(Vec::new(env))
}

fn write_emergency_guardians(env: &Env, guardians: &Vec<Address>) {
    env.storage()
        .persistent()
        .set(&StorageKey::EmergencyGuardians, guardians);
}

fn read_emergency_threshold(env: &Env) -> u32 {
    env.storage()
        .persistent()
        .get::<_, u32>(&StorageKey::EmergencyThreshold)
        .unwrap_or(1)
}

fn write_emergency_threshold(env: &Env, threshold: u32) {
    env.storage()
        .persistent()
        .set(&StorageKey::EmergencyThreshold, &threshold);
}

fn is_emergency_guardian(env: &Env, addr: &Address) -> bool {
    read_emergency_guardians(env)
        .iter()
        .any(|guardian| guardian == *addr)
}

fn read_emergency_approvals(env: &Env, operation_id: u128) -> Vec<Address> {
    env.storage()
        .persistent()
        .get::<_, Vec<Address>>(&StorageKey::EmergencyApprovals(operation_id))
        .unwrap_or(Vec::new(env))
}

fn write_emergency_approvals(env: &Env, operation_id: u128, approvals: &Vec<Address>) {
    env.storage()
        .persistent()
        .set(&StorageKey::EmergencyApprovals(operation_id), approvals);
}

fn has_emergency_approved(env: &Env, operation_id: u128, guardian: &Address) -> bool {
    read_emergency_approvals(env, operation_id)
        .iter()
        .any(|approved| approved == *guardian)
}

/// Counts approvals that were cast by addresses still in the guardian set.
///
/// Removing a guardian therefore invalidates its prior approvals, mirroring the
/// way `approval_count` only counts current signers.
fn guardian_approval_count(env: &Env, operation_id: u128) -> u32 {
    let approvals = read_emergency_approvals(env, operation_id);
    let mut count = 0;
    for addr in approvals.iter() {
        if is_emergency_guardian(env, &addr) {
            count += 1;
        }
    }
    count
}

fn validate_emergency_guardians(env: &Env, guardians: &Vec<Address>, threshold: u32) {
    let count = guardians.len();
    if count == 0 || threshold == 0 || threshold > count {
        panic_with_error!(env, MultisigError::InvalidGuardianSet);
    }
    for (i, guardian) in guardians.iter().enumerate() {
        for other in guardians.iter().skip(i + 1) {
            if guardian == other {
                panic_with_error!(env, MultisigError::InvalidGuardianSet);
            }
        }
    }
}

/// Default guardian quorum when none is supplied explicitly.
///
/// A single guardian defaults to one (a deliberate, non-zero approval), while
/// any larger set defaults to two so a multi-guardian deployment is never
/// silently reducible to a single signature.
fn default_emergency_threshold(guardian_count: u32) -> u32 {
    if guardian_count > 1 {
        2
    } else {
        1
    }
}

/// Returns whether an operation kind is eligible for emergency execution.
///
/// Only time-sensitive, break-glass operations are eligible. Routine
/// operations (e.g. `LargePayment`) and governance changes
/// (e.g. `ContractUpgrade`, `SetThresholdOverride`) are intentionally
/// excluded so that the emergency guardian cannot bypass the normal
/// multi-signer approval process for operations that are not urgent.
///
/// ## Eligible kinds
///
/// | OperationKind       | Eligible | Rationale                          |
/// |---------------------|----------|------------------------------------|
/// | DisputeResolution   | Yes      | Prevents fund lockup; time-critical|
/// | ContractUpgrade     | No       | Governance change; needs consensus |
/// | LargePayment        | No       | Routine operation; use approvals   |
/// | SetThresholdOverride| No       | Already blocked in `perform_execute`|
fn is_emergency_eligible(kind: &OperationKind) -> bool {
    matches!(kind, OperationKind::DisputeResolution(_, _, _, _))
}

fn execute_if_threshold_met(env: &Env, operation_id: u128) {
    let op = read_operation(env, operation_id);
    let threshold = read_effective_threshold(env, &operation_type(&op.kind));
    let approvals = approval_count(env, operation_id);
    if approvals >= threshold {
        // Execute without additional signer auth (they already authenticated
        // when approving). Execution itself is a pure state transition.
        perform_execute(env, operation_id);
    }
}

fn perform_execute(env: &Env, operation_id: u128) {
    let mut op = read_operation(env, operation_id);
    if op.status != OperationStatus::Pending {
        return;
    }

    // Configuration changes must never use the guardian bypass. Re-check the
    // target type's active threshold here so every write is protected by the
    // pre-change value, regardless of which execution path reached this code.
    if let OperationKind::SetThresholdOverride(operation_type, _) = &op.kind {
        let threshold = read_effective_threshold(env, operation_type);
        if approval_count(env, operation_id) < threshold {
            panic_with_error!(
                env,
                MultisigError::ThresholdOverrideRequiresCurrentThreshold
            );
        }
    }

    match &op.kind {
        OperationKind::LargePayment(token, to, amount) => {
            if *amount <= 0 {
                panic_with_error!(env, MultisigError::InvalidAmount);
            }
            let client = token::Client::new(env, token);
            // Transfer from multisig contract balance.
            client.transfer(&env.current_contract_address(), to, amount);
        }
        // For ContractUpgrade and DisputeResolution we intentionally only
        // record the approval and execution. Off-chain or higher-level
        // orchestrators consume these events and perform the concrete action.
        OperationKind::ContractUpgrade(_, _) => {}
        OperationKind::DisputeResolution(_, _, _, _) => {}
        OperationKind::SetThresholdOverride(operation_type, threshold) => match threshold {
            Some(threshold) => env.storage().persistent().set(
                &StorageKey::ThresholdOverride(operation_type.clone()),
                threshold,
            ),
            None => env
                .storage()
                .persistent()
                .remove(&StorageKey::ThresholdOverride(operation_type.clone())),
        },
    }

    op.status = OperationStatus::Executed;
    op.executed_at = Some(env.ledger().timestamp());
    write_operation(env, &op);

    env.events().publish(
        ("operation_executed", operation_id),
        OperationExecutedEvent { operation_id },
    );
}

#[contractimpl]
impl MultisigContract {
    /// @notice Initializes the multisig wallet with signers and a threshold.
    /// @dev Can only be called once by the designated owner.
    /// @param owner Address that controls configuration updates.
    /// @param signers Initial signer set allowed to approve operations.
    /// @param threshold Number of signatures required to execute.
    /// @param emergency_guardian Optional address that can unilaterally execute
    ///        any pending operation for break-glass scenarios.
    pub fn initialize(
        env: Env,
        owner: Address,
        signers: Vec<Address>,
        threshold: u32,
        emergency_guardian: Option<Address>,
    ) {
        owner.require_auth();

        let initialized = env
            .storage()
            .persistent()
            .get::<_, bool>(&StorageKey::Initialized)
            .unwrap_or(false);
        if initialized {
            panic_with_error!(&env, MultisigError::AlreadyInitialized);
        }

        validate_signers_and_threshold(&env, &signers, threshold);

        env.storage().persistent().set(&StorageKey::Owner, &owner);
        env.storage()
            .persistent()
            .set(&StorageKey::Signers, &signers);
        env.storage()
            .persistent()
            .set(&StorageKey::Threshold, &threshold);

        if let Some(g) = emergency_guardian {
            let mut guardians = Vec::new(&env);
            guardians.push_back(g);
            // A single guardian defaults to a quorum of one. That is a
            // deliberate, non-zero threshold: the guardian must still record an
            // explicit approval (`approve_emergency`) before executing.
            write_emergency_guardians(&env, &guardians);
            write_emergency_threshold(&env, default_emergency_threshold(guardians.len()));
        }

        env.storage()
            .persistent()
            .set(&StorageKey::SignerChangeDelay, &DEFAULT_SIGNER_CHANGE_DELAY);

        env.storage()
            .persistent()
            .set(&StorageKey::Initialized, &true);
    }

    /// @notice Proposes updating the signer set and default threshold behind a timelock.
    /// @dev Requires designated owner authorization.
    /// @param env Contract execution environment.
    /// @param new_signers The new list of signers.
    /// @param new_threshold The new default threshold.
    pub fn propose_update_signers(env: Env, new_signers: Vec<Address>, new_threshold: u32) {
        require_initialized(&env);
        let owner = read_owner(&env);
        owner.require_auth();

        validate_signers_and_threshold(&env, &new_signers, new_threshold);

        let delay = read_signer_change_delay(&env);
        let now = env.ledger().timestamp();
        let activation_timestamp = match now.checked_add(delay) {
            Some(timestamp) => timestamp,
            None => panic_with_error!(&env, MultisigError::TimestampOverflow),
        };

        let proposal = SignerChangeProposal {
            new_signers: new_signers.clone(),
            new_threshold,
            proposed_at: now,
            activation_timestamp,
        };
        write_signer_change_proposal(&env, &proposal);

        env.events().publish(
            ("signer_update_proposed",),
            SignerUpdateProposedEvent {
                new_signers,
                new_threshold,
                delay,
                activation_timestamp,
            },
        );
    }

    /// @notice Proposes updating the signer set and default threshold behind a timelock (alias).
    /// @dev Requires designated owner authorization.
    /// @param env Contract execution environment.
    /// @param new_signers The new list of signers.
    /// @param new_threshold The new default threshold.
    pub fn propose_signer_update(env: Env, new_signers: Vec<Address>, new_threshold: u32) {
        Self::propose_update_signers(env, new_signers, new_threshold);
    }

    /// @notice Proposes updating the signer set and default threshold behind a timelock.
    /// @dev Maintained for API compatibility; initiates the timelocked proposal flow. Requires owner auth.
    /// @param env Contract execution environment.
    /// @param new_signers The new list of signers.
    /// @param new_threshold The new default threshold.
    pub fn update_signers(env: Env, new_signers: Vec<Address>, new_threshold: u32) {
        Self::propose_update_signers(env, new_signers, new_threshold);
    }

    /// @notice Executes a pending signer set and threshold update after the timelock delay has elapsed.
    /// @dev Requires contract initialized and timelock delay elapsed.
    /// @param env Contract execution environment.
    pub fn execute_update_signers(env: Env) {
        require_initialized(&env);
        let proposal = match read_signer_change_proposal(&env) {
            Some(p) => p,
            None => panic_with_error!(&env, MultisigError::NoPendingProposal),
        };

        let now = env.ledger().timestamp();
        if now < proposal.activation_timestamp {
            panic_with_error!(&env, MultisigError::TimelockNotElapsed);
        }

        let signer_count = proposal.new_signers.len();

        // Advance the signer-set epoch and stamp every address that joins (or
        // re-joins) with it, so approvals cast before a removal stay stale.
        let old_signers = read_signers(&env);
        let epoch = match read_signer_epoch(&env).checked_add(1) {
            Some(epoch) => epoch,
            None => panic_with_error!(&env, MultisigError::SignerEpochOverflow),
        };
        for signer in proposal.new_signers.iter() {
            if !old_signers.contains(&signer) {
                env.storage()
                    .persistent()
                    .set(&StorageKey::SignerJoinedEpoch(signer), &epoch);
            }
        }
        env.storage()
            .persistent()
            .set(&StorageKey::SignerSetEpoch, &epoch);

        env.storage()
            .persistent()
            .set(&StorageKey::Signers, &proposal.new_signers);
        env.storage()
            .persistent()
            .set(&StorageKey::Threshold, &proposal.new_threshold);

        // Adjust/cap any active per-operation overrides to ensure they do not exceed the new signer
        // count.
        for op_type in [
            OperationType::ContractUpgrade,
            OperationType::LargePayment,
            OperationType::DisputeResolution,
        ] {
            if let Some(override_val) = read_threshold_override(&env, &op_type) {
                if override_val > signer_count {
                    env.storage()
                        .persistent()
                        .set(&StorageKey::ThresholdOverride(op_type), &signer_count);
                }
            }
        }

        remove_signer_change_proposal(&env);

        env.events().publish(
            ("signer_update_executed",),
            SignerUpdateExecutedEvent {
                new_signers: proposal.new_signers,
                new_threshold: proposal.new_threshold,
            },
        );
    }

    /// @notice Executes a pending signer set and threshold update after the timelock delay has elapsed (alias).
    /// @dev Requires contract initialized and timelock delay elapsed.
    /// @param env Contract execution environment.
    pub fn execute_signer_update(env: Env) {
        Self::execute_update_signers(env);
    }

    /// @notice Cancels a pending signer update proposal during the timelock delay.
    /// @dev Can be called by any current signer or by the contract owner. Requires caller auth.
    /// @param env Contract execution environment.
    /// @param caller The address requesting cancellation (must be a current signer or owner).
    pub fn cancel_update_signers(env: Env, caller: Address) {
        require_initialized(&env);
        caller.require_auth();

        let owner = read_owner(&env);
        if !is_signer(&env, &caller) && caller != owner {
            panic_with_error!(&env, MultisigError::UnauthorizedSignerOrOwner);
        }

        if read_signer_change_proposal(&env).is_none() {
            panic_with_error!(&env, MultisigError::NoPendingProposal);
        }

        remove_signer_change_proposal(&env);

        env.events().publish(
            ("signer_update_cancelled",),
            SignerUpdateCancelledEvent {
                cancelled_by: caller,
            },
        );
    }

    /// @notice Cancels a pending signer update proposal during the timelock delay (alias).
    /// @dev Requires caller auth (must be existing signer or owner).
    /// @param env Contract execution environment.
    /// @param caller The address requesting cancellation.
    pub fn cancel_signer_update(env: Env, caller: Address) {
        Self::cancel_update_signers(env, caller);
    }

    /// @notice Returns the pending signer change proposal, if any.
    /// @dev Does not require authentication; readable by anyone.
    /// @param env Contract execution environment.
    /// @return The pending proposal or None.
    pub fn get_signer_change_proposal(env: Env) -> Option<SignerChangeProposal> {
        read_signer_change_proposal(&env)
    }

    /// @notice Returns the pending signer change proposal, if any (alias).
    /// @dev Does not require authentication; readable by anyone.
    /// @param env Contract execution environment.
    /// @return The pending proposal or None.
    pub fn get_signer_update_proposal(env: Env) -> Option<SignerChangeProposal> {
        read_signer_change_proposal(&env)
    }

    /// @notice Returns the configured delay in seconds before a proposed signer change can be executed.
    /// @dev Does not require authentication; readable by anyone.
    /// @param env Contract execution environment.
    /// @return The configured delay in seconds.
    pub fn get_signer_change_delay(env: Env) -> u64 {
        read_signer_change_delay(&env)
    }

    /// @notice Returns the configured delay in seconds before a proposed signer change can be executed (alias).
    /// @dev Does not require authentication; readable by anyone.
    /// @param env Contract execution environment.
    /// @return The configured delay in seconds.
    pub fn get_signer_delay(env: Env) -> u64 {
        read_signer_change_delay(&env)
    }

    /// @notice Sets the delay in seconds before a proposed signer change can be executed.
    /// @dev Can only be called by the designated owner. Requires owner auth.
    /// @param env Contract execution environment.
    /// @param delay The new delay in seconds.
    pub fn set_signer_change_delay(env: Env, delay: u64) {
        require_initialized(&env);
        let owner = read_owner(&env);
        owner.require_auth();
        if delay == 0 {
            panic_with_error!(&env, MultisigError::InvalidDelay);
        }
        write_signer_change_delay(&env, delay);
    }

    /// @notice Configures the emergency guardian set and its approval quorum.
    /// @dev Owner-only. When `threshold` is `None` it defaults to 1 for a single
    ///      guardian and 2 for any larger set, so a multi-guardian deployment is
    ///      never silently reduced to a single signature. An explicit threshold
    ///      must be within `1..=guardians.len()`.
    /// @param caller Must be the contract owner.
    /// @param guardians New guardian set (non-empty, no duplicates).
    /// @param threshold Optional explicit quorum.
    ///
    /// Access control: admin-only — `caller` must be the stored admin and authorise the call.
    pub fn set_emergency_guardians(
        env: Env,
        caller: Address,
        guardians: Vec<Address>,
        threshold: Option<u32>,
    ) {
        require_initialized(&env);
        caller.require_auth();
        if caller != read_owner(&env) {
            panic_with_error!(&env, MultisigError::UnauthorizedOwner);
        }

        let effective = match threshold {
            Some(value) => value,
            None => default_emergency_threshold(guardians.len()),
        };
        validate_emergency_guardians(&env, &guardians, effective);

        write_emergency_guardians(&env, &guardians);
        write_emergency_threshold(&env, effective);

        env.events().publish(
            ("emergency_guardians_updated",),
            EmergencyGuardiansUpdatedEvent {
                guardians: guardians.clone(),
                threshold: effective,
            },
        );
    }

    /// @notice Proposes a new multisig-protected operation.
    /// @dev The proposer must be one of the configured signers.
    /// @param proposer Signer creating the operation.
    /// @param kind Encoded operation details.
    /// @return operation_id Newly created operation identifier.
    pub fn propose_operation(env: Env, proposer: Address, kind: OperationKind) -> u128 {
        require_initialized(&env);
        proposer.require_auth();
        if !is_signer(&env, &proposer) {
            panic_with_error!(&env, MultisigError::UnauthorizedSigner);
        }
        if let OperationKind::SetThresholdOverride(_, threshold) = &kind {
            validate_threshold_override(&env, threshold);
        }
        validate_operation_kind(&env, &kind);

        let id = next_operation_id(&env);
        let op = Operation {
            id,
            kind,
            creator: proposer.clone(),
            status: OperationStatus::Pending,
            created_at: env.ledger().timestamp(),
            executed_at: None,
        };
        write_operation(&env, &op);

        // Auto-approve by proposer.
        record_approval(&env, id, &proposer);

        env.events().publish(
            ("operation_proposed", id),
            OperationProposedEvent {
                operation_id: id,
                creator: proposer,
            },
        );

        execute_if_threshold_met(&env, id);

        id
    }

    /// @notice Approves a pending operation as a signer.
    /// @dev Once the approval count reaches the configured threshold, the
    ///      operation is executed automatically.
    /// @param signer Signer approving the operation.
    /// @param operation_id Operation identifier.
    pub fn approve_operation(env: Env, signer: Address, operation_id: u128) {
        require_initialized(&env);
        signer.require_auth();
        if !is_signer(&env, &signer) {
            panic_with_error!(&env, MultisigError::UnauthorizedSigner);
        }

        let op = read_operation(&env, operation_id);
        if op.status != OperationStatus::Pending {
            panic_with_error!(&env, MultisigError::OperationNotPending);
        }

        if has_approved(&env, operation_id, &signer) {
            return;
        }

        let count = record_approval(&env, operation_id, &signer);
        let threshold = read_effective_threshold(&env, &operation_type(&op.kind));

        env.events().publish(
            ("operation_approved", operation_id),
            OperationApprovedEvent {
                operation_id,
                signer,
                approvals: count,
                threshold,
            },
        );

        execute_if_threshold_met(&env, operation_id);
    }

    /// @notice Cancels a pending operation.
    /// @dev Only the creator or the owner can cancel.
    /// @param caller Address requesting cancellation.
    /// @param operation_id Operation identifier.
    pub fn cancel_operation(env: Env, caller: Address, operation_id: u128) {
        require_initialized(&env);
        caller.require_auth();

        let mut op = read_operation(&env, operation_id);
        if op.status != OperationStatus::Pending {
            panic_with_error!(&env, MultisigError::OperationNotPending);
        }

        let owner = read_owner(&env);

        if caller != op.creator && caller != owner {
            panic_with_error!(&env, MultisigError::UnauthorizedOperationCancellation);
        }

        op.status = OperationStatus::Cancelled;
        write_operation(&env, &op);

        env.events().publish(
            ("operation_cancelled", operation_id),
            OperationCancelledEvent { operation_id },
        );
    }

    /// @notice Records a guardian's approval for a pending, emergency-eligible
    ///         operation.
    /// @dev Emergency execution is quorum-gated, so the guardian must approve
    ///      first. Approvals are idempotent and are stored separately from
    ///      signer approvals so the executed operation records exactly which
    ///      guardians approved it.
    /// @param guardian Configured guardian address.
    /// @param operation_id Operation identifier.
    ///
    /// @param env  Contract environment.
    /// @param guardian  Guardian recording the approval; must `require_auth`.
    /// @param operation_id  Emergency operation being approved.
    /// Access control: guardian-only — the caller must be in the stored guardian set and authorise the call.
    pub fn approve_emergency(env: Env, guardian: Address, operation_id: u128) {
        require_initialized(&env);
        guardian.require_auth();
        if !is_emergency_guardian(&env, &guardian) {
            panic_with_error!(&env, MultisigError::UnauthorizedGuardian);
        }

        let op = read_operation(&env, operation_id);
        if op.status != OperationStatus::Pending {
            panic_with_error!(&env, MultisigError::OperationNotPending);
        }
        if !is_emergency_eligible(&op.kind) {
            panic_with_error!(&env, MultisigError::EmergencyOperationNotEligible);
        }

        if has_emergency_approved(&env, operation_id, &guardian) {
            return;
        }

        let mut approvals = read_emergency_approvals(&env, operation_id);
        approvals.push_back(guardian.clone());
        let count = approvals.len();
        let threshold = read_emergency_threshold(&env);
        write_emergency_approvals(&env, operation_id, &approvals);

        env.events().publish(
            ("emergency_approved", operation_id),
            EmergencyApprovedEvent {
                operation_id,
                guardian,
                approvals: count,
                threshold,
            },
        );
    }

    /// @notice Executes a pending, emergency-eligible operation once the
    ///         guardian quorum has approved it.
    /// @dev Break-glass execution is gated on a guardian quorum rather than a
    ///      single signature: the guardian must first record an approval via
    ///      `approve_emergency`, and execution requires at least
    ///      `get_emergency_threshold` guardian approvals. A single guardian can
    ///      therefore no longer execute an eligible operation that has
    ///      collected zero approvals. Only `DisputeResolution` is eligible;
    ///      routine operations and governance changes are rejected here and in
    ///      `perform_execute`.
    /// @param guardian Configured guardian address.
    /// @param operation_id Operation identifier.
    pub fn emergency_execute(env: Env, guardian: Address, operation_id: u128) {
        require_initialized(&env);
        guardian.require_auth();
        if !is_emergency_guardian(&env, &guardian) {
            panic_with_error!(&env, MultisigError::UnauthorizedGuardian);
        }

        let op = read_operation(&env, operation_id);
        if op.status != OperationStatus::Pending {
            panic_with_error!(&env, MultisigError::OperationNotPending);
        }

        if !is_emergency_eligible(&op.kind) {
            panic_with_error!(&env, MultisigError::EmergencyOperationNotEligible);
        }

        // Require a guardian quorum; zero approvals never executes.
        let threshold = read_emergency_threshold(&env);
        if guardian_approval_count(&env, operation_id) < threshold {
            panic_with_error!(&env, MultisigError::EmergencyQuorumNotMet);
        }

        perform_execute(&env, operation_id);
    }

    /// @notice Returns the stored operation by id, if any.
    /// @param operation_id operation_id parameter
    /// @dev Requires caller authentication
    pub fn get_operation(env: Env, operation_id: u128) -> Option<Operation> {
        env.storage()
            .persistent()
            .get(&StorageKey::Operation(operation_id))
    }

    /// @notice Returns the current signer set.
    /// @dev Requires caller authentication
    pub fn get_signers(env: Env) -> Vec<Address> {
        read_signers(&env)
    }

    /// @notice Returns the current threshold.
    /// @dev Requires caller authentication
    pub fn get_threshold(env: Env) -> u32 {
        read_threshold(&env)
    }

    /// @notice Returns the configured threshold override for an operation type.
    /// @param operation_type Operation type to query.
    /// @return The override, or `None` when the default threshold applies.
    pub fn get_threshold_override(env: Env, operation_type: OperationType) -> Option<u32> {
        read_threshold_override(&env, &operation_type)
    }

    /// @notice Returns the threshold currently active for an operation type.
    /// @param operation_type Operation type to query.
    /// @return The configured override or, when absent, the default threshold.
    pub fn get_effective_threshold(env: Env, operation_type: OperationType) -> u32 {
        read_effective_threshold(&env, &operation_type)
    }

    /// @notice Returns current approvals for an operation.
    /// @dev Lists every address that has approved, once each. An entry from a
    ///      signer that was removed (or removed and re-added) since approving
    ///      stays listed but no longer counts toward the threshold.
    /// @param operation_id operation_id parameter
    /// @dev Requires caller authentication
    pub fn get_approvals(env: Env, operation_id: u128) -> Vec<Address> {
        read_approvals(&env, operation_id)
    }

    /// @notice Returns the configured emergency guardian set.
    ///
    /// @param env  Contract environment.
    /// @return The current emergency guardian set.
    /// Access control: none — this is a permissionless read.
    pub fn get_emergency_guardians(env: Env) -> Vec<Address> {
        read_emergency_guardians(&env)
    }

    /// @notice Returns the guardian approval quorum required for emergency execution.
    ///
    /// @param env  Contract environment.
    /// @return Guardian approvals required for an emergency operation.
    pub fn get_emergency_threshold(env: Env) -> u32 {
        read_emergency_threshold(&env)
    }

    /// @notice Returns the guardians that have recorded an emergency approval.
    ///
    /// @param env  Contract environment.
    /// @param operation_id  Emergency operation to inspect.
    /// @return Guardians that have approved the operation so far.
    /// Access control: none — this is a permissionless read.
    pub fn get_emergency_approvals(env: Env, operation_id: u128) -> Vec<Address> {
        read_emergency_approvals(&env, operation_id)
    }

    /// @notice Records the caller's approval for an operation and, once the
    ///         effective threshold is met, executes it — with mandatory WASM
    ///         hash re-validation for `ContractUpgrade` operations.
    ///
    /// @dev This function is an explicit, hash-gated alternative to
    ///      `approve_operation` for the final approval that triggers execution.
    ///      It is the **required** path when a signer wants to assert that the
    ///      WASM hash that will be deployed matches exactly what was voted on
    ///      at proposal time.
    ///
    ///      Execution flow:
    ///      1. Caller authenticates and must be a configured signer.
    ///      2. For `ContractUpgrade` operations, `expected_hash` is validated against the hash
    ///         stored in the proposal *before* the approval is recorded. If the hashes differ, the
    ///         call is rejected with `ContractUpgradeHashMismatch` and no state is modified.
    ///      3. The caller's approval is recorded (idempotent if already given).
    ///      4. If the resulting approval count meets the effective threshold, `perform_execute` is
    ///         called and the operation is marked Executed.
    ///
    ///      This design lets the final signing party use `execute_operation`
    ///      instead of `approve_operation` to enforce that they confirm the
    ///      correct hash at the moment of execution, closing the window between
    ///      proposal approval and on-chain execution.
    ///
    /// @param caller          A configured signer who is approving and
    ///                        triggering execution.
    /// @param operation_id    The ID of the pending operation.
    /// @param expected_hash   For `ContractUpgrade` operations: the WASM hash
    ///                        the caller attests to. Must match the hash stored
    ///                        in the approved proposal exactly.
    ///                        Pass `None` for non-upgrade operation kinds (it
    ///                        is ignored for those kinds).
    ///
    /// @custom:error ContractUpgradeHashMismatch  Raised when `expected_hash`
    ///               is absent or does not equal the hash stored in the
    ///               `ContractUpgrade` proposal. No state is modified.
    pub fn execute_operation(
        env: Env,
        caller: Address,
        operation_id: u128,
        expected_hash: Option<BytesN<32>>,
    ) {
        require_initialized(&env);
        caller.require_auth();
        if !is_signer(&env, &caller) {
            panic_with_error!(&env, MultisigError::UnauthorizedSigner);
        }

        let op = read_operation(&env, operation_id);
        if op.status != OperationStatus::Pending {
            panic_with_error!(&env, MultisigError::OperationNotPending);
        }

        // For ContractUpgrade operations, re-validate the WASM hash against
        // the hash that was approved by signers at proposal time.
        // Crucially, this check happens BEFORE recording the approval so that
        // a mismatched hash never results in a partially-modified state.
        if let OperationKind::ContractUpgrade(_, stored_hash) = &op.kind {
            match &expected_hash {
                Some(h) if h == stored_hash => {
                    // Hash confirmed — safe to proceed.
                }
                _ => {
                    // Either no hash was provided or the supplied hash does
                    // not match what signers approved. Reject execution and
                    // leave all state unchanged.
                    panic_with_error!(&env, MultisigError::ContractUpgradeHashMismatch);
                }
            }
        }

        // Record the caller's approval (idempotent: ignored if already given).
        if !has_approved(&env, operation_id, &caller) {
            let count = record_approval(&env, operation_id, &caller);
            let threshold = read_effective_threshold(&env, &operation_type(&op.kind));

            env.events().publish(
                ("operation_approved", operation_id),
                OperationApprovedEvent {
                    operation_id,
                    signer: caller,
                    approvals: count,
                    threshold,
                },
            );
        }

        // Execute if threshold is now met.
        execute_if_threshold_met(&env, operation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::testutils::{Address as _, Ledger as _};

    fn assert_contract_error<T, E>(
        result: Result<Result<T, E>, Result<soroban_sdk::Error, soroban_sdk::InvokeError>>,
        expected: MultisigError,
    ) {
        assert!(matches!(
            result,
            Err(Ok(error)) if error == soroban_sdk::Error::from(expected)
        ));
    }

    fn setup() -> (Env, Address, MultisigContractClient<'static>, Vec<Address>) {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(MultisigContract, ());
        let client = MultisigContractClient::new(&env, &contract_id);
        let owner = Address::generate(&env);
        // Two signers with threshold 2 so a fresh proposal stays pending
        // instead of auto-executing on the proposer's approval.
        let signers = Vec::from_array(&env, [Address::generate(&env), Address::generate(&env)]);
        client.initialize(&owner, &signers, &2, &None);
        (env, contract_id, client, signers)
    }

    #[test]
    fn missing_owner_returns_typed_error() {
        let (env, contract_id, client, signers) = setup();
        let signer = signers.get(0).unwrap();
        let operation_id = client.propose_operation(
            &signer,
            &OperationKind::DisputeResolution(Address::generate(&env), 1, 1, 0),
        );
        env.as_contract(&contract_id, || {
            env.storage().persistent().remove(&StorageKey::Owner);
        });

        assert_contract_error(
            client.try_cancel_operation(&signer, &operation_id),
            MultisigError::OwnerNotSet,
        );
    }

    #[test]
    fn operation_id_overflow_returns_typed_error() {
        let (env, contract_id, client, signers) = setup();
        env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .set(&StorageKey::OperationCounter, &u128::MAX);
        });

        assert_contract_error(
            client.try_propose_operation(
                &signers.get(0).unwrap(),
                &OperationKind::DisputeResolution(Address::generate(&env), 1, 1, 0),
            ),
            MultisigError::OperationIdOverflow,
        );
    }

    #[test]
    fn timestamp_overflow_returns_typed_error() {
        let (env, _contract_id, client, signers) = setup();
        env.ledger().with_mut(|ledger| {
            ledger.timestamp = u64::MAX;
        });

        assert_contract_error(
            client.try_propose_update_signers(&signers, &1),
            MultisigError::TimestampOverflow,
        );
    }
}
