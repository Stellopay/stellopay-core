//! Guards that the price oracle WASM only contains oracle code.
//!
//! `price_oracle` used to depend on the whole `stello_pay_contract` crate for
//! `PayrollContractClient`. Linking a contract crate as an rlib drags its code
//! into the oracle build and can export payroll entry points from the oracle
//! WASM. The oracle now talks to payroll through the slim `payroll-interface`
//! crate; these tests keep it that way.
//!
//! * `payroll_contract_is_not_a_normal_dependency` always runs and checks the
//!   manifest.
//! * `wasm_exports_only_oracle_entry_points` lists the function exports of the
//!   release WASM and requires them to be exactly the oracle's entry points.
//!   It needs the artifact, so build it first:
//!
//!   ```text
//!   cargo build -p price_oracle --release --target wasm32-unknown-unknown
//!   cargo test -p price_oracle --test wasm_exports -- --nocapture
//!   ```
//!
//!   Set `PRICE_ORACLE_WASM` to check a specific file. When no artifact is
//!   found the test reports that and passes, because `cargo test` runs before
//!   the WASM build in CI.

use std::collections::BTreeSet;
use std::path::PathBuf;

/// Every `#[contractimpl]` entry point of the oracle, i.e. the only function
/// exports its WASM may have.
const ORACLE_ENTRY_POINTS: &[&str] = &[
    "accept_ownership",
    "add_source",
    "cancel_ownership_transfer",
    "configure_pair",
    "disable_pair",
    "enable_pair",
    "get_owner",
    "get_pair_config",
    "get_pair_state",
    "get_price_checked",
    "initialize_oracle",
    "is_source_address",
    "propose_ownership",
    "push_price",
    "remove_source",
    "set_stale_halt_threshold",
];

/// Function exports soroban-sdk itself adds to every contract.
const SDK_FUNCTION_EXPORTS: &[&str] = &["_"];

/// Payroll entry points that leaked into the oracle WASM while it linked the
/// payroll crate. None of them may ever be exported by the oracle.
const PAYROLL_ENTRY_POINTS: &[&str] = &[
    "set_exchange_rate",
    "set_exchange_rate_admin",
    "create_or_update_escrow",
    "disburse_salary",
    "initialize",
];

#[test]
fn payroll_contract_is_not_a_normal_dependency() {
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read price_oracle Cargo.toml");

    let mut section = String::new();
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            section = trimmed.to_string();
            continue;
        }
        if section == "[dependencies]" {
            assert!(
                !trimmed.starts_with("stello_pay_contract"),
                "price_oracle must not link stello_pay_contract as a normal dependency; \
                 use payroll-interface (dev-dependency is fine for tests)"
            );
        }
    }
    assert!(
        manifest.contains("payroll-interface"),
        "price_oracle should reach payroll through the payroll-interface crate"
    );
}

#[test]
fn wasm_exports_only_oracle_entry_points() {
    let Some(path) = find_wasm() else {
        println!(
            "price_oracle.wasm not found; build it with \
             `cargo build -p price_oracle --release --target wasm32-unknown-unknown` \
             (or set PRICE_ORACLE_WASM) to check its exports"
        );
        return;
    };
    let bytes = std::fs::read(&path).expect("read price_oracle.wasm");
    let exports = function_exports(&bytes);
    println!("{} function exports:", path.display());
    for name in &exports {
        println!("  {name}");
    }

    for payroll in PAYROLL_ENTRY_POINTS {
        assert!(
            !exports.contains(*payroll),
            "price_oracle.wasm exports payroll entry point `{payroll}`"
        );
    }

    let expected: BTreeSet<String> = ORACLE_ENTRY_POINTS
        .iter()
        .chain(SDK_FUNCTION_EXPORTS)
        .map(|s| s.to_string())
        .collect();
    let unexpected: Vec<_> = exports.difference(&expected).collect();
    let missing: Vec<_> = ORACLE_ENTRY_POINTS
        .iter()
        .filter(|name| !exports.contains(**name))
        .collect();
    assert!(
        unexpected.is_empty() && missing.is_empty(),
        "price_oracle.wasm exports differ from the oracle entry points\n  unexpected: {unexpected:?}\n  missing: {missing:?}"
    );
}

fn find_wasm() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PRICE_ORACLE_WASM") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "PRICE_ORACLE_WASM={} does not exist",
            path.display()
        );
        return Some(path);
    }
    // contracts/price_oracle -> onchain/target
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    ["wasm32-unknown-unknown", "wasm32v1-none"]
        .iter()
        .map(|triple| target.join(triple).join("release/price_oracle.wasm"))
        .find(|path| path.is_file())
}

/// Names of all function exports in a WASM module (export kind 0).
fn function_exports(bytes: &[u8]) -> BTreeSet<String> {
    assert!(
        bytes.len() >= 8 && &bytes[..4] == b"\0asm",
        "not a WASM module"
    );
    let mut pos = 8;
    let mut names = BTreeSet::new();
    while pos < bytes.len() {
        let id = bytes[pos];
        pos += 1;
        let size = read_leb_u32(bytes, &mut pos) as usize;
        let end = pos + size;
        if id == 7 {
            let count = read_leb_u32(bytes, &mut pos);
            for _ in 0..count {
                let len = read_leb_u32(bytes, &mut pos) as usize;
                let name = std::str::from_utf8(&bytes[pos..pos + len])
                    .expect("export name is UTF-8")
                    .to_string();
                pos += len;
                let kind = bytes[pos];
                pos += 1;
                let _index = read_leb_u32(bytes, &mut pos);
                if kind == 0 {
                    names.insert(name);
                }
            }
        }
        pos = end;
    }
    names
}

fn read_leb_u32(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut result = 0u32;
    let mut shift = 0;
    loop {
        let byte = bytes[*pos];
        *pos += 1;
        result |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return result;
        }
        shift += 7;
    }
}
