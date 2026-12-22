use rate_limiter::{
    AddressLimitClearedEvent, AddressLimitSetEvent, AdminTransferAcceptedEvent,
    AdminTransferCancelledEvent, AdminTransferProposedEvent, ContractLimitClearedEvent,
    ContractLimitSetEvent, ContractUsageResetEvent, GlobalLimitUpdatedEvent, LimitConfig,
    RateLimiter, RateLimiterClient, Usage, UsageResetEvent,
};
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::{Address, Env, IntoVal, Symbol, TryFromVal, Val, Vec};

fn setup() -> (Env, Address, RateLimiterClient<'static>, Address) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);
    let contract_id = env.register(RateLimiter, ());
    let client = RateLimiterClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    client.initialize(&admin, &10, &2, &true);
    (env, contract_id, client, admin)
}

fn assert_last_event<T>(env: &Env, expected_contract: &Address, expected_topic: &str, expected: &T)
where
    T: TryFromVal<Env, Val> + PartialEq + core::fmt::Debug,
    <T as TryFromVal<Env, Val>>::Error: core::fmt::Debug,
{
    let events = env.events().all();
    assert!(!events.is_empty(), "expected at least one emitted event");
    let (contract, topics, data) = events.get(events.len() - 1).unwrap();
    assert_eq!(contract, *expected_contract);

    let expected_topics: Vec<Val> = soroban_sdk::vec![
        env,
        Symbol::new(env, expected_topic).into_val(env),
        Symbol::new(env, "event_schema_v1").into_val(env),
    ];
    assert_eq!(topics, expected_topics);

    let decoded = T::try_from_val(env, &data).expect("event payload should decode");
    assert_eq!(decoded, *expected);
}

#[test]
fn test_set_global_limit_emits_event() {
    let (env, contract_id, client, _admin) = setup();

    client.set_global_limit(&true, &100, &10);
    assert_last_event(
        &env,
        &contract_id,
        "global_limit_updated",
        &GlobalLimitUpdatedEvent {
            previous_enabled: false,
            previous_config: LimitConfig {
                burst: 0,
                refill_rate: 0,
            },
            enabled: true,
            new_config: LimitConfig {
                burst: 100,
                refill_rate: 10,
            },
        },
    );

    client.set_global_limit(&false, &200, &20);
    assert_last_event(
        &env,
        &contract_id,
        "global_limit_updated",
        &GlobalLimitUpdatedEvent {
            previous_enabled: true,
            previous_config: LimitConfig {
                burst: 100,
                refill_rate: 10,
            },
            enabled: false,
            new_config: LimitConfig {
                burst: 200,
                refill_rate: 20,
            },
        },
    );
}

#[test]
fn test_set_and_clear_limit_for_emit_events() {
    let (env, contract_id, client, _admin) = setup();
    let user = Address::generate(&env);

    client.set_limit_for(&user, &5, &1);
    assert_last_event(
        &env,
        &contract_id,
        "address_limit_set",
        &AddressLimitSetEvent {
            addr: user.clone(),
            previous_config: None,
            new_config: LimitConfig {
                burst: 5,
                refill_rate: 1,
            },
        },
    );

    client.set_limit_for(&user, &15, &3);
    assert_last_event(
        &env,
        &contract_id,
        "address_limit_set",
        &AddressLimitSetEvent {
            addr: user.clone(),
            previous_config: Some(LimitConfig {
                burst: 5,
                refill_rate: 1,
            }),
            new_config: LimitConfig {
                burst: 15,
                refill_rate: 3,
            },
        },
    );

    client.clear_limit_for(&user);
    assert_last_event(
        &env,
        &contract_id,
        "address_limit_cleared",
        &AddressLimitClearedEvent {
            addr: user.clone(),
            previous_config: Some(LimitConfig {
                burst: 15,
                refill_rate: 3,
            }),
        },
    );

    client.clear_limit_for(&user);
    assert_last_event(
        &env,
        &contract_id,
        "address_limit_cleared",
        &AddressLimitClearedEvent {
            addr: user,
            previous_config: None,
        },
    );
}

#[test]
fn test_set_and_clear_limit_for_contract_emit_events() {
    let (env, contract_id, client, _admin) = setup();
    let caller_contract = Address::generate(&env);

    client.set_limit_for_contract(&caller_contract, &50, &5);
    assert_last_event(
        &env,
        &contract_id,
        "contract_limit_set",
        &ContractLimitSetEvent {
            contract: caller_contract.clone(),
            previous_config: None,
            new_config: LimitConfig {
                burst: 50,
                refill_rate: 5,
            },
        },
    );

    client.set_limit_for_contract(&caller_contract, &80, &8);
    assert_last_event(
        &env,
        &contract_id,
        "contract_limit_set",
        &ContractLimitSetEvent {
            contract: caller_contract.clone(),
            previous_config: Some(LimitConfig {
                burst: 50,
                refill_rate: 5,
            }),
            new_config: LimitConfig {
                burst: 80,
                refill_rate: 8,
            },
        },
    );

    client.clear_limit_for_contract(&caller_contract);
    assert_last_event(
        &env,
        &contract_id,
        "contract_limit_cleared",
        &ContractLimitClearedEvent {
            contract: caller_contract.clone(),
            previous_config: Some(LimitConfig {
                burst: 80,
                refill_rate: 8,
            }),
        },
    );

    client.clear_limit_for_contract(&caller_contract);
    assert_last_event(
        &env,
        &contract_id,
        "contract_limit_cleared",
        &ContractLimitClearedEvent {
            contract: caller_contract,
            previous_config: None,
        },
    );
}

#[test]
fn test_reset_usage_and_reset_contract_usage_emit_events() {
    let (env, contract_id, client, _admin) = setup();
    let user = Address::generate(&env);
    let caller_contract = Address::generate(&env);

    client.set_limit_for_contract(&caller_contract, &5, &1);
    client.check_and_consume_for_contract(&user, &caller_contract);

    client.reset_usage(&user);
    assert_last_event(
        &env,
        &contract_id,
        "usage_reset",
        &UsageResetEvent {
            addr: user.clone(),
            previous_usage: Some(Usage {
                last_update: 1_000,
                tokens: 9,
            }),
        },
    );

    client.reset_usage(&user);
    assert_last_event(
        &env,
        &contract_id,
        "usage_reset",
        &UsageResetEvent {
            addr: user,
            previous_usage: None,
        },
    );

    client.reset_contract_usage(&caller_contract);
    assert_last_event(
        &env,
        &contract_id,
        "contract_usage_reset",
        &ContractUsageResetEvent {
            contract: caller_contract.clone(),
            previous_usage: Some(Usage {
                last_update: 1_000,
                tokens: 4,
            }),
        },
    );

    client.reset_contract_usage(&caller_contract);
    assert_last_event(
        &env,
        &contract_id,
        "contract_usage_reset",
        &ContractUsageResetEvent {
            contract: caller_contract,
            previous_usage: None,
        },
    );
}

#[test]
fn test_admin_transfer_lifecycle_emits_events() {
    let (env, contract_id, client, admin) = setup();
    let next_admin = Address::generate(&env);
    let final_admin = Address::generate(&env);

    client.transfer_admin(&next_admin);
    assert_last_event(
        &env,
        &contract_id,
        "admin_transfer_proposed",
        &AdminTransferProposedEvent {
            current_admin: admin.clone(),
            previous_pending_admin: None,
            new_pending_admin: next_admin.clone(),
        },
    );

    client.transfer_admin(&final_admin);
    assert_last_event(
        &env,
        &contract_id,
        "admin_transfer_proposed",
        &AdminTransferProposedEvent {
            current_admin: admin.clone(),
            previous_pending_admin: Some(next_admin),
            new_pending_admin: final_admin.clone(),
        },
    );

    client.cancel_admin_transfer();
    assert_last_event(
        &env,
        &contract_id,
        "admin_transfer_cancelled",
        &AdminTransferCancelledEvent {
            admin: admin.clone(),
            cancelled_pending_admin: Some(final_admin.clone()),
        },
    );

    client.cancel_admin_transfer();
    assert_last_event(
        &env,
        &contract_id,
        "admin_transfer_cancelled",
        &AdminTransferCancelledEvent {
            admin: admin.clone(),
            cancelled_pending_admin: None,
        },
    );

    client.transfer_admin(&final_admin);
    client.accept_admin(&final_admin);
    assert_last_event(
        &env,
        &contract_id,
        "admin_transfer_accepted",
        &AdminTransferAcceptedEvent {
            previous_admin: admin,
            new_admin: final_admin,
        },
    );
}
