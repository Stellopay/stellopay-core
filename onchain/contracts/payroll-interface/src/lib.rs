//! Slim client for the subset of the `stello_pay_contract` (payroll) entry
//! points that other contracts call cross-contract.
//!
//! Depend on this crate (rlib only) instead of linking the whole
//! `stello_pay_contract` crate. Linking a contract crate as an rlib pulls its
//! code, and potentially its `#[contractimpl]` exports, into the caller's
//! WASM; this crate only generates a client, so callers such as
//! `price_oracle` stay small and export nothing but their own entry points.
//!
//! The method signatures below must match the deployed payroll contract
//! exactly (name, argument order and types); a mismatch surfaces as a failed
//! `try_*` invocation at runtime. `price_oracle`'s cross-contract tests
//! register the real `stello_pay_contract` and drive it through this client,
//! so drift is caught in CI.

#![no_std]

use soroban_sdk::{contractclient, Address, Env};

/// Cross-contract interface of the payroll contract, limited to the methods
/// other on-chain contracts need.
#[contractclient(name = "PayrollContractClient")]
pub trait PayrollContractInterface {
    /// Configures the FX rate for a `(base, quote)` token pair.
    ///
    /// Mirrors `PayrollContract::set_exchange_rate`. Access control is
    /// enforced by the payroll contract: `caller` must be the payroll owner or
    /// its FX admin (`set_exchange_rate_admin`), and must authorize the call.
    ///
    /// @param caller Address authorizing the update (e.g. the oracle contract).
    /// @param base Base token address.
    /// @param quote Quote token address.
    /// @param rate New rate, scaled as the payroll contract expects.
    /// @return `Ok(())` on success; the payroll contract's `PayrollError` code
    ///         otherwise (surfaced to callers through `try_set_exchange_rate`).
    fn set_exchange_rate(
        env: Env,
        caller: Address,
        base: Address,
        quote: Address,
        rate: i128,
    ) -> Result<(), soroban_sdk::Error>;
}
