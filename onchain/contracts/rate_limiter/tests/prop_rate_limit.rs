use proptest::prelude::*;
use rate_limiter::{RateLimitError, RateLimiter, RateLimiterClient};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    Address, Env,
};

fn deploy(env: &Env) -> (Address, RateLimiterClient<'_>) {
    let contract_id = env.register(RateLimiter, ());
    let client = RateLimiterClient::new(env, &contract_id);
    (contract_id, client)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn tokens_never_exceed_burst(
        burst in 1u32..=1_000,
        refill in 0u32..=1_000,
        steps in prop::collection::vec(0u64..=10_000, 1..=20),
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let (_, client) = deploy(&env);
        client.initialize(&admin, &burst, &refill, &false);

        let mut now = 1_000u64;
        env.ledger().with_mut(|li| li.timestamp = now);
        for step in steps {
            now = now.saturating_add(step);
            env.ledger().with_mut(|li| li.timestamp = now);
            let _ = client.try_check_and_consume(&user);
            if let Some(usage) = client.get_usage(&user) {
                prop_assert!(usage.tokens <= burst);
            }
        }
    }

    #[test]
    fn rejected_call_debits_no_bucket(
        global_burst in 1u32..=5,
        addr_extra in 1u32..=5,
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let (_, client) = deploy(&env);
        client.initialize(&admin, &100u32, &0u32, &false);

        env.ledger().with_mut(|li| li.timestamp = 1_000);
        let addr_burst = global_burst + addr_extra;
        client.set_limit_for(&user, &addr_burst, &0u32);
        client.set_global_limit(&true, &global_burst, &0u32);
        for _ in 0..global_burst {
            client.check_and_consume(&user);
        }

        let before = client.get_usage(&user).expect("address usage exists");
        prop_assert_eq!(before.tokens, addr_extra);
        prop_assert!(client.try_check_and_consume(&user).is_err());
        let after_rejection = client.get_usage(&user).expect("address usage exists");
        prop_assert_eq!(after_rejection.tokens, before.tokens);

        client.set_global_limit(&false, &global_burst, &0u32);
        let outcome = client.check_and_consume(&user);
        prop_assert_eq!(outcome.remaining, addr_extra - 1);
    }

    #[test]
    fn refill_after_t_seconds_matches_formula(
        burst in prop_oneof![Just(u32::MAX), 1u32..=u32::MAX],
        refill in prop_oneof![Just(u32::MAX), 0u32..=u32::MAX],
        elapsed in prop_oneof![Just(u32::MAX as u64), 0u64..=u32::MAX as u64],
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let (_, client) = deploy(&env);
        client.initialize(&admin, &burst, &refill, &false);

        env.ledger().with_mut(|li| li.timestamp = 1_000);
        client.check_and_consume(&user);
        env.ledger().with_mut(|li| li.timestamp = 1_000 + elapsed);

        let expected_u128 = (burst as u128 - 1).saturating_add(elapsed as u128 * refill as u128);
        let expected = expected_u128.min(burst as u128) as u32;
        let usage = client.get_usage(&user).expect("address usage exists");
        prop_assert_eq!(usage.tokens, expected);
        prop_assert!(usage.tokens <= burst);
    }

    #[test]
    fn clearing_address_limit_falls_back_to_default(
        default_burst in 1u32..=100,
        default_refill in 0u32..=100,
        override_burst in 1u32..=200,
        override_refill in 0u32..=100,
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let (_, client) = deploy(&env);
        client.initialize(&admin, &default_burst, &default_refill, &false);

        env.ledger().with_mut(|li| li.timestamp = 1_000);
        client.set_limit_for(&user, &override_burst, &override_refill);
        let overridden = client.get_limit_for(&user);
        prop_assert_eq!(overridden.burst, override_burst);
        prop_assert_eq!(overridden.refill_rate, override_refill);

        client.clear_limit_for(&user);
        let fallback = client.get_limit_for(&user);
        prop_assert_eq!(fallback.burst, default_burst);
        prop_assert_eq!(fallback.refill_rate, default_refill);

        let outcome = client.check_and_consume(&user);
        prop_assert_eq!(outcome.remaining, default_burst - 1);
    }

    #[test]
    fn rejection_returns_rate_limit_exceeded(_seed in Just(0u8)) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let (_, client) = deploy(&env);
        client.initialize(&admin, &1u32, &0u32, &false);

        env.ledger().with_mut(|li| li.timestamp = 1_000);
        client.check_and_consume(&user);
        let err = client
            .try_check_and_consume(&user)
            .expect_err("second call must fail");
        prop_assert_eq!(err.ok(), Some(RateLimitError::RateLimitExceeded));
    }
}
