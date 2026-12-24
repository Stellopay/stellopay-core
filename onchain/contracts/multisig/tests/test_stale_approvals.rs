#![cfg(test)]

//! Regression tests: a signer update must not resurrect stale approvals.
//!
//! The model-based property test in `prop_multisig_lifecycle.rs` checks the
//! same rule (invariant 5) on random sequences. Approvals are stored as an address list and counted against the *current*
//! signer set. Before the fix, an approval cast by a signer who was later
//! removed started counting again as soon as that address was re-added, so an
//! operation could execute on an approval given under a signer set that no
//! longer existed.

use multisig::{MultisigContract, MultisigContractClient, OperationKind, OperationStatus};
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    Address, Env, Vec,
};

struct Setup {
    env: Env,
    client: MultisigContractClient<'static>,
    a: Address,
    b: Address,
    c: Address,
    payroll: Address,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|l| l.timestamp = 1_000);
    let contract_id = env.register(MultisigContract, ());
    let client = MultisigContractClient::new(&env, &contract_id);
    let owner = Address::generate(&env);
    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let c = Address::generate(&env);
    let payroll = Address::generate(&env);
    client.initialize(
        &owner,
        &Vec::from_array(&env, [a.clone(), b.clone(), c.clone()]),
        &3,
        &None,
    );
    client.set_signer_change_delay(&1);
    Setup {
        env,
        client,
        a,
        b,
        c,
        payroll,
    }
}

fn update_signers(s: &Setup, signers: &[Address], threshold: u32) {
    let mut list = Vec::new(&s.env);
    for signer in signers {
        list.push_back(signer.clone());
    }
    s.client.propose_update_signers(&list, &threshold);
    s.env.ledger().with_mut(|l| l.timestamp += 1);
    s.client.execute_update_signers();
}

#[test]
fn removed_then_readded_signer_approval_does_not_count() {
    let s = setup();
    // A proposes (auto-approves) and B approves: 2 of 3.
    let id = s.client.propose_operation(
        &s.a,
        &OperationKind::DisputeResolution(s.payroll.clone(), 1, 1, 0),
    );
    s.client.approve_operation(&s.b, &id);

    // B is removed, then re-added. B's approval was cast under the old set.
    update_signers(&s, &[s.a.clone(), s.c.clone()], 2);
    update_signers(&s, &[s.a.clone(), s.b.clone(), s.c.clone()], 3);

    // C approves: only A and C hold live approvals, so 2 of 3 must not execute.
    s.client.approve_operation(&s.c, &id);
    assert_eq!(
        s.client.get_operation(&id).unwrap().status,
        OperationStatus::Pending,
        "a stale approval from a removed-and-re-added signer was counted"
    );

    // B approving again under the new set is a fresh approval and completes quorum.
    s.client.approve_operation(&s.b, &id);
    assert_eq!(
        s.client.get_operation(&id).unwrap().status,
        OperationStatus::Executed
    );
    // The approval list still names each signer once.
    assert_eq!(s.client.get_approvals(&id).len(), 3);
}

#[test]
fn signer_kept_across_an_update_keeps_its_approval() {
    let s = setup();
    let id = s.client.propose_operation(
        &s.a,
        &OperationKind::DisputeResolution(s.payroll.clone(), 1, 1, 0),
    );
    s.client.approve_operation(&s.b, &id);

    // C leaves; A and B stay, so their approvals stay valid and meet 2 of 2.
    update_signers(&s, &[s.a.clone(), s.b.clone()], 2);
    s.client.execute_operation(&s.a, &id, &None);
    assert_eq!(
        s.client.get_operation(&id).unwrap().status,
        OperationStatus::Executed
    );
}

#[test]
fn execute_operation_refreshes_a_stale_approval() {
    let s = setup();
    let id = s.client.propose_operation(
        &s.a,
        &OperationKind::DisputeResolution(s.payroll.clone(), 1, 1, 0),
    );
    s.client.approve_operation(&s.b, &id);
    update_signers(&s, &[s.a.clone(), s.c.clone()], 2);
    update_signers(&s, &[s.a.clone(), s.b.clone()], 2);

    // Only A's approval is live; B executing records a fresh approval: 2 of 2.
    s.client.execute_operation(&s.b, &id, &None);
    assert_eq!(
        s.client.get_operation(&id).unwrap().status,
        OperationStatus::Executed
    );
}
