//! Typed contract events emitted by [`crate::RateLimiter`].
//!
//! # Event Schema (`event_schema_v1`)
//! All events follow the two-topic convention `["<event_name>", "event_schema_v1"]`
//! used across StelloPay contracts. Configuration-change events carry both the
//! previous and new values so off-chain indexers and monitoring services do not
//! need an extra state read.

use soroban_sdk::{contractevent, Address};

use crate::{LimitConfig, Usage};

/// Emitted when the global rate limit configuration is updated via
/// [`crate::RateLimiter::set_global_limit`].
#[contractevent(topics = ["global_limit_updated", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobalLimitUpdatedEvent {
    /// Whether the global limit was enabled before this update.
    pub previous_enabled: bool,
    /// Previous global burst and refill configuration (zeroed if never set).
    pub previous_config: LimitConfig,
    /// Whether the global limit is enabled after this update.
    pub enabled: bool,
    /// New global burst and refill configuration.
    pub new_config: LimitConfig,
}

/// Emitted when a per-address limit override is created or updated via
/// [`crate::RateLimiter::set_limit_for`].
#[contractevent(topics = ["address_limit_set", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressLimitSetEvent {
    /// Subject address whose override was set.
    pub addr: Address,
    /// Previous per-address override, or `None` if the address used defaults.
    pub previous_config: Option<LimitConfig>,
    /// New per-address limit configuration.
    pub new_config: LimitConfig,
}

/// Emitted when a per-address limit override is removed via
/// [`crate::RateLimiter::clear_limit_for`].
#[contractevent(topics = ["address_limit_cleared", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressLimitClearedEvent {
    /// Subject address whose override was cleared.
    pub addr: Address,
    /// Previous per-address override, or `None` if no override was present.
    pub previous_config: Option<LimitConfig>,
}

/// Emitted when a per-contract throughput budget is created or updated via
/// [`crate::RateLimiter::set_limit_for_contract`].
#[contractevent(topics = ["contract_limit_set", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractLimitSetEvent {
    /// Integrating contract address whose budget was set.
    pub contract: Address,
    /// Previous per-contract budget, or `None` if none was configured.
    pub previous_config: Option<LimitConfig>,
    /// New per-contract limit configuration.
    pub new_config: LimitConfig,
}

/// Emitted when a per-contract throughput budget is removed via
/// [`crate::RateLimiter::clear_limit_for_contract`].
#[contractevent(topics = ["contract_limit_cleared", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractLimitClearedEvent {
    /// Integrating contract address whose budget was cleared.
    pub contract: Address,
    /// Previous per-contract budget, or `None` if none was configured.
    pub previous_config: Option<LimitConfig>,
}

/// Emitted when a subject address's usage bucket is explicitly reset via
/// [`crate::RateLimiter::reset_usage`].
#[contractevent(topics = ["usage_reset", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageResetEvent {
    /// Subject address whose usage was reset.
    pub addr: Address,
    /// Usage state that was cleared, or `None` if no usage was recorded.
    pub previous_usage: Option<Usage>,
}

/// Emitted when a contract-scoped usage bucket is explicitly reset via
/// [`crate::RateLimiter::reset_contract_usage`].
#[contractevent(topics = ["contract_usage_reset", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractUsageResetEvent {
    /// Integrating contract address whose usage was reset.
    pub contract: Address,
    /// Usage state that was cleared, or `None` if no usage was recorded.
    pub previous_usage: Option<Usage>,
}

/// Emitted when the current admin proposes a two-step admin transfer via
/// [`crate::RateLimiter::transfer_admin`].
#[contractevent(topics = ["admin_transfer_proposed", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminTransferProposedEvent {
    /// Current admin proposing the transfer.
    pub current_admin: Address,
    /// Previously pending admin replaced by this proposal, if any.
    pub previous_pending_admin: Option<Address>,
    /// Newly proposed pending admin.
    pub new_pending_admin: Address,
}

/// Emitted when the pending admin accepts a transfer via
/// [`crate::RateLimiter::accept_admin`].
#[contractevent(topics = ["admin_transfer_accepted", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminTransferAcceptedEvent {
    /// Admin address prior to acceptance.
    pub previous_admin: Address,
    /// New active admin address.
    pub new_admin: Address,
}

/// Emitted when the current admin cancels a pending transfer via
/// [`crate::RateLimiter::cancel_admin_transfer`].
#[contractevent(topics = ["admin_transfer_cancelled", "event_schema_v1"])]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminTransferCancelledEvent {
    /// Current admin who cancelled the transfer.
    pub admin: Address,
    /// Pending admin that was cancelled, or `None` if no transfer was pending.
    pub cancelled_pending_admin: Option<Address>,
}
