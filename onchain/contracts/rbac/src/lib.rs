#![no_std]
#![allow(deprecated)] // env.events().publish() — codebase-wide pattern

pub use rbac_interface::Role;
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, symbol_short, Address,
    Env, Vec,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    /// Caller is not the admin, and only the admin may grant a role.
    OnlyAdminCanGrant = 1,
    /// Caller is not the admin, and only the admin may revoke a role.
    OnlyAdminCanRevoke = 2,
    /// Refused: the owner's admin role may not be revoked, which would leave the contract unadministrable.
    CannotRevokeAdminFromOwner = 3,
    /// Refused: the owner must retain at least one role.
    CannotRevokeAllRolesFromOwner = 4,
    /// Caller does not hold the role the operation requires.
    CallerDoesNotHoldRole = 5,
    /// Target address does not hold the role the operation requires.
    MissingRequiredRole = 6,
    /// No ownership transfer is pending, so there is nothing to accept or cancel.
    NoPendingOwner = 7,
    /// Caller is not the pending owner recorded for the in-flight transfer.
    NotPendingOwner = 8,
    /// The contract has not been initialized or its owner is not set.
    NotInitialized = 9,
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// Storage keys for the RBAC contract.
#[contracttype]
#[derive(Clone)]
enum StorageKey {
    /// One-time initialization flag.
    Initialized,
    /// Contract owner / bootstrap admin.
    Owner,
    /// Pending owner for two-step ownership transfer.
    PendingOwner,
    /// Roles assigned to an address: Address -> Vec<Role>.
    Roles(Address),
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// @dev Reverts if the contract has not been initialized.
fn require_initialized(env: &Env) {
    let initialized: bool = env
        .storage()
        .persistent()
        .get(&StorageKey::Initialized)
        .unwrap_or(false);
    if !initialized {
        panic_with_error!(env, Error::NotInitialized);
    }
}

/// @dev Reads the role vector for `addr`. Returns an empty vector when
///      no roles have been assigned.
fn read_roles(env: &Env, addr: &Address) -> Vec<Role> {
    env.storage()
        .persistent()
        .get::<_, Vec<Role>>(&StorageKey::Roles(addr.clone()))
        .unwrap_or_else(|| Vec::new(env))
}

/// @dev Persists the role vector for `addr`.
fn write_roles(env: &Env, addr: &Address, roles: &Vec<Role>) {
    env.storage()
        .persistent()
        .set(&StorageKey::Roles(addr.clone()), roles);
}

/// @dev Returns true if `role` appears directly in the vector.
fn has_exact_role(roles: &Vec<Role>, role: &Role) -> bool {
    for i in 0..roles.len() {
        if &roles.get(i).unwrap() == role {
            return true;
        }
    }
    false
}

/// Returns true if a granted role implies `required` according to the
/// inheritance rules:
///
/// - Admin: implies **all** roles.
/// - Employer: implies Employer and Employee.
/// - Employee: implies Employee only.
/// - Arbiter: implies Arbiter only.
pub fn role_implies(granted: &Role, required: &Role) -> bool {
    use Role::*;
    matches!(
        (granted, required),
        (Admin, _)
            | (Employer, Employer)
            | (Employer, Employee)
            | (Employee, Employee)
            | (Arbiter, Arbiter)
    )
}

/// @dev Returns true if `addr` holds any role that implies `required`.
fn has_implied_role(env: &Env, addr: &Address, required: &Role) -> bool {
    let roles = read_roles(env, addr);
    for i in 0..roles.len() {
        let r = roles.get(i).unwrap();
        if role_implies(&r, required) {
            return true;
        }
    }
    false
}

/// @dev Reads the current contract owner.
fn read_owner(env: &Env) -> Address {
    env.storage()
        .persistent()
        .get::<_, Address>(&StorageKey::Owner)
        .unwrap_or_else(|| panic_with_error!(env, Error::NotInitialized))
}

// ---------------------------------------------------------------------------
// Contract
// ---------------------------------------------------------------------------

#[contract]
pub struct RbacContract;

#[contractimpl]
impl RbacContract {
    // -----------------------------------------------------------------------
    // Initialization
    // -----------------------------------------------------------------------

    /// @notice Initializes the RBAC contract and assigns the bootstrap admin.
    /// @dev Can only be called once. The `owner` is granted the `Admin` role.
    ///      Emits event `("RBAC", "init")` with the owner address.
    /// @param owner Address that becomes contract owner and initial admin.
    pub fn initialize(env: Env, owner: Address) {
        owner.require_auth();

        let initialized: bool = env
            .storage()
            .persistent()
            .get(&StorageKey::Initialized)
            .unwrap_or(false);
        assert!(!initialized, "Already initialized");

        env.storage().persistent().set(&StorageKey::Owner, &owner);
        env.storage()
            .persistent()
            .set(&StorageKey::Initialized, &true);

        let mut roles = Vec::new(&env);
        roles.push_back(Role::Admin);
        write_roles(&env, &owner, &roles);

        env.events()
            .publish((symbol_short!("RBAC"), symbol_short!("init")), &owner);
    }

    // -----------------------------------------------------------------------
    // Role management
    // -----------------------------------------------------------------------

    /// @notice Grants a role to a target address.
    /// @dev Caller must have the `Admin` role. Duplicate grants are no-ops.
    ///      Emits event `("RBAC", "grant")` with `(target, role)`.
    /// @param caller Address requesting the change; must authenticate.
    /// @param target Address to receive the role.
    /// @param role   Role to grant.
    pub fn grant_role(env: Env, caller: Address, target: Address, role: Role) {
        require_initialized(&env);
        caller.require_auth();

        if !has_implied_role(&env, &caller, &Role::Admin) {
            panic_with_error!(&env, Error::OnlyAdminCanGrant);
        }

        let mut roles = read_roles(&env, &target);
        if !has_exact_role(&roles, &role) {
            roles.push_back(role.clone());
            write_roles(&env, &target, &roles);
        }

        env.events().publish(
            (symbol_short!("RBAC"), symbol_short!("grant")),
            (&target, &role),
        );
    }

    /// @notice Revokes a role from a target address.
    /// @dev Caller must have the `Admin` role. The owner's `Admin` role
    ///      cannot be revoked (prevents lockout). Revoking a role the
    ///      target doesn't have is a no-op.
    ///      Emits event `("RBAC", "revoke")` with `(target, role)`.
    /// @param caller Address requesting the change; must authenticate.
    /// @param target Address losing the role.
    /// @param role   Role to revoke.
    pub fn revoke_role(env: Env, caller: Address, target: Address, role: Role) {
        require_initialized(&env);
        caller.require_auth();

        if !has_implied_role(&env, &caller, &Role::Admin) {
            panic_with_error!(&env, Error::OnlyAdminCanRevoke);
        }

        // Prevent revoking Admin from the contract owner – avoids lockout.
        let owner = read_owner(&env);
        if target == owner && role == Role::Admin {
            panic_with_error!(&env, Error::CannotRevokeAdminFromOwner);
        }

        let mut roles = read_roles(&env, &target);
        let mut i = 0u32;
        while i < roles.len() {
            if roles.get(i).as_ref().map(|r| r == &role).unwrap_or(false) {
                roles.remove(i);
                break;
            }
            i += 1;
        }
        write_roles(&env, &target, &roles);

        env.events().publish(
            (symbol_short!("RBAC"), symbol_short!("revoke")),
            (&target, &role),
        );
    }

    /// @notice Grants multiple roles to a target in a single call.
    /// @dev Caller must have `Admin` role. Duplicates within the batch
    ///      or already-held roles are silently skipped.
    /// @param caller Address requesting the change; must authenticate.
    /// @param target Address to receive the roles.
    /// @param roles  Vector of roles to grant.
    pub fn bulk_grant(env: Env, caller: Address, target: Address, roles_to_grant: Vec<Role>) {
        require_initialized(&env);
        caller.require_auth();

        if !has_implied_role(&env, &caller, &Role::Admin) {
            panic_with_error!(&env, Error::OnlyAdminCanGrant);
        }

        let mut current = read_roles(&env, &target);
        for i in 0..roles_to_grant.len() {
            let role = roles_to_grant.get(i).unwrap();
            if !has_exact_role(&current, &role) {
                current.push_back(role);
            }
        }
        write_roles(&env, &target, &current);
    }

    /// @notice Revokes multiple roles from a target in a single call.
    /// @dev Caller must have `Admin` role. Duplicates within the batch
    ///      or already-not-held roles are silently skipped. The owner's
    ///      `Admin` role cannot be revoked (prevents lockout).
    /// @param caller Address requesting the change; must authenticate.
    /// @param target Address to lose the roles.
    /// @param roles  Vector of roles to revoke.
    pub fn bulk_revoke(env: Env, caller: Address, target: Address, roles_to_revoke: Vec<Role>) {
        require_initialized(&env);
        caller.require_auth();

        if !has_implied_role(&env, &caller, &Role::Admin) {
            panic_with_error!(&env, Error::OnlyAdminCanRevoke);
        }

        let owner = read_owner(&env);

        let mut current = read_roles(&env, &target);
        for i in 0..roles_to_revoke.len() {
            let role = roles_to_revoke.get(i).unwrap();

            // Prevent revoking Admin from the contract owner – avoids lockout.
            if target == owner && role == Role::Admin {
                continue;
            }

            // Remove the role if present; skip if already not held.
            let mut j = 0u32;
            while j < current.len() {
                if current.get(j).as_ref().map(|r| *r == role).unwrap_or(false) {
                    current.remove(j);
                    break;
                }
                j += 1;
            }
        }
        write_roles(&env, &target, &current);
    }

    /// @notice Revokes all roles from a target address.
    /// @dev Caller must have `Admin` role. Cannot be used on the contract
    ///      owner (prevents lockout).
    /// @param caller Address requesting the change; must authenticate.
    /// @param target Address to strip of all roles.
    pub fn revoke_all(env: Env, caller: Address, target: Address) {
        require_initialized(&env);
        caller.require_auth();

        if !has_implied_role(&env, &caller, &Role::Admin) {
            panic_with_error!(&env, Error::OnlyAdminCanRevoke);
        }

        let owner = read_owner(&env);
        if target == owner {
            panic_with_error!(&env, Error::CannotRevokeAllRolesFromOwner);
        }

        write_roles(&env, &target, &Vec::new(&env));
    }

    /// @notice Allows a role holder to voluntarily renounce (self-revoke) a role.
    /// @dev The caller must authenticate and must currently hold the specified role.
    ///      Cannot renounce a role the caller does not hold.
    ///      Emits event `("RBAC", "renounce")` with `(caller, role)`.
    /// @param caller Address renouncing the role; must authenticate.
    /// @param role   Role to renounce.
    pub fn renounce_role(env: Env, caller: Address, role: Role) {
        require_initialized(&env);
        caller.require_auth();

        let mut roles = read_roles(&env, &caller);
        let mut found = false;
        let mut i = 0u32;
        while i < roles.len() {
            if roles.get(i).as_ref().map(|r| r == &role).unwrap_or(false) {
                roles.remove(i);
                found = true;
                break;
            }
            i += 1;
        }
        if !found {
            panic_with_error!(&env, Error::CallerDoesNotHoldRole);
        }

        write_roles(&env, &caller, &roles);

        env.events().publish(
            (symbol_short!("RBAC"), symbol_short!("renounce")),
            (&caller, &role),
        );
    }

    // -----------------------------------------------------------------------
    // Queries
    // -----------------------------------------------------------------------

    /// @notice Returns all roles directly assigned to an address.
    /// @dev Does not include inherited roles; use `has_role` for
    ///      inheritance-aware checks.
    /// @param addr Address to query.
    /// @return roles Vector of directly assigned roles.
    pub fn get_roles(env: Env, addr: Address) -> Vec<Role> {
        require_initialized(&env);
        read_roles(&env, &addr)
    }

    /// @notice Checks whether `addr` has a role that implies `required`.
    /// @dev Inheritance-aware (e.g. Admin implies Arbiter).
    /// @param addr     Address to check.
    /// @param required Role requirement.
    /// @return True if the role (direct or inherited) is satisfied.
    pub fn has_role(env: Env, addr: Address, required: Role) -> bool {
        require_initialized(&env);
        has_implied_role(&env, &addr, &required)
    }

    /// @notice Reverts if `addr` does not have a role that implies `required`.
    /// @dev Helper for integrating contracts to enforce authorization inline.
    /// @param addr     Address to check; must authenticate.
    /// @param required Role requirement.
    pub fn require_role(env: Env, addr: Address, required: Role) {
        require_initialized(&env);
        addr.require_auth();
        if !has_implied_role(&env, &addr, &required) {
            panic_with_error!(&env, Error::MissingRequiredRole);
        }
    }

    /// @notice Returns the current contract owner.
    /// @return owner The owner address.
    pub fn owner(env: Env) -> Address {
        require_initialized(&env);
        read_owner(&env)
    }

    // -----------------------------------------------------------------------
    // Ownership transfer (two-step)
    // -----------------------------------------------------------------------

    /// @notice Proposes a new owner. Must be accepted via `accept_ownership`.
    /// @dev Only the current owner may call this. The pending owner is stored
    ///      but has no privileges until they accept.
    ///      Emits event `("RBAC", "propose")` with the new_owner address.
    /// @param caller    Current owner; must authenticate.
    /// @param new_owner Proposed new owner address.
    pub fn transfer_ownership(env: Env, caller: Address, new_owner: Address) {
        require_initialized(&env);
        caller.require_auth();

        let owner = read_owner(&env);
        assert!(caller == owner, "Only owner can transfer ownership");

        env.storage()
            .persistent()
            .set(&StorageKey::PendingOwner, &new_owner);

        env.events().publish(
            (symbol_short!("RBAC"), symbol_short!("propose")),
            &new_owner,
        );
    }

    /// @notice Accepts a pending ownership transfer.
    /// @dev The caller must be the pending owner. On acceptance:
    ///      1. Admin role is granted to the new owner.
    ///      2. Admin role is revoked from the old owner.
    ///      3. Ownership record is updated.
    ///      Emits event `("RBAC", "owner")` with `(previous_owner, new_owner)`.
    /// @param caller Must be the pending owner; must authenticate.
    pub fn accept_ownership(env: Env, caller: Address) {
        require_initialized(&env);
        caller.require_auth();

        let pending: Address = env
            .storage()
            .persistent()
            .get(&StorageKey::PendingOwner)
            .unwrap_or_else(|| panic_with_error!(&env, Error::NoPendingOwner));
        if caller != pending {
            panic_with_error!(&env, Error::NotPendingOwner);
        }

        let old_owner = read_owner(&env);

        // Grant Admin to new owner.
        let mut new_roles = read_roles(&env, &caller);
        if !has_exact_role(&new_roles, &Role::Admin) {
            new_roles.push_back(Role::Admin);
            write_roles(&env, &caller, &new_roles);
        }

        // Revoke Admin from old owner — unless ownership was transferred to the
        // same address, in which case the revoke would undo the grant above and
        // leave the owner with no Admin role at all.
        if old_owner == caller {
            env.storage().persistent().remove(&StorageKey::PendingOwner);
            env.storage().persistent().set(&StorageKey::Owner, &caller);
            return;
        }

        let mut old_roles = read_roles(&env, &old_owner);
        let mut i = 0u32;
        while i < old_roles.len() {
            if old_roles
                .get(i)
                .as_ref()
                .map(|r| r == &Role::Admin)
                .unwrap_or(false)
            {
                old_roles.remove(i);
                break;
            }
            i += 1;
        }
        write_roles(&env, &old_owner, &old_roles);

        // Update owner record.
        env.storage().persistent().set(&StorageKey::Owner, &caller);
        env.storage().persistent().remove(&StorageKey::PendingOwner);

        env.events().publish(
            (symbol_short!("RBAC"), symbol_short!("owner")),
            (&old_owner, &caller),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, RbacContract, RbacContractClient, StorageKey};
    use soroban_sdk::{testutils::Address as _, Address, Env};

    #[test]
    fn owner_lookup_without_stored_owner_returns_not_initialized() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RbacContract, ());
        let client = RbacContractClient::new(&env, &id);
        let owner = Address::generate(&env);
        client.initialize(&owner);

        env.as_contract(&id, || {
            env.storage().persistent().remove(&StorageKey::Owner);
        });

        assert_eq!(
            client.try_owner(),
            Err(Ok(soroban_sdk::Error::from(Error::NotInitialized)))
        );
    }

    #[test]
    fn owner_query_before_initialization_returns_not_initialized() {
        let env = Env::default();
        let id = env.register(RbacContract, ());
        let client = RbacContractClient::new(&env, &id);

        assert_eq!(
            client.try_owner(),
            Err(Ok(soroban_sdk::Error::from(Error::NotInitialized)))
        );
    }
}
