#![cfg(test)]

//! Model-based property test for the multisig propose / approve / execute /
//! emergency lifecycle.
//!
//! Random sequences of contract calls (random callers, time jumps, signer-set
//! and guardian updates, timelock changes) run against the contract and against
//! a small reference model in plain Rust. After every step the test asserts that
//!
//! 1. the call's outcome (`Ok` or the typed `MultisigError`) matches the
//!    model's prediction, and the observable contract state (signers,
//!    thresholds, guardians, pending signer proposal, delay, every operation's
//!    status, creator, approvals and emergency approvals) matches the model;
//! 2. no operation executes through the normal path with fewer than `threshold`
//!    approvals from current signers;
//! 3. an executed operation never executes again (its status and `executed_at`
//!    never change afterwards, and every later execute attempt is refused);
//! 4. emergency execution only succeeds for an eligible operation with the
//!    guardian quorum, counted from the contract's own state;
//! 5. a signer update never resurrects a stale approval: an approval cast by a
//!    signer who was later removed does not count again if the address is
//!    re-added (the model tracks the signer-set epoch of every approval);
//! 6. approval lists never contain an address twice, and terminal operations
//!    (executed or cancelled) never return to pending.
//!
//! Operations use `DisputeResolution` (the emergency-eligible kind) and
//! `ContractUpgrade` (hash-checked at execution). `LargePayment` is left out
//! because it moves tokens, which this model does not track.
//!
//! The actor pool is small (three signer/guardian candidates plus the owner)
//! and the signer-change delay starts short, and some steps are whole signer
//! rotations (propose, wait out the delay, execute), so short runs regularly
//! remove and re-add the same signer while operations are pending.
//! `replay_removed_then_readded_signer` pins the stale-approval
//! counterexample so it runs on every build.
//!
//! Sizes are bounded (64 sequences of up to 40 steps by default) so the test
//! stays around a minute. Override the number of sequences with
//! `PROPTEST_CASES`, for example:
//!
//! ```text
//! PROPTEST_CASES=256 cargo test -p multisig --test prop_multisig_lifecycle
//! ```

use multisig::{
    MultisigContract, MultisigContractClient, MultisigError, OperationKind, OperationStatus,
};
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    Address, BytesN, Env, Error, InvokeError, Vec as SorobanVec,
};

/// Addresses that can be signers or guardians. The owner is one more address.
/// Kept small so random sequences often reuse the same signer across updates.
const ACTORS: usize = 3;
/// Exclusive upper bound for actor bitmasks.
const MASK_END: u8 = 1 << ACTORS;
/// Index of the owner in the address table. The owner is never a signer.
const OWNER: usize = ACTORS;
/// Operation ids the generator picks from; ids past the last one test `OperationNotFound`.
const MAX_OP_PICK: usize = 6;
const START_TS: u64 = 1_000;
const DEFAULT_CASES: u32 = 64;
const MAX_STEPS: usize = 40;

// ─── Actions ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Dispute,
    Upgrade,
}

#[derive(Clone, Debug)]
enum Action {
    Propose {
        caller: usize,
        kind: Kind,
    },
    Approve {
        caller: usize,
        op: usize,
    },
    Execute {
        caller: usize,
        op: usize,
        hash_ok: bool,
    },
    Cancel {
        caller: usize,
        op: usize,
    },
    ApproveEmergency {
        caller: usize,
        op: usize,
    },
    EmergencyExecute {
        caller: usize,
        op: usize,
    },
    ProposeSigners {
        mask: u8,
        threshold: u32,
    },
    ExecuteSigners,
    CancelSigners {
        caller: usize,
    },
    SetGuardians {
        caller: usize,
        mask: u8,
        threshold: Option<u32>,
    },
    SetDelay {
        delay: u64,
    },
    Advance {
        secs: u64,
    },
}

fn caller() -> impl Strategy<Value = usize> {
    0..=OWNER
}

fn op_pick() -> impl Strategy<Value = usize> {
    0..MAX_OP_PICK
}

fn action() -> impl Strategy<Value = Action> {
    let kind = prop_oneof![Just(Kind::Dispute), Just(Kind::Upgrade)];
    prop_oneof![
        3 => (caller(), kind).prop_map(|(caller, kind)| Action::Propose { caller, kind }),
        4 => (caller(), op_pick()).prop_map(|(caller, op)| Action::Approve { caller, op }),
        2 => (caller(), op_pick(), any::<bool>())
            .prop_map(|(caller, op, hash_ok)| Action::Execute { caller, op, hash_ok }),
        1 => (caller(), op_pick()).prop_map(|(caller, op)| Action::Cancel { caller, op }),
        2 => (caller(), op_pick()).prop_map(|(caller, op)| Action::ApproveEmergency { caller, op }),
        2 => (caller(), op_pick()).prop_map(|(caller, op)| Action::EmergencyExecute { caller, op }),
        3 => (0u8..MASK_END, 0u32..=6).prop_map(|(mask, threshold)| Action::ProposeSigners { mask, threshold }),
        3 => Just(Action::ExecuteSigners),
        1 => caller().prop_map(|caller| Action::CancelSigners { caller }),
        1 => (caller(), 0u8..MASK_END, proptest::option::of(0u32..=6))
            .prop_map(|(caller, mask, threshold)| Action::SetGuardians { caller, mask, threshold }),
        1 => (0u64..=40).prop_map(|delay| Action::SetDelay { delay }),
        3 => (0u64..=60).prop_map(|secs| Action::Advance { secs }),
    ]
}

/// Longest signer-change delay any run can configure (`SetDelay` draws from
/// `0..=40`, the initial delay from `1..=30`).
const MAX_DELAY: u64 = 40;

/// A generated step: usually one action, sometimes a full signer rotation
/// (propose, wait out the delay, execute). Rotations make the
/// remove-then-re-add sequences that stale approvals depend on reachable in
/// short runs; each sub-action is still checked on its own.
fn step() -> impl Strategy<Value = std::vec::Vec<Action>> {
    prop_oneof![
        8 => action().prop_map(|a| vec![a]),
        2 => (1u8..MASK_END, any::<u32>()).prop_map(|(mask, pick)| {
            let threshold = 1 + pick % members(mask).len() as u32;
            vec![
                Action::ProposeSigners { mask, threshold },
                Action::Advance { secs: MAX_DELAY },
                Action::ExecuteSigners,
            ]
        }),
    ]
}

#[derive(Clone, Debug)]
struct Initial {
    signer_mask: u8,
    threshold_pick: u32,
    guardian: Option<usize>,
    /// Signer-change delay set right after `initialize`. Kept short (the
    /// production default is 7 days) so generated runs actually reach
    /// executed signer-set updates, including remove-then-re-add sequences.
    delay: u64,
}

fn initial() -> impl Strategy<Value = Initial> {
    (
        1u8..MASK_END,
        any::<u32>(),
        proptest::option::of(0..ACTORS),
        1u64..=30,
    )
        .prop_map(|(signer_mask, threshold_pick, guardian, delay)| Initial {
            signer_mask,
            threshold_pick,
            guardian,
            delay,
        })
}

fn members(mask: u8) -> Vec<usize> {
    (0..ACTORS).filter(|i| mask & (1 << i) != 0).collect()
}

// ─── Reference model ────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pending,
    Executed,
    Cancelled,
}

#[derive(Clone, Debug)]
struct ModelOp {
    kind: Kind,
    creator: usize,
    status: Status,
    /// (signer, signer-set epoch the approval was cast at), each signer once.
    approvals: Vec<(usize, u32)>,
    emergency: Vec<usize>,
    executed_at: Option<u64>,
}

#[derive(Clone, Debug)]
struct Pending {
    signers: Vec<usize>,
    threshold: u32,
    activation: u64,
}

#[derive(Clone, Debug)]
struct Model {
    signers: Vec<usize>,
    threshold: u32,
    guardians: Vec<usize>,
    emergency_threshold: u32,
    ops: Vec<ModelOp>,
    pending: Option<Pending>,
    delay: u64,
    now: u64,
    epoch: u32,
    joined: [u32; ACTORS + 1],
}

type Predicted = Result<(), MultisigError>;

impl Model {
    fn is_signer(&self, who: usize) -> bool {
        self.signers.contains(&who)
    }

    fn is_guardian(&self, who: usize) -> bool {
        self.guardians.contains(&who)
    }

    fn live(&self, who: usize, cast_at: u32) -> bool {
        self.is_signer(who) && cast_at >= self.joined[who]
    }

    fn live_approvals(&self, op: &ModelOp) -> u32 {
        op.approvals
            .iter()
            .filter(|(who, at)| self.live(*who, *at))
            .count() as u32
    }

    fn guardian_approvals(&self, op: &ModelOp) -> u32 {
        op.emergency
            .iter()
            .filter(|who| self.is_guardian(**who))
            .count() as u32
    }

    fn op_index(&self, pick: usize) -> Option<usize> {
        (pick < self.ops.len()).then_some(pick)
    }

    fn has_live_approval(&self, idx: usize, who: usize) -> bool {
        self.ops[idx]
            .approvals
            .iter()
            .any(|(w, at)| *w == who && *at >= self.joined[who])
    }

    fn record_approval(&mut self, idx: usize, who: usize) {
        let epoch = self.epoch;
        let op = &mut self.ops[idx];
        match op.approvals.iter_mut().find(|(w, _)| *w == who) {
            Some(entry) => entry.1 = epoch,
            None => op.approvals.push((who, epoch)),
        }
    }

    fn execute_if_threshold_met(&mut self, idx: usize) {
        if self.ops[idx].status == Status::Pending
            && self.live_approvals(&self.ops[idx]) >= self.threshold
        {
            self.ops[idx].status = Status::Executed;
            self.ops[idx].executed_at = Some(self.now);
        }
    }

    /// Applies `action` and predicts the contract's outcome. The model is only
    /// changed when the prediction is `Ok`, mirroring the host rolling back a
    /// failed invocation.
    fn apply(&mut self, action: &Action) -> Predicted {
        use MultisigError as E;
        match *action {
            Action::Propose { caller, kind } => {
                if !self.is_signer(caller) {
                    return Err(E::UnauthorizedSigner);
                }
                self.ops.push(ModelOp {
                    kind,
                    creator: caller,
                    status: Status::Pending,
                    approvals: Vec::new(),
                    emergency: Vec::new(),
                    executed_at: None,
                });
                let idx = self.ops.len() - 1;
                self.record_approval(idx, caller);
                self.execute_if_threshold_met(idx);
                Ok(())
            }
            Action::Approve { caller, op } => {
                if !self.is_signer(caller) {
                    return Err(E::UnauthorizedSigner);
                }
                let idx = self.op_index(op).ok_or(E::OperationNotFound)?;
                if self.ops[idx].status != Status::Pending {
                    return Err(E::OperationNotPending);
                }
                if self.has_live_approval(idx, caller) {
                    return Ok(());
                }
                self.record_approval(idx, caller);
                self.execute_if_threshold_met(idx);
                Ok(())
            }
            Action::Execute {
                caller,
                op,
                hash_ok,
            } => {
                if !self.is_signer(caller) {
                    return Err(E::UnauthorizedSigner);
                }
                let idx = self.op_index(op).ok_or(E::OperationNotFound)?;
                if self.ops[idx].status != Status::Pending {
                    return Err(E::OperationNotPending);
                }
                if self.ops[idx].kind == Kind::Upgrade && !hash_ok {
                    return Err(E::ContractUpgradeHashMismatch);
                }
                if !self.has_live_approval(idx, caller) {
                    self.record_approval(idx, caller);
                }
                self.execute_if_threshold_met(idx);
                Ok(())
            }
            Action::Cancel { caller, op } => {
                let idx = self.op_index(op).ok_or(E::OperationNotFound)?;
                if self.ops[idx].status != Status::Pending {
                    return Err(E::OperationNotPending);
                }
                if caller != self.ops[idx].creator && caller != OWNER {
                    return Err(E::UnauthorizedOperationCancellation);
                }
                self.ops[idx].status = Status::Cancelled;
                Ok(())
            }
            Action::ApproveEmergency { caller, op } => {
                if !self.is_guardian(caller) {
                    return Err(E::UnauthorizedGuardian);
                }
                let idx = self.op_index(op).ok_or(E::OperationNotFound)?;
                if self.ops[idx].status != Status::Pending {
                    return Err(E::OperationNotPending);
                }
                if self.ops[idx].kind != Kind::Dispute {
                    return Err(E::EmergencyOperationNotEligible);
                }
                if !self.ops[idx].emergency.contains(&caller) {
                    self.ops[idx].emergency.push(caller);
                }
                Ok(())
            }
            Action::EmergencyExecute { caller, op } => {
                if !self.is_guardian(caller) {
                    return Err(E::UnauthorizedGuardian);
                }
                let idx = self.op_index(op).ok_or(E::OperationNotFound)?;
                if self.ops[idx].status != Status::Pending {
                    return Err(E::OperationNotPending);
                }
                if self.ops[idx].kind != Kind::Dispute {
                    return Err(E::EmergencyOperationNotEligible);
                }
                if self.guardian_approvals(&self.ops[idx]) < self.emergency_threshold {
                    return Err(E::EmergencyQuorumNotMet);
                }
                self.ops[idx].status = Status::Executed;
                self.ops[idx].executed_at = Some(self.now);
                Ok(())
            }
            Action::ProposeSigners { mask, threshold } => {
                let signers = members(mask);
                if signers.is_empty() {
                    return Err(E::InvalidSignerSet);
                }
                if threshold == 0 || threshold as usize > signers.len() {
                    return Err(E::InvalidThreshold);
                }
                let activation = self
                    .now
                    .checked_add(self.delay)
                    .ok_or(E::TimestampOverflow)?;
                self.pending = Some(Pending {
                    signers,
                    threshold,
                    activation,
                });
                Ok(())
            }
            Action::ExecuteSigners => {
                let pending = self.pending.clone().ok_or(E::NoPendingProposal)?;
                if self.now < pending.activation {
                    return Err(E::TimelockNotElapsed);
                }
                self.epoch += 1;
                for who in &pending.signers {
                    if !self.signers.contains(who) {
                        self.joined[*who] = self.epoch;
                    }
                }
                self.signers = pending.signers;
                self.threshold = pending.threshold;
                self.pending = None;
                Ok(())
            }
            Action::CancelSigners { caller } => {
                if !self.is_signer(caller) && caller != OWNER {
                    return Err(E::UnauthorizedSignerOrOwner);
                }
                if self.pending.is_none() {
                    return Err(E::NoPendingProposal);
                }
                self.pending = None;
                Ok(())
            }
            Action::SetGuardians {
                caller,
                mask,
                threshold,
            } => {
                if caller != OWNER {
                    return Err(E::UnauthorizedOwner);
                }
                let guardians = members(mask);
                let effective = threshold.unwrap_or(if guardians.len() > 1 { 2 } else { 1 });
                if guardians.is_empty() || effective == 0 || effective as usize > guardians.len() {
                    return Err(E::InvalidGuardianSet);
                }
                self.guardians = guardians;
                self.emergency_threshold = effective;
                Ok(())
            }
            Action::SetDelay { delay } => {
                if delay == 0 {
                    return Err(E::InvalidDelay);
                }
                self.delay = delay;
                Ok(())
            }
            Action::Advance { secs } => {
                self.now += secs;
                Ok(())
            }
        }
    }
}

// ─── Harness ────────────────────────────────────────────────────────────────

struct World {
    env: Env,
    client: MultisigContractClient<'static>,
    addrs: Vec<Address>,
    payroll: Address,
    upgrade_target: Address,
}

fn upgrade_hash(env: &Env, op_id: u128) -> BytesN<32> {
    BytesN::from_array(env, &[op_id as u8; 32])
}

fn address_list(env: &Env, addrs: &[Address], members: &[usize]) -> SorobanVec<Address> {
    let mut list = SorobanVec::new(env);
    for who in members {
        list.push_back(addrs[*who].clone());
    }
    list
}

fn observed<T, C: core::fmt::Debug>(
    result: Result<Result<T, C>, Result<Error, InvokeError>>,
) -> Result<(), Error> {
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(conversion)) => panic!("unexpected conversion error: {conversion:?}"),
        Err(Ok(error)) => Err(error),
        Err(Err(invoke)) => panic!("unexpected invoke error: {invoke:?}"),
    }
}

impl World {
    fn new(init: &Initial) -> (Self, Model) {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().with_mut(|l| l.timestamp = START_TS);
        let contract_id = env.register(MultisigContract, ());
        let client = MultisigContractClient::new(&env, &contract_id);
        let addrs: Vec<Address> = (0..=ACTORS).map(|_| Address::generate(&env)).collect();
        let signers = members(init.signer_mask);
        let threshold = 1 + init.threshold_pick % signers.len() as u32;
        client.initialize(
            &addrs[OWNER],
            &address_list(&env, &addrs, &signers),
            &threshold,
            &init.guardian.map(|g| addrs[g].clone()),
        );
        client.set_signer_change_delay(&init.delay);
        let model = Model {
            signers,
            threshold,
            guardians: init.guardian.into_iter().collect(),
            emergency_threshold: 1,
            ops: Vec::new(),
            pending: None,
            delay: init.delay,
            now: START_TS,
            epoch: 0,
            joined: [0; ACTORS + 1],
        };
        let payroll = Address::generate(&env);
        let upgrade_target = Address::generate(&env);
        (
            World {
                env,
                client,
                addrs,
                payroll,
                upgrade_target,
            },
            model,
        )
    }

    fn op_id(pick: usize) -> u128 {
        pick as u128 + 1
    }

    fn run(&self, action: &Action, next_op_id: u128) -> Result<(), Error> {
        let a = &self.addrs;
        let c = &self.client;
        match *action {
            Action::Propose { caller, kind } => {
                let kind = match kind {
                    Kind::Dispute => {
                        OperationKind::DisputeResolution(self.payroll.clone(), 1, 1, 0)
                    }
                    Kind::Upgrade => OperationKind::ContractUpgrade(
                        self.upgrade_target.clone(),
                        upgrade_hash(&self.env, next_op_id),
                    ),
                };
                observed(c.try_propose_operation(&a[caller], &kind))
            }
            Action::Approve { caller, op } => {
                observed(c.try_approve_operation(&a[caller], &Self::op_id(op)))
            }
            Action::Execute {
                caller,
                op,
                hash_ok,
            } => {
                let id = Self::op_id(op);
                let hash = if hash_ok {
                    Some(upgrade_hash(&self.env, id))
                } else {
                    // Wrong hash for an upgrade; ignored for other kinds.
                    Some(BytesN::from_array(&self.env, &[0xee; 32]))
                };
                observed(c.try_execute_operation(&a[caller], &id, &hash))
            }
            Action::Cancel { caller, op } => {
                observed(c.try_cancel_operation(&a[caller], &Self::op_id(op)))
            }
            Action::ApproveEmergency { caller, op } => {
                observed(c.try_approve_emergency(&a[caller], &Self::op_id(op)))
            }
            Action::EmergencyExecute { caller, op } => {
                observed(c.try_emergency_execute(&a[caller], &Self::op_id(op)))
            }
            Action::ProposeSigners { mask, threshold } => observed(c.try_propose_update_signers(
                &address_list(&self.env, a, &members(mask)),
                &threshold,
            )),
            Action::ExecuteSigners => observed(c.try_execute_update_signers()),
            Action::CancelSigners { caller } => observed(c.try_cancel_update_signers(&a[caller])),
            Action::SetGuardians {
                caller,
                mask,
                threshold,
            } => observed(c.try_set_emergency_guardians(
                &a[caller],
                &address_list(&self.env, a, &members(mask)),
                &threshold,
            )),
            Action::SetDelay { delay } => observed(c.try_set_signer_change_delay(&delay)),
            Action::Advance { secs } => {
                self.env.ledger().with_mut(|l| l.timestamp += secs);
                Ok(())
            }
        }
    }

    fn index_of(&self, addr: &Address) -> usize {
        self.addrs
            .iter()
            .position(|a| a == addr)
            .expect("contract returned an unknown address")
    }

    fn indices(&self, list: &SorobanVec<Address>) -> Vec<usize> {
        list.iter().map(|a| self.index_of(&a)).collect()
    }
}

fn status_of(status: &OperationStatus) -> Status {
    match status {
        OperationStatus::Pending => Status::Pending,
        OperationStatus::Executed => Status::Executed,
        OperationStatus::Cancelled => Status::Cancelled,
    }
}

/// Executed operations seen so far, with their `executed_at`.
type ExecutedLedger = std::collections::BTreeMap<u128, u64>;

fn check_step(
    world: &World,
    model: &Model,
    before: &[Status],
    action: &Action,
    outcome: &Result<(), Error>,
    executed: &mut ExecutedLedger,
) -> Result<(), TestCaseError> {
    let c = &world.client;

    // ── Invariant 1: contract state agrees with the model ───────────────────
    prop_assert_eq!(
        world.indices(&c.get_signers()),
        model.signers.clone(),
        "signers"
    );
    prop_assert_eq!(c.get_threshold(), model.threshold, "threshold");
    prop_assert_eq!(
        world.indices(&c.get_emergency_guardians()),
        model.guardians.clone(),
        "guardians"
    );
    prop_assert_eq!(
        c.get_emergency_threshold(),
        model.emergency_threshold,
        "emergency threshold"
    );
    prop_assert_eq!(
        c.get_signer_change_delay(),
        model.delay,
        "signer change delay"
    );
    match (c.get_signer_change_proposal(), &model.pending) {
        (None, None) => {}
        (Some(p), Some(m)) => {
            prop_assert_eq!(
                world.indices(&p.new_signers),
                m.signers.clone(),
                "pending signers"
            );
            prop_assert_eq!(p.new_threshold, m.threshold, "pending threshold");
            prop_assert_eq!(p.activation_timestamp, m.activation, "activation timestamp");
        }
        (contract, model) => {
            prop_assert!(
                false,
                "pending proposal mismatch: {:?} vs {:?}",
                contract,
                model
            )
        }
    }
    prop_assert!(c.get_operation(&(model.ops.len() as u128 + 1)).is_none());

    let signers = c.get_signers();
    let guardians = c.get_emergency_guardians();
    for (idx, mop) in model.ops.iter().enumerate() {
        let id = idx as u128 + 1;
        let op = c.get_operation(&id).expect("operation exists");
        let status = status_of(&op.status);
        prop_assert_eq!(status, mop.status, "status of op {}", id);
        prop_assert_eq!(
            world.index_of(&op.creator),
            mop.creator,
            "creator of op {}",
            id
        );
        prop_assert_eq!(op.executed_at, mop.executed_at, "executed_at of op {}", id);

        let approvals = c.get_approvals(&id);
        let model_approvals: Vec<usize> = mop.approvals.iter().map(|(w, _)| *w).collect();
        prop_assert_eq!(
            world.indices(&approvals),
            model_approvals,
            "approvals of op {}",
            id
        );
        let emergency = c.get_emergency_approvals(&id);
        prop_assert_eq!(
            world.indices(&emergency),
            mop.emergency.clone(),
            "emergency approvals of op {}",
            id
        );

        // ── Invariant 6: no duplicate approvals; terminal states are final ──
        let mut seen = world.indices(&approvals);
        seen.sort_unstable();
        seen.dedup();
        prop_assert_eq!(
            seen.len() as u32,
            approvals.len(),
            "duplicate approval in op {}",
            id
        );
        let was = before.get(idx).copied();
        if matches!(was, Some(Status::Executed) | Some(Status::Cancelled)) {
            prop_assert_eq!(Some(status), was, "terminal op {} changed state", id);
        }

        if status == Status::Executed {
            let executed_at = op.executed_at.expect("executed op has a timestamp");
            match executed.get(&id) {
                // ── Invariant 3: never executes twice ──
                Some(first) => prop_assert_eq!(*first, executed_at, "op {} re-executed", id),
                None => {
                    executed.insert(id, executed_at);
                    let emergency_path = matches!(action, Action::EmergencyExecute { .. });
                    if emergency_path {
                        // ── Invariant 4: guardian quorum, from contract state ──
                        let live_guardians =
                            emergency.iter().filter(|g| guardians.contains(g)).count() as u32;
                        prop_assert!(
                            live_guardians >= c.get_emergency_threshold(),
                            "op {} emergency-executed with {} guardian approvals",
                            id,
                            live_guardians
                        );
                        prop_assert_eq!(
                            mop.kind,
                            Kind::Dispute,
                            "ineligible op {} emergency-executed",
                            id
                        );
                    } else {
                        // ── Invariant 2: signer quorum, from contract state ──
                        let current =
                            approvals.iter().filter(|a| signers.contains(a)).count() as u32;
                        prop_assert!(
                            current >= c.get_threshold(),
                            "op {} executed with {} approvals from current signers, threshold {}",
                            id,
                            current,
                            c.get_threshold()
                        );
                        // ── Invariant 5: no resurrected approvals ──
                        prop_assert!(
                            model.live_approvals(mop) >= model.threshold,
                            "op {} executed counting stale approvals",
                            id
                        );
                    }
                }
            }
        }
    }

    // Invariant 3, call side: every approve/execute call on an already executed
    // operation is refused.
    if let Action::Approve { op, .. }
    | Action::Execute { op, .. }
    | Action::EmergencyExecute { op, .. } = action
    {
        if before.get(*op) == Some(&Status::Executed) {
            prop_assert!(outcome.is_err(), "executed op accepted {:?}", action);
        }
    }
    Ok(())
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CASES)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: cases(),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn multisig_matches_reference_model(
        init in initial(),
        steps in prop::collection::vec(step(), 1..=MAX_STEPS),
    ) {
        let actions: std::vec::Vec<Action> = steps.into_iter().flatten().collect();
        run_case(&init, &actions)?;
    }
}

/// Replays `actions` against a fresh contract and the model, checking every
/// step.
fn run_case(init: &Initial, actions: &[Action]) -> Result<(), TestCaseError> {
    let (world, mut model) = World::new(init);
    let mut executed = ExecutedLedger::new();
    for action in actions {
        let before: Vec<Status> = model.ops.iter().map(|o| o.status).collect();
        let next_op_id = model.ops.len() as u128 + 1;
        let predicted = model.apply(action).map_err(Error::from);
        let outcome = world.run(action, next_op_id);
        prop_assert_eq!(&outcome, &predicted, "outcome of {:?}", action);
        check_step(&world, &model, &before, action, &outcome, &mut executed)?;
    }
    Ok(())
}

/// The stale-approval counterexample, pinned so it runs on every build: signer 1 approves, is removed, is re-added, and signer 2's approval
/// must not complete a 3-of-3 quorum on the strength of signer 1's old vote.
#[test]
fn replay_removed_then_readded_signer() {
    let init = Initial {
        signer_mask: 0b111,
        threshold_pick: 2,
        guardian: None,
        delay: 1,
    };
    let actions = [
        Action::Propose {
            caller: 0,
            kind: Kind::Dispute,
        },
        Action::Approve { caller: 1, op: 0 },
        Action::ProposeSigners {
            mask: 0b101,
            threshold: 2,
        },
        Action::Advance { secs: 1 },
        Action::ExecuteSigners,
        Action::ProposeSigners {
            mask: 0b111,
            threshold: 3,
        },
        Action::Advance { secs: 1 },
        Action::ExecuteSigners,
        Action::Approve { caller: 2, op: 0 },
        Action::Approve { caller: 1, op: 0 },
    ];
    if let Err(failure) = run_case(&init, &actions) {
        panic!("{failure}");
    }
}
