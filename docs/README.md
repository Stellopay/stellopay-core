# StellopayCore Documentation

Welcome to the comprehensive documentation for the StellopayCore smart contract - a decentralized payroll system built on the Stellar blockchain using Soroban.

## Table of Contents

1. [API Documentation](./api/README.md) - Complete function reference
2. [Integration Guide](./integration/README.md) - How to integrate with the contract
3. [Best Practices](./best-practices/README.md) - Recommended patterns and practices
4. [Examples](./examples/README.md) - Common use cases and code examples
5. [Developer Tools](./dev-tools/README.md) - CLI tools and utilities
6. [Architecture](./architecture.md) - System design and architecture
7. [Contract Event Schema](./contract-event-schema.md) - Event compatibility policy and schema versioning
8. [Build Targets](./build-targets.md) - WASM target rationale (`wasm32-unknown-unknown`)
9. [CI Pipeline](./ci.md) - Contracts CI workflow, coverage, and local environment
10. [Deployment](./deployment.md) - Deploy contracts to testnet/mainnet
11. [Benchmarks](./benchmarks.md) - Soroban cost benchmarks and regression guarding
12. [Migrations](./migrations.md) - Contract upgrade procedures, rollback, and data compatibility
13. [Upgrade & migration strategy](./upgrade-migration-strategy.md) - RBAC-admin-gated upgrades and `migrate_state`
14. [Building on Windows](./windows-build.md) - Fixing "export ordinal too large" (MinGW) and WASM-only build

## Quick Start

```rust
// Initialize contract
let contract = PayrollContract::new(&env);
contract.initialize(&env, &owner_address);

// Create payroll for an employee
let payroll = contract.create_or_update_escrow(
    &env,
    &employer_address,
    &employee_address,
    &token_address,
    &amount,
    &interval,
    &recurrence_frequency,
)?;

// Deposit tokens for salary payments
contract.deposit_tokens(&env, &employer_address, &token_address, &amount)?;

// Disburse salary
contract.disburse_salary(&env, &employer_address, &employee_address)?;
```

## Key Features

- **Automated Payroll Management**: Schedule and automate salary disbursements
- **Multi-Token Support**: Support for any Stellar asset
- **Recurring Payments**: Configurable payment intervals
- **Pause/Unpause**: Emergency controls for contract operations
- **Employee Self-Service**: Employees can withdraw their own salaries
- **Bulk Operations**: Process multiple payments in a single transaction
- **Comprehensive Events**: Full event logging for monitoring and analytics

## 🛠️ Developer Tools

StellopayCore provides comprehensive developer tools to help developers:

### CLI Tools
- **Contract Management** - Deploy, initialize, and manage contracts
- **Payroll Operations** - Create, update, and delete payroll entries
- **Payment Processing** - Process individual and bulk payments
- **Monitoring & Analytics** - Track contract performance and metrics

### Getting Started
```bash
# Install CLI tool
cargo install stellopay-cli
```

See the [Developer Tools](/docs/dev-tools/README.md) and [Integration Guide](/docs/integration/README.md) for detailed instructions.

## Getting Help

- Check the [API Documentation](./api/README.md) for detailed function references
- Review [Common Issues](./troubleshooting/README.md) for solutions to frequent problems
- See [Examples](./examples/README.md) for practical implementations
- Join our [Discord](https://discord.gg/stellopay) for community support

## Contract Features

- [Audit Logger Integration](./audit-logger-integration.md) - Append-only lifecycle audit entries for agreement transitions
- [Automated Compliance](./automated-compliance.md) - Configurable compliance rules, automatic checks, and alerts
- [Batch Agreement Creation](./batch-creation.md) - Create multiple payroll or escrow agreements in one transaction
- [Batch Payments](./batch-payments.md) - Process multiple payroll or milestone claims in one transaction
- [Conditional Payment Triggers](./conditional-triggers.md) - Trigger categories, boundary conditions, and failure modes
- [Employee Lifecycle Management](./employee-lifecycle-implementation.md) - Onboarding, offboarding, and status management
- [Encrypted Backup & Recovery](./encrypted-backup-recovery.md) - AES-256-GCM backup and recovery for agreement state
- [Grace Period & Extensions](./grace-period.md) - Cancellation grace periods and employer extension policies
- [Multi-Currency Support](./multi-currency.md) - Multi-currency payouts on top of single-token agreements
- [Payment Scheduling](./payment-scheduling.md) - Automated payment scheduling contract
- [Rate Limiting](./rate-limiting.md) - Per-address quotas over configurable time windows
- [Agreement State Machines](./state-machines.md) - Agreement lifecycle, disputes, and grace-period cancellation

## Compliance & Reporting

- [Compliance Reporting Schema](./compliance-reporting-schema.md) - Versioned `ComplianceReport` struct and aggregated views
- [Reporting & Compliance Summary](./reporting_compliance_summary.md) - Automated compliance monitoring, regulatory reporting, and analytics

## Testing

- [Chaos & Fault Injection Testing](./chaos-testing.md) - Chaos tests complementing functional and property-based suites
- [Invariant Assertions](./invariant-assertions.md) - Runtime invariant assertions for accounting integrity
- [Core State Invariants](./invariants.md) - Core state invariants enforced by the contract
- [Load Testing](./load-testing.md) - Load tests for on-chain contract behavior under high transaction volumes
- [Snapshot Testing](./snapshot-testing.md) - Snapshot (golden) testing approach and how to update snapshots

## Performance & Optimization

- [Gas Optimization Summary](./gas-optimization-summary.md) - Gas optimization enhancements for storage and loops
- [Storage Optimization Summary](./storage-optimization-summary.md) - Storage optimization for gas efficiency and scalability

## Operations

- [Emergency Pause Quick Reference](./emergency-pause-quick-reference.md) - Quick reference for emergency pause contract functions
- [Event Indexing](./event-indexing.md) - Indexing contract events for dashboards, history, and analytics

## Contributing

We welcome contributions. See [CONTRIBUTING.md](../CONTRIBUTING.md) for the build and test workflow, and [SECURITY.md](../SECURITY.md) for vulnerability reporting.
