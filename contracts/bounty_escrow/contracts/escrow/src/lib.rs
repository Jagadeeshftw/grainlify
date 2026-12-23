#![no_std]
// Soroban's #[contractimpl] and #[contractclient] macros generate client/adapter
// functions that mirror every entrypoint's parameter list. Many of our handlers
// legitimately need 8 parameters; raising the threshold crate-wide avoids dozens
// of per-function #[allow] annotations.
#![allow(
    clippy::too_many_arguments,
    clippy::len_zero,
    clippy::manual_pattern_char_comparison,
    clippy::iter_cloned_collect,
    clippy::useless_conversion,
    unused_imports,
    unused_variables,
    dead_code,
    non_upper_case_globals
)]
//! # Bounty Escrow Contract
//!
//! Manages individual bounty escrows on Stellar: per-bounty fund locking, contributor
//! release, refund workflows, capability-based one-time-token authorization, participant
//! filtering (whitelist/blocklist), multi-token support, and admin rotation.
//!
//! ## ABI Stability
//!
//! The complete public interface of this contract — including stability classifications
//! (`STABLE` / `EVOLVING` / `INTERNAL`), breaking-change rules, and all types that are
//! duplicated in facade bindings — is documented in the cross-contract ABI stability matrix:
//!
//! **[`docs/abi-stability-matrix.md`](../../../../docs/abi-stability-matrix.md)**
//!
//! ### Synchronization risks in this crate
//! - `EscrowStatus` is exhaustively matched in `escrow-view-facade/src/lib.rs` and
//!   `escrow-view-facade/src/bounty_escrow_bindings.rs`. Adding a new variant is **breaking**
//!   for both facade copies until they are updated simultaneously.
//! - `EscrowMetadata`, `PauseFlags`, `Escrow`, and `EscrowWithId` are mirrored in
//!   `bounty_escrow_bindings.rs`. Field additions, removals, or reorders **must** be applied
//!   to the binding in the same PR.
//! - `AnonymousParty` is mirrored in the binding; variant reorder is an XDR-breaking change.

mod events;
pub mod gas_budget;
pub(crate) mod invariants;
pub(crate) mod multitoken_invariants;
mod reentrancy_guard;
pub(crate) mod timelock;
mod validation;
// Pre-existing broken test modules excluded from compilation until their referenced types/methods are implemented:
// Issue #1294: PartiallyRefunded accounting tests
#[cfg(test)]
mod test_boundary_edge_cases;
// #[cfg(test)] mod test_cross_contract_interface; // pre-existing breakage: references unimplemented methods
// #[cfg(test)] mod test_deterministic_randomness;
// #[cfg(test)] mod test_multi_region_treasury;
#[cfg(test)]
mod test_multi_region_treasury;
#[cfg(test)]
mod test_rbac;
// #[cfg(test)] mod test_rbac;
// Analytics & monitoring suite – enabled by issue #1882 (all referenced
// functions are now implemented).
// #[cfg(test)] mod test_analytics_monitoring; // pre-existing breakage: depends on query/metadata/analytics API never implemented (see #1975 CI)
// #[cfg(test)] mod test_renew_rollover;
// #[cfg(test)] mod test_risk_flags;
mod traits;
pub mod upgrade_safety;

#[cfg(test)]
mod capability_replay_tests;
#[cfg(test)]
mod test_fee_on_transfer;
#[cfg(test)]
mod test_draft_state;
#[cfg(test)]
mod test_fee_routing;
#[cfg(test)]
mod test_filter_pagination;
#[cfg(test)]
mod test_frozen_balance;
#[cfg(test)]
mod test_metadata_retry;
#[cfg(test)]
mod test_multi_token_fees;
#[cfg(test)]
mod test_reentrancy_guard;
#[cfg(test)]
mod test_reentrancy_malicious_token;
#[cfg(test)]
mod test_admin_rotation;
#[cfg(test)]
mod event_payload_fixtures;
#[cfg(test)]
mod test_timelock;
// #[cfg(test)] mod test_archival_ttl; // pre-existing breakage: depends on query/metadata/analytics API never implemented (see #1975 CI)
#[cfg(test)]
mod test_bounded_pagination;
#[cfg(test)]
mod test_claim_tickets;
#[cfg(test)]
mod test_deterministic_event_ordering;
#[cfg(test)]
mod test_event_payload_fixtures;
#[cfg(test)]
mod test_event_schema;
#[cfg(test)]
mod test_compatibility;
// TODO(drips-wave): re-enable — test_simulate_payout_auth.rs was never committed (PR #2059)

// Dispatcher only needs the contract macros and basic SDK types;
// all event/type imports are in the individual feature modules.
#[allow(unused_imports)]
use crate::events::{
    emit_admin_rotation_accepted, emit_admin_rotation_cancelled, emit_admin_rotation_proposed,
    emit_admin_rotation_timelock_updated, emit_batch_funds_locked, emit_batch_funds_released,
    emit_deprecation_state_changed, emit_funds_locked, emit_funds_locked_anon, emit_funds_refunded,
    emit_funds_released, emit_participant_filter_mode_changed, emit_participant_filter_queried,
    emit_refund_approval_consumed, emit_refund_approval_set, emit_risk_flags_updated,
    BatchFundsLocked, BatchFundsReleased, ClaimCancelled, ClaimCreated, ClaimExecuted,
    CriticalOperationOutcome, DeprecationStateChanged, EscrowPublished, FundsLocked,
    FundsLockedAnon, FundsRefunded, FundsReleased, ParticipantFilterModeChanged,
    ParticipantFilterQueried, RefundApprovalConsumed, RefundApprovalSet, RefundTriggerType,
    RiskFlagsUpdated, EVENT_VERSION_V2,
};
use soroban_sdk::{
    contract, contractclient, contracterror, contractimpl, contracttype, symbol_short, token, vec,
    Address, BytesN, Env, String, Symbol, Vec,
};

pub(crate) mod anti_abuse;
pub(crate) mod monitoring;
pub mod rbac;

/// Feature modules (internal implementation split)
pub(crate) mod admin;
pub(crate) mod analytics;
pub(crate) mod capability;
pub(crate) mod claim_tickets;
pub(crate) mod claims;
pub(crate) mod fee;
pub(crate) mod gas;
pub(crate) mod index;
pub(crate) mod lock;
pub(crate) mod participant_filter;
pub(crate) mod pause_freeze;
pub(crate) mod query;
pub(crate) mod refund;
pub(crate) mod release;
pub(crate) mod renewal;
pub(crate) mod risk_flags;

pub use crate::timelock::{ActionPayload, ActionStatus, ActionType, PendingAction, TimelockConfig};

pub(crate) const BASIS_POINTS: i128 = 10_000;
pub(crate) const MAX_FEE_RATE: i128 = 5_000; // 50% max fee
pub(crate) const MAX_BATCH_SIZE: u32 = 20;
pub(crate) const DEFAULT_ADMIN_ROTATION_TIMELOCK: u64 = 86_400;
pub(crate) const MIN_ADMIN_ROTATION_TIMELOCK: u64 = 3_600;
pub(crate) const MAX_ADMIN_ROTATION_TIMELOCK: u64 = 2_592_000;
pub(crate) const MIN_TIMELOCK_DELAY: u64 = 3_600;
pub(crate) const DEFAULT_TIMELOCK_DELAY: u64 = 86_400;
pub(crate) const MAX_TIMELOCK_DELAY: u64 = 2_592_000;

extern crate grainlify_core;

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum DisputeOutcome {
    ResolvedInFavorOfContributor = 1,
    ResolvedInFavorOfDepositor = 2,
    CancelledByAdmin = 3,
    Refunded = 4,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum DisputeReason {
    Expired = 1,
    UnsatisfactoryWork = 2,
    Fraud = 3,
    QualityIssue = 4,
    Other = 5,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ReleaseType {
    Manual = 1,
    Automatic = 2,
}

// `export = false`: the XDR contract spec caps UDT enums at 50 cases and this
// enum has grown past that, so spec generation panics (LengthExceedsMax).
// Conversion impls are still generated; only the spec entry is omitted.
#[contracterror(export = false)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    AlreadyInitialized = 1,
    NotInitialized = 2,
    BountyExists = 55,
    BountyNotFound = 56,
    FundsNotLocked = 57,
    DeadlineNotPassed = 6,
    Unauthorized = 7,
    InvalidFeeRate = 8,
    FeeRecipientNotSet = 9,
    InvalidBatchSize = 10,
    BatchSizeMismatch = 11,
    DuplicateBountyId = 12,
    /// Returned when amount is invalid (zero, negative, or exceeds available)
    InvalidAmount = 13,
    /// Returned when deadline is invalid (in the past or too far in the future)
    InvalidDeadline = 14,
    /// Returned when contract has insufficient funds for the operation
    InsufficientFunds = 16,
    /// Returned when refund is attempted without admin approval
    RefundNotApproved = 17,
    FundsPaused = 18,
    /// Returned when lock amount is below the configured policy minimum (Issue #62)
    AmountBelowMinimum = 19,
    /// Returned when lock amount is above the configured policy maximum (Issue #62)
    AmountAboveMaximum = 20,
    /// Returned when refund is blocked by a pending claim/dispute
    NotPaused = 21,
    ClaimPending = 22,
    /// Returned when claim ticket is not found
    TicketNotFound = 23,
    /// Returned when claim ticket has already been used (replay prevention)
    TicketAlreadyUsed = 24,
    /// Returned when claim ticket has expired
    TicketExpired = 25,
    CapabilityNotFound = 26,
    CapabilityExpired = 27,
    CapabilityRevoked = 28,
    CapabilityActionMismatch = 29,
    CapabilityAmountExceeded = 30,
    CapabilityUsesExhausted = 31,
    CapabilityExceedsAuthority = 32,
    InvalidAssetId = 33,
    /// Returned when new locks/registrations are disabled (contract deprecated)
    ContractDeprecated = 34,
    /// Returned when participant filtering is blocklist-only and the address is blocklisted
    ParticipantBlocked = 35,
    /// Returned when participant filtering is allowlist-only and the address is not allowlisted
    ParticipantNotAllowed = 36,
    /// Refund for anonymous escrow must go through refund_resolved (resolver provides recipient)
    AnonRefundRequiresResolution = 39,
    /// Anonymous resolver address not set in instance storage
    AnonymousResolverNotSet = 40,
    /// Bounty exists but is not an anonymous escrow (for refund_resolved)
    NotAnonymousEscrow = 41,
    /// Use get_escrow_info_v2 for anonymous escrows
    /// Returned when an upgrade safety pre-check fails
    UpgradeSafetyCheckFailed = 43,
    /// Returned when an operation's measured CPU or memory consumption exceeds
    /// the configured cap and [`gas_budget::GasBudgetConfig::enforce`] is `true`.
    /// The Soroban host reverts all storage writes and token transfers in the
    /// transaction atomically. Only reachable in test / testutils builds.
    GasBudgetExceeded = 44,
    /// Returned when an escrow is explicitly frozen by an admin hold.
    EscrowFrozen = 45,
    /// Returned when the escrow depositor is explicitly frozen by an admin hold.
    AddressFrozen = 46,
    /// A prior admin-rotation proposal must be accepted or cancelled first.
    AdminRotationAlreadyPending = 47,
    /// No admin-rotation proposal is currently pending.
    AdminRotationNotPending = 48,
    /// The pending admin must wait until the scheduled timelock elapses.
    AdminRotationTimelockActive = 49,
    /// The configured timelock duration is outside the accepted governance bounds.
    InvalidAdminRotationTimelock = 50,
    /// The proposed admin target is invalid for rotation.
    InvalidAdminRotationTarget = 51,
    /// Batch size cap is outside the accepted bounds (1..=MAX_BATCH_SIZE).
    InvalidBatchSizeCap = 52,
    /// High-value release timelock has not yet elapsed; call execute_queued_release after the delay.
    TimelockNotElapsed = 53,
    /// A release is already queued for this bounty; cancel it before queuing another.
    ReleaseAlreadyQueued = 54,
    /// Router address is not configured in contract instance storage
    RouterNotConfigured = 58,
    /// Slippage exceeded the maximum allowed bps
    SlippageExceeded = 59,
    /// Per-bounty fee routing is immutable once the bounty is Locked (or any
    /// later status); use `set_fee_routing_with_reason` for audited overrides.
    FeeRoutingLocked = 60,
    /// Returned when attempting to mutate an archived escrow
    EscrowArchived = 61,
    /// Returned when a claim ticket has been revoked and can no longer be redeemed or revoked.
    TicketInvalid = 62,
    /// Returned when a queued admin action does not exist.
    ActionNotFound = 63,
    /// No oracle is configured, or the configured oracle is disabled.
    OracleNotConfigured = 64,
    /// The caller does not match the configured oracle address.
    CallerNotOracle = 65,
    /// This bounty has already been refunded through the oracle path.
    OracleRefundAlreadyProcessed = 66,
    /// Returned when an operation is attempted before the anti-abuse cooldown expires.
    CooldownActive = 67,
    /// Returned when an address exceeds the configured anti-abuse rate limit.
    RateLimited = 68,
    /// Returned when accepting an admin transfer with no pending admin set.
    NoPendingAdmin = 69,
    /// Returned when accepting an admin transfer before the admin timelock expires.
    AdminTimelockActive = 70,
    /// Returned when a required string field or tag is empty.
    EmptyField = 71,
    /// Returned when a string field or tag exceeds the maximum allowed length.
    FieldTooLong = 72,
    /// Not enough multisig approvals have been recorded via `approve_large_release`
    /// to satisfy the current `required_signatures` threshold.
    InsufficientApprovals = 73,
}

/// Timelock-specific error aliases.
///
/// The numeric codes are pinned to existing `Error` discriminants so deployed
/// clients and the compatibility suite keep decoding the same contract error
/// values. New call sites should use these names rather than the legacy
/// variants they alias.
impl Error {
    pub const AdminActionTimelockActive: Error = Error::InvalidAdminRotationTarget;
    pub const TimelockEnabled: Error = Error::InvalidBatchSizeCap;
    pub const ActionAlreadyExecuted: Error = Error::ReleaseAlreadyQueued;
    pub const ActionAlreadyCancelled: Error = Error::BountyExists;
    pub const InvalidPayload: Error = Error::BountyNotFound;
    pub const DelayBelowMinimum: Error = Error::FundsNotLocked;
    pub const DelayAboveMaximum: Error = Error::RouterNotConfigured;
}

/// Minimum persistent-storage TTLs, measured in ledgers.
///
/// A write or economically meaningful read renews an entry when its remaining
/// TTL falls below the applicable minimum. Terminal records use the archival
/// minimum so they remain restorable without charging active-state rent
/// indefinitely.
pub const ESCROW_LIVE_TTL: u32 = 518_400;
pub const ESCROW_ARCHIVAL_TTL: u32 = 1_555_200;
pub const CLAIM_LIVE_TTL: u32 = 120_960;
pub const CLAIM_ARCHIVAL_TTL: u32 = 518_400;
pub const COMMITMENT_LIVE_TTL: u32 = 120_960;
pub const COMMITMENT_ARCHIVAL_TTL: u32 = 518_400;
pub const INDEX_LIVE_TTL: u32 = 1_555_200;
pub const INDEX_ARCHIVAL_TTL: u32 = 3_110_400;
pub(crate) const ARCHIVAL_MARKER_TTL: u32 = 6_220_800;
pub(crate) const TTL_RENEWAL_DIVISOR: u32 = 2;

/// Typed preflight result for persistent records tracked by the archival probe.
///
/// `Archived` means the record was written previously but its last guaranteed
/// live-until ledger has passed. A client must restore the persistent entry
/// before adding it to a contract invocation footprint.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PersistentRecordStatus {
    Missing,
    Live,
    Archived,
}

/// Bit flag: escrow or payout should be treated as elevated risk (indexers, UIs).
pub const RISK_FLAG_HIGH_RISK: u32 = 1 << 0;
/// Bit flag: manual or automated review is in progress; may restrict certain operations off-chain.
pub const RISK_FLAG_UNDER_REVIEW: u32 = 1 << 1;
/// Bit flag: restricted handling (e.g. compliance); informational for integrators.
pub const RISK_FLAG_RESTRICTED: u32 = 1 << 2;
/// Bit flag: aligned with soft-deprecation signaling; distinct from contract-level deprecation.
pub const RISK_FLAG_DEPRECATED: u32 = 1 << 3;

/// Mask covering all currently defined public risk flag bits (0–3).
/// Bits outside this mask are reserved; passing them to `update_risk_flags` or
/// `set_escrow_risk_flags` returns `Error::Unauthorized`.
pub const RISK_FLAG_MASK_ALL: u32 =
    RISK_FLAG_HIGH_RISK | RISK_FLAG_UNDER_REVIEW | RISK_FLAG_RESTRICTED | RISK_FLAG_DEPRECATED;

/// Maximum number of addresses that may appear in the risk-flag governor list.
// Reserved for upcoming multi-governor risk oversight feature.
#[allow(dead_code)]
pub(crate) const MAX_RISK_GOVERNORS: u32 = 16;

/// Notification preference flags (bitfield).
pub const NOTIFY_ON_LOCK: u32 = 1 << 0;
pub const NOTIFY_ON_RELEASE: u32 = 1 << 1;
pub const NOTIFY_ON_DISPUTE: u32 = 1 << 2;
pub const NOTIFY_ON_EXPIRATION: u32 = 1 << 3;

/// Mask covering all currently defined notification preference bits.
/// Bits outside this mask are reserved; passing them to
/// `set_notification_preferences` returns `Error::Unauthorized`.
pub const NOTIFICATION_PREFS_MASK: u32 =
    NOTIFY_ON_LOCK | NOTIFY_ON_RELEASE | NOTIFY_ON_DISPUTE | NOTIFY_ON_EXPIRATION;

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowMetadata {
    pub repo_id: u64,
    pub issue_id: u64,
    pub bounty_type: soroban_sdk::String,
    pub risk_flags: u32,
    pub notification_prefs: u32,
    pub reference_hash: Option<soroban_sdk::Bytes>,
}

/// Discovery metadata attached to a bounty escrow so off-chain indexers can
/// group and filter escrows by their originating repository, issue, type and
/// free-form tags.
///
/// This is intentionally distinct from [`EscrowMetadata`], which carries
/// on-chain risk flags and notification preferences.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BountyTaggingMetadata {
    /// Slug of the repository the bounty belongs to, e.g. `stellar/rs-soroban-sdk`.
    pub repo_id: Option<String>,
    /// Identifier of the originating issue or ticket.
    pub issue_id: Option<String>,
    /// Bounty classification, e.g. `bug_fix`, `feature`, `documentation`.
    pub bounty_type: Option<String>,
    /// Free-form tags used for faceted filtering.
    pub tags: Vec<String>,
    /// Extensible key/value pairs for consumers that need fields beyond the
    /// first-class ones above.
    pub custom_fields: Vec<(String, String)>,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EscrowStatus {
    Draft,
    Locked,
    Released,
    Refunded,
    PartiallyRefunded,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Escrow {
    pub depositor: Address,
    /// Total amount originally locked into this escrow.
    pub amount: i128,
    /// Amount still available for release; decremented on each partial_release.
    /// Reaches 0 when fully paid out, at which point status becomes Released.
    pub remaining_amount: i128,
    pub status: EscrowStatus,
    pub deadline: u64,
    pub refund_history: Vec<RefundRecord>,
    pub archived: bool,
    pub archived_at: Option<u64>,
}

/// Mutually exclusive participant filtering mode for lock_funds / batch_lock_funds.
///
/// * **Disabled**: No list check; any address may participate (allowlist still used only for anti-abuse bypass).
/// * **BlocklistOnly**: Only blocklisted addresses are rejected; all others may participate.
/// * **AllowlistOnly**: Only allowlisted (whitelisted) addresses may participate; all others are rejected.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParticipantFilterMode {
    /// Disable participant filtering. Any depositor may lock funds.
    Disabled = 0,
    /// Reject only addresses present in the blocklist.
    BlocklistOnly = 1,
    /// Accept only addresses present in the allowlist.
    AllowlistOnly = 2,
}

/// Paginated result from `query_whitelist` / `query_blocklist`.
///
/// `has_more` is `true` when the underlying list extends beyond `offset + items.len()`,
/// letting callers detect the end of the list without a separate count query.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParticipantListPage {
    pub items: Vec<Address>,
    pub total: u32,
    pub offset: u32,
    pub has_more: bool,
}

/// Kill-switch state: when deprecated is true, new escrows are blocked; existing escrows can complete or migrate.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeprecationState {
    pub deprecated: bool,
    pub migration_target: Option<Address>,
}

/// View type for deprecation status (exposed to clients).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeprecationStatus {
    pub deprecated: bool,
    pub migration_target: Option<Address>,
}

/// Anonymous escrow: only a 32-byte depositor commitment is stored on-chain.
/// Refunds require the configured resolver to call `refund_resolved(bounty_id, recipient)`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnonymousEscrow {
    pub depositor_commitment: BytesN<32>,
    pub amount: i128,
    pub remaining_amount: i128,
    pub status: EscrowStatus,
    pub deadline: u64,
    pub refund_history: Vec<RefundRecord>,
    pub archived: bool,
    pub archived_at: Option<u64>,
}

/// Depositor identity: either a concrete address (non-anon) or a 32-byte commitment (anon).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnonymousParty {
    Address(Address),
    Commitment(BytesN<32>),
}

/// Unified escrow view: exposes either address or commitment for depositor.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowInfo {
    pub depositor: AnonymousParty,
    pub amount: i128,
    pub remaining_amount: i128,
    pub status: EscrowStatus,
    pub deadline: u64,
    pub refund_history: Vec<RefundRecord>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefundEligibilityCode {
    EligibleDeadlinePassed,
    EligibleAdminApproval,
    IneligibleBountyNotFound,
    IneligibleAnonRequiresResolution,
    IneligibleRefundPaused,
    IneligibleEscrowFrozen,
    IneligibleAddressFrozen,
    IneligibleInvalidStatus,
    IneligibleClaimPending,
    IneligibleDeadlineNotPassed,
    IneligibleInvalidApproval,
    /// Refund would spend funds reserved by outstanding claim tickets.
    IneligibleTicketReserved,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefundEligibilityView {
    pub eligible: bool,
    pub code: RefundEligibilityCode,
    pub bounty_id: u64,
    pub amount: i128,
    pub recipient: Option<Address>,
    pub now: u64,
    pub deadline: u64,
    pub approval_present: bool,
}

/// Immutable audit record for an escrow-level or address-level freeze.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FreezeRecord {
    pub frozen: bool,
    pub reason: Option<soroban_sdk::String>,
    pub frozen_at: u64,
    pub frozen_by: Address,
}

/// Pending two-step admin rotation proposal.
///
/// Created by `propose_admin_rotation`; consumed by `accept_admin_rotation`.
/// Cancelled by `cancel_admin_rotation` (current admin only).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingAdminRotation {
    /// The proposed new admin address.
    pub proposed_admin: Address,
    /// Ledger timestamp when the proposal was created.
    pub proposed_at: u64,
    /// Earliest ledger timestamp at which `accept_admin_rotation` may be called.
    pub executable_after: u64,
    /// Current admin that created the proposal.
    pub proposed_by: Address,
}

// `export = false`: same 50-case XDR spec limit as `Error` above; storage keys
// are internal so the spec entry is not needed by external tooling anyway.
#[contracttype(export = false)]
pub enum DataKey {
    Admin,
    Token,
    Version,
    Escrow(u64),     // bounty_id
    EscrowAnon(u64), // bounty_id anonymous escrow variant
    Metadata(u64),
    EscrowIndex,             // Vec<u64> of all bounty_ids
    DepositorIndex(Address), // Vec<u64> of bounty_ids by depositor
    EscrowFreeze(u64),       // bounty_id -> FreezeRecord
    AddressFreeze(Address),  // address -> FreezeRecord
    FeeConfig,               // Fee configuration
    RefundApproval(u64),     // bounty_id -> RefundApproval
    ReentrancyGuard,
    MultisigConfig,
    ReleaseApproval(u64),        // bounty_id -> ReleaseApproval
    PendingClaim(u64),           // bounty_id -> ClaimRecord
    AdminTimelock,               // admin rotation timelock timestamp
    ClaimTicket(u64),            // ticket_id -> ClaimTicket
    TimelockDuration,            // admin rotation timelock duration
    BeneficiaryTickets(Address), // beneficiary -> Vec<u64>
    ClaimWindow,                 // u64 seconds (global config)
    PauseFlags,                  // PauseFlags struct
    AmountPolicy, // Option<(i128, i128)> — (min_amount, max_amount) set by set_amount_policy
    PerBountyFeeRouting(u64), // per-bounty fee routing config
    Capability(BytesN<32>), // capability_id -> Capability

    /// Marks a bounty escrow as using non-transferable (soulbound) reward tokens.
    /// When set, the token is expected to disallow further transfers after claim.
    NonTransferableRewards(u64), // bounty_id -> bool

    /// Kill switch: when set, new escrows are blocked; existing escrows can complete or migrate
    DeprecationState,
    /// Participant filter mode: Disabled | BlocklistOnly | AllowlistOnly (default Disabled)
    ParticipantFilterMode,

    /// Address of the resolver that may authorize refunds for anonymous escrows
    AnonymousResolver,

    /// Chain identifier (e.g., "stellar", "ethereum") for cross-network protection
    /// Per-token fee configuration keyed by token contract address.
    TokenFeeConfig(Address),
    ChainId,
    NetworkId,

    MaintenanceMode, // bool flag
    /// Timestamp when maintenance mode was last toggled.
    MaintenanceModeUpdatedAt,
    /// Admin that last toggled maintenance mode.
    MaintenanceModeUpdatedBy,
    /// Schema marker for maintenance mode hardening semantics.
    MaintenanceModeSchemaVersion,
    /// Per-operation gas budget caps configured by the admin.
    /// See [`gas_budget::GasBudgetConfig`].
    GasBudgetConfig,
    /// Per-bounty renewal history (`Vec<RenewalRecord>`).
    RenewalHistory(u64),
    /// Per-bounty rollover chain link metadata.
    CycleLink(u64),
    /// Ordered index of allowlisted participants for paginated queries.
    WhitelistIndex,
    /// Ordered index of blocklisted participants for paginated queries.
    BlocklistIndex,
    /// Stored schema marker for refund-eligibility view semantics.
    RefundEligibilitySchemaVersion,
    /// Stored schema marker for fee routing storage layout versioning.
    /// Increment when the `FeeConfig` or `TreasuryDestination` layout changes.
    FeeRoutingSchemaVersion,
    /// Runtime-configurable batch size caps for lock and release operations.
    BatchSizeCaps,
    /// Upgrade-safe marker for participant list storage semantics.
    /// Increment when `WhitelistIndex` / `BlocklistIndex` layout changes.
    ParticipantListSchemaVersion,
    /// Pending admin address for two-step admin rotation.
    PendingAdmin,
    /// Timestamp when the admin rotation was proposed (for timelock enforcement).
    AdminTransferTimestamp,
    /// Global high-value release timelock configuration (threshold + duration).
    HighValueConfig,
    /// Per-bounty queued release entry awaiting timelock expiry.
    QueuedRelease(u64),
    /// Upgrade-safe schema marker for high-value timelock config storage layout.
    /// Increment when `HighValueConfig` or `QueuedRelease` layout changes.
    HighValueConfigSchemaVersion,
    Router,
    /// Last guaranteed live-until ledger for a bounty escrow.
    ///
    /// These markers are appended so existing DataKey discriminants remain
    /// stable for deployed contracts.
    EscrowTtl(u64),
    /// Last guaranteed live-until ledger for a pending claim.
    ClaimTtl(u64),
    /// Last guaranteed live-until ledger for a capability commitment.
    CapabilityTtl(BytesN<32>),
    /// Last guaranteed live-until ledger for the global escrow index.
    EscrowIndexTtl,
    /// Last guaranteed live-until ledger for a depositor index.
    DepositorIndexTtl(Address),
    /// Discovery metadata for a bounty, stored separately from the risk-flag
    /// [`EscrowMetadata`]. See [`BountyTaggingMetadata`].
    ///
    /// Tagging keys are appended so existing DataKey discriminants remain
    /// stable for deployed contracts.
    TaggingMetadata(u64),
    /// Ordered index of bounty_ids that carry a given `repo_id`.
    TaggingRepoIndex(String),
    /// Ordered index of bounty_ids that carry a given `bounty_type`.
    TaggingTypeIndex(String),
    /// Ordered index of bounty_ids that carry a given tag.
    TaggingTagIndex(String),
    /// Generic admin-action timelock configuration.
    TimelockConfig,
    /// Monotonic counter for queued admin actions.
    ActionCounter,
    /// Queued admin action awaiting (or having completed) execution.
    PendingAction(u64),
    /// Monotonic counter backing claim-ticket ids (instance storage).
    ClaimTicketCounter,
    /// Total amount of a bounty reserved by outstanding claim tickets.
    TicketReserved(u64),
    /// Number of outstanding claim tickets across all bounties (instance storage).
    OutstandingTickets,
    /// Configured conditional-refund oracle address.
    OracleAddress,
    /// Whether oracle-triggered refunds are enabled.
    OracleEnabled,
    /// Marks a bounty refunded through oracle attestation.
    OracleRefundUsed(u64),
    /// Per-status index of bounty_ids for regular (non-anonymous) escrows.
    ///
    /// The `u32` payload is the [`EscrowStatus`] discriminant as defined by
    /// [`crate::index::status_discriminant`]. Appended so existing DataKey
    /// discriminants remain stable for deployed contracts.
    StatusIndex(u32),
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowWithId {
    pub bounty_id: u64,
    pub escrow: Escrow,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseFlags {
    pub lock_paused: bool,
    pub release_paused: bool,
    pub refund_paused: bool,
    pub pause_reason: Option<soroban_sdk::String>,
    pub paused_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AggregateStats {
    pub total_locked: i128,
    pub total_released: i128,
    pub total_refunded: i128,
    pub count_locked: u32,
    pub count_released: u32,
    pub count_refunded: u32,
}

/// Cursor returned by a partial `verify_state` audit.
///
/// Pass the complete value back unchanged to continue the audit.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationCursor {
    pub offset: u32,
    pub sum_remaining: i128,
    pub per_escrow_failures: u32,
    pub orphaned_index_entries: u32,
    pub refund_inconsistencies: u32,
}

/// Read-only result for one bounded page of the stored escrow invariant audit.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationReport {
    /// False if a violation has been observed in this page or an earlier page.
    pub healthy: bool,
    /// False until the final escrow index entry has been checked.
    pub complete: bool,
    /// Cursor to pass (as `Some(next_cursor)`) to the next `verify_state` call.
    /// Only meaningful while `complete` is false; once the audit is complete
    /// it holds the final accumulated totals.
    ///
    /// Not an `Option`: soroban-sdk 21's `#[contracttype]` cannot convert an
    /// `Option<user struct>` field to `ScVal`, which breaks the test client.
    pub next_cursor: VerificationCursor,
    /// Number of index entries checked by this page.
    pub page_size: u32,
    /// Total number of escrow IDs in the index.
    pub escrow_count: u32,
    /// Sum of active escrow remaining amounts checked through this page.
    pub sum_remaining: i128,
    /// Current token balance held by the contract.
    pub token_balance: i128,
    /// Set on the final page; compares active liabilities against token balance.
    pub balance_matches: Option<bool>,
    pub per_escrow_failures: u32,
    pub orphaned_index_entries: u32,
    pub refund_inconsistencies: u32,
    /// Violations discovered on this page.
    pub violations: Vec<String>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseStateChanged {
    pub operation: Symbol,
    pub paused: bool,
    pub admin: Address,
    pub reason: Option<soroban_sdk::String>,
    pub timestamp: u64,
}

// ═══════════════════════════════════════════════════════════════════════════════
// ADMIN ROTATION TYPES
// ═══════════════════════════════════════════════════════════════════════════════

/// Status of a pending admin rotation.
///
/// This struct provides comprehensive information about an in-progress admin rotation,
/// enabling frontends and indexers to display rotation progress and countdown timers.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminRotationStatus {
    /// The current active admin (still has authority until rotation completes).
    pub current_admin: Address,
    /// The pending admin waiting to accept the rotation.
    pub pending_admin: Address,
    /// Unix timestamp after which the rotation can be executed.
    pub execute_after: u64,
    /// Whether the timelock has elapsed and the rotation is ready for acceptance.
    pub is_executable: bool,
    /// Seconds remaining until the timelock expires (0 if already executable).
    pub remaining_seconds: u64,
    /// Current ledger timestamp when this status was queried.
    pub timestamp: u64,
}

/// Configuration parameters for admin rotation.
///
/// Provides the bounds and current state of the admin rotation timelock system.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminRotationConfig {
    /// Current timelock duration in seconds for new admin rotations.
    pub timelock_duration: u64,
    /// Minimum allowed timelock duration (1 hour = 3,600 seconds).
    pub min_timelock: u64,
    /// Maximum allowed timelock duration (30 days = 2,592,000 seconds).
    pub max_timelock: u64,
    /// Whether there is currently a pending admin rotation in progress.
    pub has_pending_rotation: bool,
    /// Current ledger timestamp when this config was queried.
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
/// Public view of anti-abuse config (rate limit and cooldown).
pub struct AntiAbuseConfigView {
    pub window_size: u64,
    pub max_operations: u32,
    pub cooldown_period: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
/// Treasury routing destination used for weighted multi-region fee distribution.
///
/// The `weight` field is interpreted relative to the sum of all configured
/// destination weights. Fee routing is deterministic: each destination receives
/// a proportional share and any rounding remainder is assigned to the final
/// destination in the configured order so accounting remains exact.
pub struct TreasuryDestination {
    /// Treasury wallet that receives routed fees.
    pub address: Address,
    /// Relative routing weight. Must be greater than zero when configured.
    pub weight: u32,
    /// Human-readable treasury region or routing label.
    pub region: String,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeConfig {
    /// Fee rate charged when funds are locked, expressed in basis points.
    pub lock_fee_rate: i128,
    /// Fee rate charged when funds are released, expressed in basis points.
    pub release_fee_rate: i128,
    /// Flat fee (token smallest units) added on each lock, before cap to deposit amount.
    pub lock_fixed_fee: i128,
    /// Flat fee added on each full release or partial payout, before cap to payout amount.
    pub release_fixed_fee: i128,
    pub fee_recipient: Address,
    /// Whether fee collection is enabled.
    pub fee_enabled: bool,
    /// Weighted treasury destinations used for multi-region routing.
    pub treasury_destinations: Vec<TreasuryDestination>,
    /// Whether multi-region treasury routing is enabled.
    pub distribution_enabled: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchSizeCaps {
    /// Maximum allowed item count for `batch_lock_funds`.
    pub lock_cap: u32,
    /// Maximum allowed item count for `batch_release_funds`.
    pub release_cap: u32,
}

/// Per-bounty fee routing override.
///
/// When set for a specific `bounty_id`, the fee collected on lock and release
/// for that bounty is split between a primary treasury and an optional partner
/// instead of using the global `FeeConfig` routing.
///
/// # Invariant
/// `treasury_bps + partner_bps == 10_000` (100 %) when `partner_recipient` is
/// `Some`. When `partner_recipient` is `None`, `treasury_bps` must equal
/// `10_000` and `partner_bps` must be `0`.
///
/// The fee *amount* is still computed from the global or per-token rate; this
/// struct only controls *where* the collected fee is sent.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PerBountyFeeRouting {
    /// Primary treasury recipient for this bounty's fees.
    pub treasury_recipient: Address,
    /// Treasury share in basis points (0–10 000).
    pub treasury_bps: i128,
    /// Optional partner / referral recipient.
    pub partner_recipient: Option<Address>,
    /// Partner share in basis points (0–10 000). Must be 0 when `partner_recipient` is `None`.
    pub partner_bps: i128,
}

/// Per-token fee configuration.
///
/// Allows different fee rates and recipients for each accepted token type.
/// When present, overrides the global `FeeConfig` for that specific token.
///
/// # Rounding protection
/// Fee amounts are always rounded **up** (ceiling division) so that
/// fractional stroops never reduce the fee to zero.  This prevents a
/// depositor from splitting a large deposit into many dust transactions
/// where floor-division would yield fee == 0 on every individual call.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenFeeConfig {
    /// Fee rate on lock, in basis points (1 bp = 0.01 %).
    pub lock_fee_rate: i128,
    /// Fee rate on release, in basis points.
    pub release_fee_rate: i128,
    pub lock_fixed_fee: i128,
    pub release_fixed_fee: i128,
    /// Address that receives fees collected for this token.
    pub fee_recipient: Address,
    /// Whether fee collection is active for this token.
    pub fee_enabled: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MultisigConfig {
    pub threshold_amount: i128,
    pub signers: Vec<Address>,
    pub required_signatures: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseApproval {
    pub bounty_id: u64,
    pub contributor: Address,
    pub approvals: Vec<Address>,
}

pub(crate) const REFUND_ELIGIBILITY_SCHEMA_VERSION_V1: u32 = 1;
pub(crate) const MAINTENANCE_MODE_SCHEMA_VERSION_V1: u32 = 1;
pub(crate) const PARTICIPANT_LIST_SCHEMA_VERSION_V1: u32 = 1;

/// Hard upper bound on the number of addresses returned per `query_whitelist` /
/// `query_blocklist` call. Callers that pass a larger `limit` are silently capped
/// to this value, keeping individual ledger operations bounded.
pub(crate) const MAX_PARTICIPANT_FILTER_PAGE_SIZE: u32 = 50;

pub(crate) const ADMIN_TIMELOCK: u64 = 60 * 60 * 24; // 24 hours

/// Current fee routing storage schema version.
///
/// Increment this constant whenever the `FeeConfig` or `TreasuryDestination`
/// layout changes in a breaking way. The value is written to instance storage
/// during `init` (and should be migrated during upgrades) so that upgrade
/// safety checks can detect schema mismatches.
pub(crate) const FEE_ROUTING_SCHEMA_VERSION_V1: u32 = 1;

/// Current risk-flags governance storage schema version.
///
/// Increment whenever the `EscrowMetadata::risk_flags` layout changes in a
/// breaking way. Written to instance storage during `init` so upgrade safety
/// checks can detect schema mismatches on legacy deployments.
// Retained for upgrade-safety schema migration; not yet consumed in the current code path.
#[allow(dead_code)]
pub(crate) const RISK_FLAGS_SCHEMA_VERSION_V1: u32 = 1;

/// Current high-value timelock config storage schema version.
///
/// Increment whenever the `HighValueConfig` or `QueuedRelease` struct layout
/// changes in a breaking way. Written to instance storage during `init` so
/// upgrade safety checks can detect schema mismatches on legacy deployments.
pub(crate) const HIGH_VALUE_CONFIG_SCHEMA_VERSION_V1: u32 = 1;

/// Bitmask of all valid public risk flag bits.
/// Any bits outside this mask are reserved and must be zero.
pub const RISK_FLAGS_VALID_MASK: u32 =
    RISK_FLAG_HIGH_RISK | RISK_FLAG_UNDER_REVIEW | RISK_FLAG_RESTRICTED | RISK_FLAG_DEPRECATED;

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimRecord {
    pub bounty_id: u64,
    pub recipient: Address,
    pub amount: i128,
    pub expires_at: u64,
    pub claimed: bool,
    pub reason: DisputeReason,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimTicket {
    pub ticket_id: u64,
    pub bounty_id: u64,
    pub beneficiary: Address,
    pub amount: i128,
    pub expires_at: u64,
    pub used: bool,
    pub issued_at: u64,
    pub revoked: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CapabilityAction {
    Claim,
    Release,
    Refund,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Capability {
    pub owner: Address,
    pub holder: Address,
    pub action: CapabilityAction,
    pub bounty_id: u64,
    pub amount_limit: i128,
    pub remaining_amount: i128,
    pub expiry: u64,
    pub remaining_uses: u32,
    pub revoked: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefundMode {
    /// Refunds the entire remaining escrow balance, ignoring `RefundApproval::amount`,
    /// and transitions the escrow to `EscrowStatus::Refunded` with `remaining_amount == 0`.
    Full,
    /// Refunds `RefundApproval::amount` from the remaining balance, transitioning to
    /// `EscrowStatus::PartiallyRefunded` (or `EscrowStatus::Refunded` if `remaining_amount` reaches 0).
    Partial,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefundApproval {
    pub bounty_id: u64,
    pub amount: i128,
    pub recipient: Address,
    pub mode: RefundMode,
    pub approved_by: Address,
    pub approved_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefundRecord {
    pub amount: i128,
    pub recipient: Address,
    pub timestamp: u64,
    pub mode: RefundMode,
}

/// Immutable record of one successful escrow renewal.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenewalRecord {
    /// Monotonic renewal sequence for this bounty (`1..=n`).
    pub cycle: u32,
    /// Previous deadline before renewal.
    pub old_deadline: u64,
    /// New deadline after renewal.
    pub new_deadline: u64,
    /// Additional funds deposited during renewal (`0` when extension-only).
    pub additional_amount: i128,
    /// Ledger timestamp when renewal was applied.
    pub renewed_at: u64,
}

/// Link metadata connecting bounty cycles in a rollover chain.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CycleLink {
    /// Previous bounty id in the chain (`0` for chain root).
    pub previous_id: u64,
    /// Next bounty id in the chain (`0` when no successor exists).
    pub next_id: u64,
    /// Zero-based chain depth for stored links (`0` root, `1` first successor, ...).
    pub cycle: u32,
}

/// A single escrow entry to lock within a [`BountyEscrowContract::batch_lock_funds`] call.
///
/// All items in a batch are sorted by ascending `bounty_id` before processing to ensure
/// deterministic execution order. If any item fails validation, the entire batch reverts.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockFundsItem {
    /// Unique identifier for the bounty. Must not already exist in persistent storage
    /// and must not appear more than once within the same batch (`DuplicateBountyId`).
    pub bounty_id: u64,
    /// Address of the depositor. Tokens are transferred **from** this address.
    /// `require_auth()` is called once per unique depositor across the batch.
    pub depositor: Address,
    /// Gross amount (in token base units) to lock into escrow. Must be `> 0`.
    /// If an `AmountPolicy` is active, the value must fall within `[min_amount, max_amount]`.
    pub amount: i128,
    /// Unix timestamp (seconds) after which the depositor may claim a refund
    /// without requiring admin approval. Must be in the future at lock time.
    pub deadline: u64,
}

/// A single escrow release entry within a [`BountyEscrowContract::batch_release_funds`] call.
///
/// All items in a batch are sorted by ascending `bounty_id` before processing to ensure
/// deterministic execution order. If any item fails validation, the entire batch reverts.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseFundsItem {
    /// Identifier of the bounty to release. The escrow record must exist (`BountyNotFound`)
    /// and must be in `Locked` status (`FundsNotLocked`).
    pub bounty_id: u64,
    /// Address of the contributor who will receive the released tokens.
    pub contributor: Address,
}

/// Result of a dry-run simulation. Indicates whether the operation would succeed
/// and the resulting state without mutating storage or performing transfers.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimulationResult {
    pub success: bool,
    pub error_code: u32,
    pub amount: i128,
    pub resulting_status: EscrowStatus,
    pub remaining_amount: i128,
}

/// Configuration for the high-value release timelock queue.
/// When a release amount exceeds `threshold`, it is placed in a queue that
/// becomes executable only after `duration` seconds have elapsed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HighValueConfig {
    pub threshold: i128,
    pub duration: u64,
}

/// A pending high-value release entry awaiting timelock expiry.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuedRelease {
    pub contributor: Address,
    pub amount: i128,
    pub executable_at: u64,
}

#[contract]
pub struct BountyEscrowContract;

// Soroban contract entrypoints often require 8+ parameters; suppressing the
// Soroban contract entrypoints often require 8+ parameters; suppressing the
// default 7-argument threshold avoids per-function annotations on every handler.
#[allow(clippy::too_many_arguments)]
#[contractimpl]
impl BountyEscrowContract {
    pub fn probe_escrow_archival(env: Env, bounty_id: u64) -> PersistentRecordStatus {
        crate::admin::probe_escrow_archival(env, bounty_id)
    }

    pub fn probe_claim_archival(env: Env, bounty_id: u64) -> PersistentRecordStatus {
        crate::admin::probe_claim_archival(env, bounty_id)
    }

    pub fn probe_commitment_archival(
        env: Env,
        capability_id: BytesN<32>,
    ) -> PersistentRecordStatus {
        crate::admin::probe_commitment_archival(env, capability_id)
    }

    pub fn probe_index_archival(env: Env) -> PersistentRecordStatus {
        crate::admin::probe_index_archival(env)
    }

    pub fn probe_depositor_index_archival(env: Env, depositor: Address) -> PersistentRecordStatus {
        crate::admin::probe_depositor_index_archival(env, depositor)
    }

    pub fn health_check(env: Env) -> monitoring::HealthStatus {
        crate::analytics::health_check(env)
    }

    pub fn get_analytics(env: Env) -> monitoring::Analytics {
        crate::analytics::get_analytics(env)
    }

    pub fn get_state_snapshot(env: Env) -> monitoring::StateSnapshot {
        crate::analytics::get_state_snapshot(env)
    }

    pub fn propose_admin(env: Env, new_admin: Address) -> Result<(), Error> {
        crate::admin::propose_admin(env, new_admin)
    }

    pub fn accept_admin(env: Env) -> Result<(), Error> {
        crate::admin::accept_admin(env)
    }

    pub fn cancel_admin_transfer(env: Env) -> Result<(), Error> {
        crate::admin::cancel_admin_transfer(env)
    }

    pub fn get_notification_preferences(env: Env, bounty_id: u64) -> Result<u32, Error> {
        crate::admin::get_notification_preferences(env, bounty_id)
    }

    pub fn set_notification_preferences(
        env: Env,
        bounty_id: u64,
        notification_prefs: u32,
    ) -> Result<(), Error> {
        crate::admin::set_notification_preferences(env, bounty_id, notification_prefs)
    }

    pub fn init(env: Env, admin: Address, token: Address) -> Result<(), Error> {
        crate::admin::init(env, admin, token)
    }

    pub fn init_with_network(
        env: Env,
        admin: Address,
        token: Address,
        chain_id: soroban_sdk::String,
        network_id: soroban_sdk::String,
    ) -> Result<(), Error> {
        crate::admin::init_with_network(env, admin, token, chain_id, network_id)
    }

    pub fn get_chain_id(env: Env) -> Option<soroban_sdk::String> {
        crate::admin::get_chain_id(env)
    }

    pub fn get_network_id(env: Env) -> Option<soroban_sdk::String> {
        crate::admin::get_network_id(env)
    }

    pub fn get_network_info(
        env: Env,
    ) -> (Option<soroban_sdk::String>, Option<soroban_sdk::String>) {
        crate::admin::get_network_info(env)
    }

    pub fn get_version(env: Env) -> u32 {
        crate::admin::get_version(env)
    }

    pub fn get_admin(env: Env) -> Option<Address> {
        crate::admin::get_admin(env)
    }

    pub fn set_version(env: Env, new_version: u32) -> Result<(), Error> {
        crate::admin::set_version(env, new_version)
    }

    pub fn get_max_batch_size(env: Env) -> u32 {
        crate::admin::get_max_batch_size(env)
    }

    pub fn get_batch_size_caps(env: Env) -> BatchSizeCaps {
        crate::admin::get_batch_size_caps(env)
    }

    pub fn set_batch_size_caps(env: Env, lock_cap: u32, release_cap: u32) -> Result<(), Error> {
        crate::admin::set_batch_size_caps(env, lock_cap, release_cap)
    }

    pub fn get_amount_policy(env: Env) -> Option<(i128, i128)> {
        crate::admin::get_amount_policy(env)
    }

    pub fn set_amount_policy(
        env: Env,
        admin: Address,
        min_amount: i128,
        max_amount: i128,
    ) -> Result<(), Error> {
        crate::admin::set_amount_policy(env, admin, min_amount, max_amount)
    }

    pub fn update_fee_config(
        env: Env,
        lock_fee_rate: Option<i128>,
        release_fee_rate: Option<i128>,
        lock_fixed_fee: Option<i128>,
        release_fixed_fee: Option<i128>,
        fee_recipient: Option<Address>,
        fee_enabled: Option<bool>,
    ) -> Result<(), Error> {
        crate::fee::update_fee_config(
            env,
            lock_fee_rate,
            release_fee_rate,
            lock_fixed_fee,
            release_fixed_fee,
            fee_recipient,
            fee_enabled,
        )
    }

    pub fn set_treasury_distributions(
        env: Env,
        destinations: Vec<TreasuryDestination>,
        distribution_enabled: bool,
    ) -> Result<(), Error> {
        crate::fee::set_treasury_distributions(env, destinations, distribution_enabled)
    }

    pub fn get_treasury_distributions(env: Env) -> (Vec<TreasuryDestination>, bool) {
        crate::fee::get_treasury_distributions(env)
    }

    pub fn set_fee_routing(
        env: Env,
        bounty_id: u64,
        treasury_recipient: Address,
        treasury_bps: i128,
        partner_recipient: Option<Address>,
        partner_bps: i128,
    ) -> Result<(), Error> {
        crate::fee::set_fee_routing(
            env,
            bounty_id,
            treasury_recipient,
            treasury_bps,
            partner_recipient,
            partner_bps,
        )
    }

    pub fn set_fee_routing_with_reason(
        env: Env,
        bounty_id: u64,
        treasury_recipient: Address,
        treasury_bps: i128,
        partner_recipient: Option<Address>,
        partner_bps: i128,
        reason: soroban_sdk::String,
    ) -> Result<(), Error> {
        crate::fee::set_fee_routing_with_reason(
            env,
            bounty_id,
            treasury_recipient,
            treasury_bps,
            partner_recipient,
            partner_bps,
            reason,
        )
    }

    pub fn get_fee_routing(env: Env, bounty_id: u64) -> Option<PerBountyFeeRouting> {
        crate::fee::get_fee_routing(env, bounty_id)
    }

    pub fn set_paused(
        env: Env,
        lock: Option<bool>,
        release: Option<bool>,
        refund: Option<bool>,
        reason: Option<soroban_sdk::String>,
    ) -> Result<(), Error> {
        crate::pause_freeze::set_paused(env, lock, release, refund, reason)
    }

    pub fn emergency_withdraw(env: Env, target: Address) -> Result<(), Error> {
        crate::pause_freeze::emergency_withdraw(env, target)
    }

    pub fn set_deprecated(
        env: Env,
        deprecated: bool,
        migration_target: Option<Address>,
    ) -> Result<(), Error> {
        crate::pause_freeze::set_deprecated(env, deprecated, migration_target)
    }

    pub fn get_deprecation_status(env: Env) -> DeprecationStatus {
        crate::pause_freeze::get_deprecation_status(env)
    }

    pub fn get_pause_flags(env: &Env) -> PauseFlags {
        crate::pause_freeze::get_pause_flags(env)
    }

    pub fn freeze_escrow(
        env: Env,
        bounty_id: u64,
        reason: Option<soroban_sdk::String>,
    ) -> Result<(), Error> {
        crate::pause_freeze::freeze_escrow(env, bounty_id, reason)
    }

    pub fn unfreeze_escrow(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::pause_freeze::unfreeze_escrow(env, bounty_id)
    }

    pub fn get_escrow_freeze_record(env: Env, bounty_id: u64) -> Option<FreezeRecord> {
        crate::pause_freeze::get_escrow_freeze_record(env, bounty_id)
    }

    pub fn get_escrow_info(env: Env, bounty_id: u64) -> Result<Escrow, Error> {
        crate::pause_freeze::get_escrow_info(env, bounty_id)
    }

    pub fn get_escrow(env: Env, bounty_id: u64) -> Result<Escrow, Error> {
        crate::pause_freeze::get_escrow(env, bounty_id)
    }

    pub fn get_refund_history(env: Env, bounty_id: u64) -> Result<Vec<RefundRecord>, Error> {
        crate::pause_freeze::get_refund_history(env, bounty_id)
    }

    pub fn get_balance(env: Env) -> Result<i128, Error> {
        crate::pause_freeze::get_balance(env)
    }

    pub fn freeze_address(
        env: Env,
        address: Address,
        reason: Option<soroban_sdk::String>,
    ) -> Result<(), Error> {
        crate::pause_freeze::freeze_address(env, address, reason)
    }

    pub fn unfreeze_address(env: Env, address: Address) -> Result<(), Error> {
        crate::pause_freeze::unfreeze_address(env, address)
    }

    pub fn get_address_freeze_record(env: Env, address: Address) -> Option<FreezeRecord> {
        crate::pause_freeze::get_address_freeze_record(env, address)
    }

    pub fn is_maintenance_mode(env: Env) -> bool {
        crate::pause_freeze::is_maintenance_mode(env)
    }

    pub fn get_maintenance_schema_version(env: Env) -> u32 {
        crate::pause_freeze::get_maintenance_schema_version(env)
    }

    pub fn set_maintenance_mode(
        env: Env,
        enabled: bool,
        reason: Option<String>,
    ) -> Result<(), Error> {
        crate::pause_freeze::set_maintenance_mode(env, enabled, reason)
    }

    pub fn propose_admin_rotation(env: Env, new_admin: Address) -> Result<u64, Error> {
        crate::admin::propose_admin_rotation(env, new_admin)
    }

    pub fn accept_admin_rotation(env: Env) -> Result<Address, Error> {
        crate::admin::accept_admin_rotation(env)
    }

    pub fn cancel_admin_rotation(env: Env) -> Result<(), Error> {
        crate::admin::cancel_admin_rotation(env)
    }

    pub fn set_rotation_timelock_duration(env: Env, duration: u64) -> Result<(), Error> {
        crate::admin::set_rotation_timelock_duration(env, duration)
    }

    pub fn get_rotation_timelock_duration(env: Env) -> u64 {
        crate::admin::get_rotation_timelock_duration(env)
    }

    pub fn get_pending_admin(env: Env) -> Option<Address> {
        crate::admin::get_pending_admin(env)
    }

    pub fn get_admin_rotation_timelock(env: Env) -> Option<u64> {
        crate::admin::get_admin_rotation_timelock(env)
    }

    pub fn get_admin_rotation_status(env: Env) -> Option<AdminRotationStatus> {
        crate::admin::get_admin_rotation_status(env)
    }

    pub fn get_admin_rotation_config(env: Env) -> AdminRotationConfig {
        crate::admin::get_admin_rotation_config(env)
    }

    pub fn set_whitelist(env: Env, address: Address, whitelisted: bool) -> Result<(), Error> {
        crate::participant_filter::set_whitelist(env, address, whitelisted)
    }

    pub fn set_whitelist_entry(env: Env, address: Address, whitelisted: bool) -> Result<(), Error> {
        crate::participant_filter::set_whitelist_entry(env, address, whitelisted)
    }

    pub fn set_blocklist(env: Env, address: Address, blocked: bool) -> Result<(), Error> {
        crate::participant_filter::set_blocklist(env, address, blocked)
    }

    pub fn set_blocklist_entry(env: Env, address: Address, blocked: bool) -> Result<(), Error> {
        crate::participant_filter::set_blocklist_entry(env, address, blocked)
    }

    pub fn set_filter_mode(env: Env, mode: ParticipantFilterMode) -> Result<(), Error> {
        crate::participant_filter::set_filter_mode(env, mode)
    }

    pub fn get_filter_mode(env: Env) -> ParticipantFilterMode {
        crate::participant_filter::get_filter_mode(env)
    }

    pub fn get_whitelist_count(env: Env) -> u32 {
        crate::participant_filter::get_whitelist_count(env)
    }

    pub fn get_blocklist_count(env: Env) -> u32 {
        crate::participant_filter::get_blocklist_count(env)
    }

    pub fn get_participant_schema_version(env: Env) -> u32 {
        crate::participant_filter::get_participant_schema_version(env)
    }

    pub fn query_whitelist(env: Env, offset: u32, limit: u32) -> ParticipantListPage {
        crate::participant_filter::query_whitelist(env, offset, limit)
    }

    pub fn query_blocklist(env: Env, offset: u32, limit: u32) -> ParticipantListPage {
        crate::participant_filter::query_blocklist(env, offset, limit)
    }

    pub fn get_aggregate_stats(env: Env) -> AggregateStats {
        crate::analytics::get_aggregate_stats(env)
    }

    /// Audit stored escrow invariants in bounded pages.
    ///
    /// Each call inspects at most 20 escrow IDs. Start with `None`, then pass
    /// `Some(report.next_cursor)` into the next call until `report.complete`. The
    /// final page reports whether accumulated active escrow liabilities equal
    /// the contract's token balance. This method only reads storage and token
    /// state. Callers must pass cursors through unchanged; cursor state carries
    /// totals from earlier pages. For a consistent whole-state result, avoid
    /// running the audit while escrow state is changing between page calls.
    pub fn verify_state(env: Env, cursor: Option<VerificationCursor>) -> VerificationReport {
        crate::multitoken_invariants::verify_state_page(&env, cursor)
    }

    /// Return the number of escrow IDs recorded in the global index.
    pub fn get_escrow_count(env: Env) -> u32 {
        env.storage()
            .persistent()
            .get::<DataKey, Vec<u64>>(&DataKey::EscrowIndex)
            .unwrap_or(Vec::new(&env))
            .len()
    }

    /// Paginated, read-only query over escrows filtered by `status`.
    ///
    /// Backed by the `StatusIndex` secondary index maintained at write time.
    /// `limit` is clamped to `MAX_QUERY_PAGE_SIZE` (50); out-of-range offsets
    /// return an empty page. Anonymous escrows are excluded (they have no
    /// address-bearing [`Escrow`] record).
    pub fn query_escrows_by_status(
        env: Env,
        status: EscrowStatus,
        offset: u32,
        limit: u32,
    ) -> Vec<EscrowWithId> {
        crate::query::query_by_status(&env, status, offset, limit)
    }

    /// Paginated bounty ids for a single escrow status (lightweight variant
    /// of [`Self::query_escrows_by_status`] that skips record hydration).
    pub fn get_escrow_ids_by_status(
        env: Env,
        status: EscrowStatus,
        offset: u32,
        limit: u32,
    ) -> Vec<u64> {
        crate::query::ids_by_status(&env, status, offset, limit)
    }

    /// Paginated, read-only query over escrows filtered by `depositor`.
    ///
    /// Backed by `DataKey::DepositorIndex`, maintained at write time.
    pub fn query_escrows_by_depositor(
        env: Env,
        depositor: Address,
        offset: u32,
        limit: u32,
    ) -> Vec<EscrowWithId> {
        crate::query::query_by_depositor(&env, &depositor, offset, limit)
    }

    /// Paginated, read-only query over escrows with
    /// `min_amount <= escrow.amount <= max_amount` (bounds inclusive).
    ///
    /// No dedicated index exists for amount; the scan walks `EscrowIndex`
    /// and is hard-bounded per call — see `query` module docs for the cost
    /// model. Narrow with the status/depositor queries for large datasets.
    pub fn query_escrows_by_amount(
        env: Env,
        min_amount: i128,
        max_amount: i128,
        offset: u32,
        limit: u32,
    ) -> Vec<EscrowWithId> {
        crate::query::query_by_amount(&env, min_amount, max_amount, offset, limit)
    }

    /// Paginated, read-only query over escrows with
    /// `min_deadline <= escrow.deadline <= max_deadline` (bounds inclusive).
    ///
    /// Same bounded-scan cost model as [`Self::query_escrows_by_amount`].
    pub fn query_escrows_by_deadline(
        env: Env,
        min_deadline: u64,
        max_deadline: u64,
        offset: u32,
        limit: u32,
    ) -> Vec<EscrowWithId> {
        crate::query::query_by_deadline(&env, min_deadline, max_deadline, offset, limit)
    }

    pub fn issue_capability(
        env: Env,
        owner: Address,
        holder: Address,
        action: CapabilityAction,
        bounty_id: u64,
        amount_limit: i128,
        expiry: u64,
        max_uses: u32,
    ) -> Result<BytesN<32>, Error> {
        crate::capability::issue_capability(
            env,
            owner,
            holder,
            action,
            bounty_id,
            amount_limit,
            expiry,
            max_uses,
        )
    }

    pub fn revoke_capability(
        env: Env,
        owner: Address,
        capability_id: BytesN<32>,
    ) -> Result<(), Error> {
        crate::capability::revoke_capability(env, owner, capability_id)
    }

    pub fn get_capability(env: Env, capability_id: BytesN<32>) -> Result<Capability, Error> {
        crate::capability::get_capability(env, capability_id)
    }

    pub fn get_fee_config(env: Env) -> FeeConfig {
        crate::fee::get_fee_config(env)
    }

    pub fn set_token_fee_config(
        env: Env,
        token: Address,
        lock_fee_rate: i128,
        release_fee_rate: i128,
        lock_fixed_fee: i128,
        release_fixed_fee: i128,
        fee_recipient: Address,
        fee_enabled: bool,
    ) -> Result<(), Error> {
        crate::fee::set_token_fee_config(
            env,
            token,
            lock_fee_rate,
            release_fee_rate,
            lock_fixed_fee,
            release_fixed_fee,
            fee_recipient,
            fee_enabled,
        )
    }

    pub fn get_token_fee_config(env: Env, token: Address) -> Option<TokenFeeConfig> {
        crate::fee::get_token_fee_config(env, token)
    }

    pub fn update_multisig_config(
        env: Env,
        threshold_amount: i128,
        signers: Vec<Address>,
        required_signatures: u32,
    ) -> Result<(), Error> {
        crate::lock::update_multisig_config(env, threshold_amount, signers, required_signatures)
    }

    pub fn get_multisig_config(env: Env) -> MultisigConfig {
        crate::lock::get_multisig_config(env)
    }

    pub fn approve_large_release(
        env: Env,
        bounty_id: u64,
        contributor: Address,
        approver: Address,
    ) -> Result<(), Error> {
        crate::lock::approve_large_release(env, bounty_id, contributor, approver)
    }

    pub fn lock_funds(
        env: Env,
        depositor: Address,
        bounty_id: u64,
        amount: i128,
        deadline: u64,
    ) -> Result<(), Error> {
        crate::lock::lock_funds(env, depositor, bounty_id, amount, deadline)
    }

    pub fn archive_escrow(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::lock::archive_escrow(env, bounty_id)
    }

    pub fn get_archived_escrows(env: Env) -> Vec<u64> {
        crate::lock::get_archived_escrows(env)
    }

    pub fn dry_run_lock(
        env: Env,
        depositor: Address,
        bounty_id: u64,
        amount: i128,
        deadline: u64,
    ) -> SimulationResult {
        crate::lock::dry_run_lock(env, depositor, bounty_id, amount, deadline)
    }

    pub fn get_non_transferable_rewards(env: Env, bounty_id: u64) -> Result<bool, Error> {
        crate::lock::get_non_transferable_rewards(env, bounty_id)
    }

    pub fn lock_funds_anonymous(
        env: Env,
        depositor: Address,
        depositor_commitment: BytesN<32>,
        bounty_id: u64,
        amount: i128,
        deadline: u64,
    ) -> Result<(), Error> {
        crate::lock::lock_funds_anonymous(
            env,
            depositor,
            depositor_commitment,
            bounty_id,
            amount,
            deadline,
        )
    }

    pub fn publish(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::lock::publish(env, bounty_id)
    }

    pub fn release_funds(env: Env, bounty_id: u64, contributor: Address) -> Result<(), Error> {
        crate::release::release_funds(env, bounty_id, contributor)
    }

    pub fn set_router(env: Env, router: Address) -> Result<(), Error> {
        crate::release::set_router(env, router)
    }

    pub fn get_router(env: Env) -> Option<Address> {
        crate::release::get_router(env)
    }

    pub fn release_with_conversion(
        env: Env,
        bounty_id: u64,
        contributor: Address,
        dest_asset: Address,
        path: Vec<Address>,
        max_slippage_bps: u32,
    ) -> Result<(), Error> {
        crate::release::release_with_conversion(
            env,
            bounty_id,
            contributor,
            dest_asset,
            path,
            max_slippage_bps,
        )
    }

    pub fn dry_run_release(env: Env, bounty_id: u64, contributor: Address) -> SimulationResult {
        crate::release::dry_run_release(env, bounty_id, contributor)
    }

    pub fn release_with_capability(
        env: Env,
        bounty_id: u64,
        contributor: Address,
        payout_amount: i128,
        holder: Address,
        capability_id: BytesN<32>,
    ) -> Result<(), Error> {
        crate::release::release_with_capability(
            env,
            bounty_id,
            contributor,
            payout_amount,
            holder,
            capability_id,
        )
    }

    pub fn set_claim_window(env: Env, claim_window: u64) -> Result<(), Error> {
        crate::claims::set_claim_window(env, claim_window)
    }

    pub fn authorize_claim(
        env: Env,
        bounty_id: u64,
        recipient: Address,
        reason: DisputeReason,
    ) -> Result<(), Error> {
        crate::claims::authorize_claim(env, bounty_id, recipient, reason)
    }

    pub fn claim(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::claims::claim(env, bounty_id)
    }

    pub fn claim_with_capability(
        env: Env,
        bounty_id: u64,
        holder: Address,
        capability_id: BytesN<32>,
    ) -> Result<(), Error> {
        crate::claims::claim_with_capability(env, bounty_id, holder, capability_id)
    }

    pub fn cancel_pending_claim(
        env: Env,
        bounty_id: u64,
        _outcome: DisputeOutcome,
    ) -> Result<(), Error> {
        crate::claims::cancel_pending_claim(env, bounty_id, _outcome)
    }

    pub fn issue_claim_ticket(
        env: Env,
        issuer: Address,
        bounty_id: u64,
        beneficiary: Address,
        amount: i128,
        expires_at: u64,
    ) -> Result<u64, Error> {
        crate::claim_tickets::issue_claim_ticket(
            env,
            issuer,
            bounty_id,
            beneficiary,
            amount,
            expires_at,
        )
    }

    pub fn claim_with_ticket(env: Env, ticket_id: u64, claimer: Address) -> Result<(), Error> {
        crate::claim_tickets::claim_with_ticket(env, ticket_id, claimer)
    }

    pub fn revoke_claim_ticket(env: Env, caller: Address, ticket_id: u64) -> Result<(), Error> {
        crate::claim_tickets::revoke_claim_ticket(env, caller, ticket_id)
    }

    pub fn get_claim_ticket(env: Env, ticket_id: u64) -> Result<ClaimTicket, Error> {
        crate::claim_tickets::get_claim_ticket(env, ticket_id)
    }

    pub fn get_beneficiary_tickets(
        env: Env,
        beneficiary: Address,
        offset: u32,
        limit: u32,
    ) -> Vec<u64> {
        crate::claim_tickets::get_beneficiary_tickets(env, beneficiary, offset, limit)
    }

    pub fn get_ticket_reserved_amount(env: Env, bounty_id: u64) -> i128 {
        crate::claim_tickets::get_ticket_reserved_amount(env, bounty_id)
    }

    pub fn get_pending_claim(env: Env, bounty_id: u64) -> Result<ClaimRecord, Error> {
        crate::claims::get_pending_claim(env, bounty_id)
    }

    pub fn get_refund_eligibility(
        env: Env,
        bounty_id: u64,
    ) -> (bool, bool, i128, Option<RefundApproval>) {
        crate::refund::get_refund_eligibility(env, bounty_id)
    }

    pub fn get_refund_eligibility_view(env: Env, bounty_id: u64) -> RefundEligibilityView {
        crate::refund::get_refund_eligibility_view(env, bounty_id)
    }

    pub fn get_refund_schema_version(env: Env) -> u32 {
        crate::refund::get_refund_schema_version(env)
    }

    pub fn set_escrow_risk_flags(
        env: Env,
        bounty_id: u64,
        flags: u32,
    ) -> Result<EscrowMetadata, Error> {
        crate::risk_flags::set_escrow_risk_flags(env, bounty_id, flags)
    }

    pub fn clear_escrow_risk_flags(
        env: Env,
        bounty_id: u64,
        flags: u32,
    ) -> Result<EscrowMetadata, Error> {
        crate::risk_flags::clear_escrow_risk_flags(env, bounty_id, flags)
    }

    pub fn get_metadata(env: Env, bounty_id: u64) -> EscrowMetadata {
        crate::risk_flags::get_metadata(env, bounty_id)
    }

    /// Update a bounty's metadata (admin only), preserving risk flags and
    /// notification preferences. Repeating the same request succeeds and leaves
    /// the same metadata as one call, provided no intervening update occurs.
    /// Neither call transfers tokens nor emits events.
    pub fn update_metadata(
        env: Env,
        _admin: Address,
        bounty_id: u64,
        repo_id: u64,
        issue_id: u64,
        bounty_type: soroban_sdk::String,
        reference_hash: Option<soroban_sdk::Bytes>,
    ) -> Result<EscrowMetadata, Error> {
        crate::risk_flags::update_metadata(
            env,
            _admin,
            bounty_id,
            repo_id,
            issue_id,
            bounty_type,
            reference_hash,
        )
    }

    pub fn get_risk_flags_schema_version(env: Env) -> u32 {
        crate::risk_flags::get_risk_flags_schema_version(env)
    }

    pub fn approve_refund(
        env: Env,
        bounty_id: u64,
        amount: i128,
        recipient: Address,
        mode: RefundMode,
    ) -> Result<(), Error> {
        crate::refund::approve_refund(env, bounty_id, amount, recipient, mode)
    }

    pub fn partial_release(
        env: Env,
        bounty_id: u64,
        contributor: Address,
        payout_amount: i128,
    ) -> Result<(), Error> {
        crate::release::partial_release(env, bounty_id, contributor, payout_amount)
    }

    pub fn refund(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::refund::refund(env, bounty_id)
    }

    pub fn set_oracle(env: Env, oracle: Address, enabled: bool) -> Result<(), Error> {
        crate::refund::set_oracle(env, oracle, enabled)
    }

    pub fn get_oracle(env: Env) -> Option<Address> {
        crate::refund::get_oracle(env)
    }

    pub fn oracle_refund(env: Env, bounty_id: u64, oracle: Address) -> Result<(), Error> {
        crate::refund::oracle_refund(env, bounty_id, oracle)
    }

    pub fn auto_refund(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::refund::auto_refund(env, bounty_id)
    }

    pub fn dry_run_refund(env: Env, bounty_id: u64) -> SimulationResult {
        crate::refund::dry_run_refund(env, bounty_id)
    }

    pub fn renew_escrow(
        env: Env,
        bounty_id: u64,
        new_deadline: u64,
        additional_amount: i128,
    ) -> Result<(), Error> {
        crate::renewal::renew_escrow(env, bounty_id, new_deadline, additional_amount)
    }

    pub fn create_next_cycle(
        env: Env,
        previous_bounty_id: u64,
        new_bounty_id: u64,
        amount: i128,
        deadline: u64,
    ) -> Result<(), Error> {
        crate::renewal::create_next_cycle(env, previous_bounty_id, new_bounty_id, amount, deadline)
    }

    pub fn get_renewal_history(env: Env, bounty_id: u64) -> Result<Vec<RenewalRecord>, Error> {
        crate::renewal::get_renewal_history(env, bounty_id)
    }

    pub fn get_cycle_info(env: Env, bounty_id: u64) -> Result<CycleLink, Error> {
        crate::renewal::get_cycle_info(env, bounty_id)
    }

    pub fn set_anonymous_resolver(env: Env, resolver: Option<Address>) -> Result<(), Error> {
        crate::refund::set_anonymous_resolver(env, resolver)
    }

    pub fn refund_resolved(env: Env, bounty_id: u64, recipient: Address) -> Result<(), Error> {
        crate::refund::refund_resolved(env, bounty_id, recipient)
    }

    pub fn refund_with_capability(
        env: Env,
        bounty_id: u64,
        amount: i128,
        holder: Address,
        capability_id: BytesN<32>,
    ) -> Result<(), Error> {
        crate::refund::refund_with_capability(env, bounty_id, amount, holder, capability_id)
    }

    pub fn set_gas_budget(
        env: Env,
        lock: gas_budget::OperationBudget,
        release: gas_budget::OperationBudget,
        refund: gas_budget::OperationBudget,
        partial_release: gas_budget::OperationBudget,
        batch_lock: gas_budget::OperationBudget,
        batch_release: gas_budget::OperationBudget,
        enforce: bool,
    ) -> Result<(), Error> {
        crate::gas::set_gas_budget(
            env,
            lock,
            release,
            refund,
            partial_release,
            batch_lock,
            batch_release,
            enforce,
        )
    }

    pub fn get_gas_budget(env: Env) -> gas_budget::GasBudgetConfig {
        crate::gas::get_gas_budget(env)
    }

    pub fn get_gas_budget_advisory_status(env: Env) -> gas_budget::GasBudgetAdvisoryStatus {
        crate::gas::get_gas_budget_advisory_status(env)
    }

    pub fn batch_lock_funds(env: Env, items: Vec<LockFundsItem>) -> Result<u32, Error> {
        crate::lock::batch_lock_funds(env, items)
    }

    pub fn batch_lock(env: Env, items: Vec<LockFundsItem>) -> Result<u32, Error> {
        crate::lock::batch_lock(env, items)
    }

    /// Locks funds from parallel arrays.
    ///
    /// Retrying a successful call with the same bounty IDs is safe: the retry
    /// is rejected with [`Error::BountyExists`] before transferring tokens or
    /// emitting lock events.
    pub fn batch_lock_funds_soa(
        env: Env,
        bounty_ids: Vec<u64>,
        depositors: Vec<Address>,
        amounts: Vec<i128>,
        deadlines: Vec<u64>,
    ) -> Result<u32, Error> {
        crate::lock::batch_lock_funds_soa(env, bounty_ids, depositors, amounts, deadlines)
    }

    pub fn batch_release_funds(env: Env, items: Vec<ReleaseFundsItem>) -> Result<u32, Error> {
        crate::release::batch_release_funds(env, items)
    }

    pub fn batch_release_funds_soa(
        env: Env,
        bounty_ids: Vec<u64>,
        contributors: Vec<Address>,
    ) -> Result<u32, Error> {
        crate::release::batch_release_funds_soa(env, bounty_ids, contributors)
    }

    pub fn update_risk_flags(env: Env, bounty_id: u64, new_flags: u32) -> Result<(), Error> {
        crate::risk_flags::update_risk_flags(env, bounty_id, new_flags)
    }

    pub fn get_risk_flags(env: Env, bounty_id: u64) -> Result<u32, Error> {
        crate::risk_flags::get_risk_flags(env, bounty_id)
    }

    pub fn is_reentrancy_guard_locked(env: Env) -> bool {
        crate::pause_freeze::is_reentrancy_guard_locked(env)
    }

    pub fn set_high_value_config(env: Env, threshold: i128, duration: u64) -> Result<(), Error> {
        crate::release::set_high_value_config(env, threshold, duration)
    }

    pub fn get_high_value_config(env: Env) -> Option<HighValueConfig> {
        crate::release::get_high_value_config(env)
    }

    pub fn get_queued_release(env: Env, bounty_id: u64) -> Option<QueuedRelease> {
        crate::release::get_queued_release(env, bounty_id)
    }

    pub fn get_hv_config_schema_version(env: Env) -> u32 {
        crate::release::get_hv_config_schema_version(env)
    }

    pub fn execute_queued_release(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::release::execute_queued_release(env, bounty_id)
    }

    pub fn cancel_queued_release(env: Env, bounty_id: u64) -> Result<(), Error> {
        crate::release::cancel_queued_release(env, bounty_id)
    }

    /// Configure the generic admin-action delay. Admin-only and intentionally
    /// exempt from the timelock (bootstrap problem).
    pub fn configure_timelock(env: Env, delay: u64, is_enabled: bool) -> Result<(), Error> {
        crate::timelock::configure_timelock(env, delay, is_enabled)
    }

    /// View the configured delay and whether the queue is active.
    pub fn get_timelock_config(env: Env) -> TimelockConfig {
        crate::timelock::get_config(&env)
    }

    /// Propose a sensitive admin action, or execute it immediately when the
    /// timelock is disabled (legacy deployments).
    pub fn propose_admin_action(
        env: Env,
        action_type: ActionType,
        payload: ActionPayload,
    ) -> Result<u64, Error> {
        crate::timelock::propose_admin_action(env, action_type, payload)
    }

    /// Execute a queued action after its `execute_after` timestamp. Permissionless.
    pub fn execute_after_delay(env: Env, action_id: u64) -> Result<(), Error> {
        crate::timelock::execute_after_delay(env, action_id)
    }

    /// Cancel a queued action. Admin-only and idempotent for already-cancelled actions.
    pub fn cancel_admin_action(env: Env, action_id: u64) -> Result<(), Error> {
        crate::timelock::cancel_admin_action(env, action_id)
    }

    /// All actions still pending, ordered by proposal time.
    pub fn get_pending_actions(env: Env) -> Vec<PendingAction> {
        crate::timelock::get_pending_actions(&env)
    }

    /// Fetch a queued action by id, including executed and cancelled ones.
    pub fn get_action(env: Env, action_id: u64) -> Result<PendingAction, Error> {
        crate::timelock::get_action(&env, action_id)
    }
}

impl BountyEscrowContract {
    /// Internal storage writer shared by state-changing paths and test fixtures.
    pub(crate) fn write_escrow(env: &Env, bounty_id: u64, escrow: &Escrow) -> Result<(), Error> {
        // Keep the status secondary index in sync before the record is
        // overwritten; `sync_status` reads the previously stored status.
        crate::index::sync_status(env, bounty_id, escrow.status);
        env.storage()
            .persistent()
            .set(&DataKey::Escrow(bounty_id), escrow);
        Ok(())
    }
}

// Test-only shims moved out of #[contractimpl] to avoid macro expansion issues.
#[cfg(test)]
impl BountyEscrowContract {
    pub fn calculate_fee_pub(amount: i128, fee_rate: i128) -> i128 {
        crate::fee::calculate_fee(amount, fee_rate)
    }

    pub fn combined_fee_pub(amount: i128, rate_bps: i128, fixed: i128, fee_enabled: bool) -> i128 {
        crate::fee::combined_fee_amount(amount, rate_bps, fixed, fee_enabled)
    }
}

// Trait implementation glue — delegates to the corresponding #[contractimpl] entry points.
include!("traits_impl.rs");

#[cfg(test)]
mod test_state_verification;

#[cfg(test)]
mod test;
// Pre-existing broken test modules — excluded until their referenced types/methods are implemented:
// (test_analytics_monitoring and test_query_filters enabled by issue #1882 — see top of file)
#[cfg(test)]
mod test_auto_refund_permissions;
// #[cfg(test)] mod test_blacklist_and_whitelist;
#[cfg(test)]
mod test_bounty_escrow;
// #[cfg(test)] mod test_capability_tokens;
#[cfg(test)]
mod test_deprecation;
// #[cfg(test)] mod test_dispute_resolution;
// #[cfg(test)] mod test_expiration_and_dispute;
#[cfg(test)]
mod test_front_running_ordering;
// #[cfg(test)] mod test_granular_pause;
#[cfg(test)]
mod test_invariants;
#[cfg(test)]
mod test_multitoken_invariants;
#[cfg(test)]
mod test_lifecycle;
#[cfg(test)]
mod test_metadata;
#[cfg(test)]
mod test_query_filters;

// Boundary coverage for `update_metadata` numeric/time arguments.
//
// Pins zero, one, the maximum accepted value, and one past it so that
// arithmetic changes in the metadata path fail loudly instead of silently
// drifting. Every refusal must be a typed `Error`, never a panic.
#[cfg(test)]
mod update_metadata_boundary_tests {
    use super::*;
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        token, Address, Bytes, Env, String,
    };

    fn setup() -> (Env, BountyEscrowContractClient<'static>, Address, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let depositor = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(admin.clone())
            .address();
        let contract_id = env.register_contract(None, BountyEscrowContract);
        let client = BountyEscrowContractClient::new(&env, &contract_id);
        client.init(&admin, &token_id);
        token::StellarAssetClient::new(&env, &token_id).mint(&depositor, &1_000_000_i128);
        (env, client, admin, depositor)
    }

    fn seed_escrow(
        env: &Env,
        client: &BountyEscrowContractClient<'static>,
        depositor: &Address,
        bounty_id: u64,
    ) {
        let deadline = env.ledger().timestamp() + 1_000;
        client.lock_funds(depositor, &bounty_id, &1_i128, &deadline);
    }

    fn bounty_type(env: &Env) -> String {
        String::from_str(env, "bug_fix")
    }

    #[test]
    fn zero_repo_and_issue_ids_are_accepted() {
        let (env, client, admin, depositor) = setup();
        let bounty_id = 1_u64;
        seed_escrow(&env, &client, &depositor, bounty_id);
        let md = client.update_metadata(
            &admin,
            &bounty_id,
            &0_u64,
            &0_u64,
            &bounty_type(&env),
            &None,
        );
        assert_eq!(md.repo_id, 0);
        assert_eq!(md.issue_id, 0);
    }

    #[test]
    fn one_repo_and_issue_ids_are_accepted() {
        let (env, client, admin, depositor) = setup();
        let bounty_id = 2_u64;
        seed_escrow(&env, &client, &depositor, bounty_id);
        let md = client.update_metadata(
            &admin,
            &bounty_id,
            &1_u64,
            &1_u64,
            &bounty_type(&env),
            &None,
        );
        assert_eq!(md.repo_id, 1);
        assert_eq!(md.issue_id, 1);
    }

    #[test]
    fn max_u64_repo_and_issue_ids_are_accepted() {
        let (env, client, admin, depositor) = setup();
        let bounty_id = 3_u64;
        seed_escrow(&env, &client, &depositor, bounty_id);
        let md = client.update_metadata(
            &admin,
            &bounty_id,
            &u64::MAX,
            &u64::MAX,
            &bounty_type(&env),
            &None,
        );
        assert_eq!(md.repo_id, u64::MAX);
        assert_eq!(md.issue_id, u64::MAX);
    }

    #[test]
    fn max_u64_bounty_id_is_accepted_as_standalone_metadata() {
        let (env, client, admin, _depositor) = setup();
        // Even when no escrow exists at u64::MAX, update_metadata operates as
        // standalone metadata storage without arithmetic panics or crashes.
        let md =
            client.update_metadata(&admin, &u64::MAX, &0_u64, &0_u64, &bounty_type(&env), &None);
        assert_eq!(md.repo_id, 0);
        assert_eq!(md.issue_id, 0);
        assert_eq!(md.bounty_type, bounty_type(&env));
    }

    #[test]
    fn zero_bounty_id_is_accepted_as_standalone_metadata() {
        let (env, client, admin, _depositor) = setup();
        let md = client.update_metadata(&admin, &0_u64, &0_u64, &0_u64, &bounty_type(&env), &None);
        assert_eq!(md.repo_id, 0);
        assert_eq!(md.issue_id, 0);
        assert_eq!(md.bounty_type, bounty_type(&env));
    }

    #[test]
    fn reference_hash_boundaries_do_not_panic() {
        let (env, client, admin, depositor) = setup();
        let bounty_id = 4_u64;
        seed_escrow(&env, &client, &depositor, bounty_id);

        // Empty hash.
        let empty = Bytes::new(&env);
        let md = client.update_metadata(
            &admin,
            &bounty_id,
            &0_u64,
            &0_u64,
            &bounty_type(&env),
            &Some(empty.clone()),
        );
        assert_eq!(md.reference_hash, Some(empty));

        // Single-byte hash.
        let mut one = Bytes::new(&env);
        one.push_back(0x01);
        let md = client.update_metadata(
            &admin,
            &bounty_id,
            &0_u64,
            &0_u64,
            &bounty_type(&env),
            &Some(one.clone()),
        );
        assert_eq!(md.reference_hash, Some(one));
    }
}
// #[cfg(test)] mod test_metadata_tagging; // pre-existing breakage: depends on query/metadata/analytics API never implemented (see #1975 CI)
#[cfg(test)]
mod test_partial_payout_rounding;
// #[cfg(test)] mod test_participant_filter_mode;
// #[cfg(test)] mod test_pause;
#[cfg(test)]
mod escrow_status_transition_tests {
    use super::*;
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        token, Address, Env,
    };

    // Escrow Status Transition Matrix
    //
    // FROM        | TO          | EXPECTED RESULT
    // ------------|-------------|----------------
    // Locked      | Locked      | Err (invalid - BountyExists)
    // Locked      | Released    | Ok (allowed)
    // Locked      | Refunded    | Ok (allowed)
    // Released    | Locked      | Err (invalid - BountyExists)
    // Released    | Released    | Err (invalid - FundsNotLocked)
    // Released    | Refunded    | Err (invalid - FundsNotLocked)
    // Refunded    | Locked      | Err (invalid - BountyExists)
    // Refunded    | Released    | Err (invalid - FundsNotLocked)
    // Refunded    | Refunded    | Err (invalid - FundsNotLocked)

    /// Construct a fresh Escrow instance with the specified status.
    fn create_escrow_with_status(
        env: &Env,
        depositor: Address,
        amount: i128,
        status: EscrowStatus,
        deadline: u64,
    ) -> Escrow {
        Escrow {
            depositor,
            amount,
            remaining_amount: amount,
            status,
            deadline,
            refund_history: vec![env],
            archived: false,
            archived_at: None,
        }
    }

    /// Test setup holding environment, clients, and addresses
    #[allow(dead_code)]
    struct TestEnv {
        env: Env,
        contract_id: Address,
        client: BountyEscrowContractClient<'static>,
        token_admin: token::StellarAssetClient<'static>,
        admin: Address,
        depositor: Address,
        contributor: Address,
    }

    impl TestEnv {
        fn new() -> Self {
            let env = Env::default();
            env.mock_all_auths();

            let admin = Address::generate(&env);
            let depositor = Address::generate(&env);
            let contributor = Address::generate(&env);

            let token_id = env
                .register_stellar_asset_contract_v2(admin.clone())
                .address();
            let token_admin = token::StellarAssetClient::new(&env, &token_id);

            let contract_id = env.register_contract(None, BountyEscrowContract);
            let client = BountyEscrowContractClient::new(&env, &contract_id);

            client.init(&admin, &token_id);

            Self {
                env,
                contract_id,
                client,
                token_admin,
                admin,
                depositor,
                contributor,
            }
        }

        /// Setup escrow in specific status and bypass standard locking process
        fn setup_escrow_in_state(&self, status: EscrowStatus, bounty_id: u64, amount: i128) {
            let deadline = self.env.ledger().timestamp() + 1000;
            let escrow = create_escrow_with_status(
                &self.env,
                self.depositor.clone(),
                amount,
                status,
                deadline,
            );

            // Mint tokens directly to the contract to bypass lock_funds logic but guarantee token transfer succeeds for valid transitions
            self.token_admin.mint(&self.contract_id, &amount);

            // Write escrow directly to contract storage
            self.env.as_contract(&self.contract_id, || {
                // No public writer exists for this key; the fixture seeds storage
                // directly, matching how the contract reads it elsewhere.
                self.env
                    .storage()
                    .persistent()
                    .set(&DataKey::Escrow(bounty_id), &escrow);
            });
        }
    }

    #[derive(Clone, Debug)]
    enum TransitionAction {
        Lock,
        Release,
        Refund,
    }

    struct TransitionTestCase {
        label: &'static str,
        from: EscrowStatus,
        action: TransitionAction,
        expected_result: Result<(), Error>,
    }

    /// Table-driven test function executing all exhaustive transitions from the matrix
    #[test]
    fn test_all_status_transitions() {
        let cases = [
            TransitionTestCase {
                label: "Locked to Locked (Lock)",
                from: EscrowStatus::Locked,
                action: TransitionAction::Lock,
                expected_result: Err(Error::BountyExists),
            },
            TransitionTestCase {
                label: "Locked to Released (Release)",
                from: EscrowStatus::Locked,
                action: TransitionAction::Release,
                expected_result: Ok(()),
            },
            TransitionTestCase {
                label: "Locked to Refunded (Refund)",
                from: EscrowStatus::Locked,
                action: TransitionAction::Refund,
                expected_result: Ok(()),
            },
            TransitionTestCase {
                label: "Released to Locked (Lock)",
                from: EscrowStatus::Released,
                action: TransitionAction::Lock,
                expected_result: Err(Error::BountyExists),
            },
            TransitionTestCase {
                label: "Released to Released (Release)",
                from: EscrowStatus::Released,
                action: TransitionAction::Release,
                expected_result: Err(Error::FundsNotLocked),
            },
            TransitionTestCase {
                label: "Released to Refunded (Refund)",
                from: EscrowStatus::Released,
                action: TransitionAction::Refund,
                expected_result: Err(Error::FundsNotLocked),
            },
            TransitionTestCase {
                label: "Refunded to Locked (Lock)",
                from: EscrowStatus::Refunded,
                action: TransitionAction::Lock,
                expected_result: Err(Error::BountyExists),
            },
            TransitionTestCase {
                label: "Refunded to Released (Release)",
                from: EscrowStatus::Refunded,
                action: TransitionAction::Release,
                expected_result: Err(Error::FundsNotLocked),
            },
            TransitionTestCase {
                label: "Refunded to Refunded (Refund)",
                from: EscrowStatus::Refunded,
                action: TransitionAction::Refund,
                expected_result: Err(Error::FundsNotLocked),
            },
        ];

        for case in cases {
            let setup = TestEnv::new();
            let bounty_id = 99;
            let amount = 1000;

            setup.setup_escrow_in_state(case.from, bounty_id, amount);
            if let TransitionAction::Refund = case.action {
                setup
                    .env
                    .ledger()
                    .set_timestamp(setup.env.ledger().timestamp() + 2000);
            }

            match case.action {
                TransitionAction::Lock => {
                    let deadline = setup.env.ledger().timestamp() + 1000;
                    let result = setup.client.try_lock_funds(
                        &setup.depositor,
                        &bounty_id,
                        &amount,
                        &deadline,
                    );
                    assert!(
                        result.is_err(),
                        "Transition '{}' failed: expected Err but got Ok",
                        case.label
                    );
                    assert_eq!(
                        result.unwrap_err().unwrap(),
                        case.expected_result.unwrap_err(),
                        "Transition '{}' failed: mismatched error variant",
                        case.label
                    );
                }
                TransitionAction::Release => {
                    let result = setup
                        .client
                        .try_release_funds(&bounty_id, &setup.contributor);
                    match case.expected_result {
                        Ok(_) => {
                            assert!(
                                result.is_ok(),
                                "Transition '{}' failed: expected Ok but got {:?}",
                                case.label,
                                result
                            );
                        }
                        Err(expected_err) => {
                            assert!(
                                result.is_err(),
                                "Transition '{}' failed: expected Err but got Ok",
                                case.label
                            );
                            assert_eq!(
                                result.unwrap_err().unwrap(),
                                expected_err,
                                "Transition '{}' failed: mismatched error variant",
                                case.label
                            );
                        }
                    }
                }
                TransitionAction::Refund => {
                    let result = setup.client.try_refund(&bounty_id);
                    match case.expected_result {
                        Ok(_) => {
                            assert!(
                                result.is_ok(),
                                "Transition '{}' failed: expected Ok but got {:?}",
                                case.label,
                                result
                            );
                        }
                        Err(expected_err) => {
                            assert!(
                                result.is_err(),
                                "Transition '{}' failed: expected Err but got Ok",
                                case.label
                            );
                            assert_eq!(
                                result.unwrap_err().unwrap(),
                                expected_err,
                                "Transition '{}' failed: mismatched error variant",
                                case.label
                            );
                        }
                    }
                }
            }
        }
    }

    /// Verifies allowed transition from Locked to Released succeeds
    #[test]
    fn test_locked_to_released_succeeds() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Locked, bounty_id, amount);
        setup.client.release_funds(&bounty_id, &setup.contributor);
        let stored_escrow = setup.client.get_escrow_info(&bounty_id);
        assert_eq!(
            stored_escrow.status,
            EscrowStatus::Released,
            "Escrow status did not transition to Released"
        );
    }

    /// Verifies allowed transition from Locked to Refunded succeeds
    #[test]
    fn test_locked_to_refunded_succeeds() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Locked, bounty_id, amount);
        setup
            .env
            .ledger()
            .set_timestamp(setup.env.ledger().timestamp() + 2000);
        setup.client.refund(&bounty_id);
        let stored_escrow = setup.client.get_escrow_info(&bounty_id);
        assert_eq!(
            stored_escrow.status,
            EscrowStatus::Refunded,
            "Escrow status did not transition to Refunded"
        );
    }

    /// Verifies disallowed transition attempt from Released to Locked fails
    #[test]
    fn test_released_to_locked_fails() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Released, bounty_id, amount);
        let deadline = setup.env.ledger().timestamp() + 1000;
        let result = setup
            .client
            .try_lock_funds(&setup.depositor, &bounty_id, &amount, &deadline);
        assert!(
            result.is_err(),
            "Expected locking an already released bounty to fail"
        );
        assert_eq!(
            result.unwrap_err().unwrap(),
            Error::BountyExists,
            "Expected BountyExists when attempting to Lock Released escrow."
        );
        let stored = setup.client.get_escrow_info(&bounty_id);
        assert_eq!(
            stored.status,
            EscrowStatus::Released,
            "Escrow status mutated after failed transition"
        );
    }

    /// Verifies disallowed transition attempt from Refunded to Released fails
    #[test]
    fn test_refunded_to_released_fails() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Refunded, bounty_id, amount);
        let result = setup
            .client
            .try_release_funds(&bounty_id, &setup.contributor);
        assert!(
            result.is_err(),
            "Expected releasing a refunded bounty to fail"
        );
        assert_eq!(
            result.unwrap_err().unwrap(),
            Error::FundsNotLocked,
            "Expected FundsNotLocked error variant"
        );
        let stored = setup.client.get_escrow_info(&bounty_id);
        assert_eq!(
            stored.status,
            EscrowStatus::Refunded,
            "Escrow status mutated after failed transition"
        );
    }

    /// Verifies uninitialized transition falls through correctly
    #[test]
    fn test_transition_from_uninitialized_state() {
        let setup = TestEnv::new();
        let bounty_id = 999;
        let result = setup
            .client
            .try_release_funds(&bounty_id, &setup.contributor);
        assert!(
            result.is_err(),
            "Expected release_funds on nonexistent to fail"
        );
        assert_eq!(
            result.unwrap_err().unwrap(),
            Error::BountyNotFound,
            "Expected BountyNotFound error variant"
        );
    }

    /// Verifies idempotent transition fails properly
    #[test]
    fn test_idempotent_transition_attempt() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Locked, bounty_id, amount);
        setup.client.release_funds(&bounty_id, &setup.contributor);
        let result = setup
            .client
            .try_release_funds(&bounty_id, &setup.contributor);
        assert!(
            result.is_err(),
            "Expected idempotent transition attempt to fail"
        );
        assert_eq!(
            result.unwrap_err().unwrap(),
            Error::FundsNotLocked,
            "Expected FundsNotLocked on idempotent attempt"
        );
    }

    /// Explicitly check that status did not change on a failed transition
    #[test]
    fn test_status_field_unchanged_on_error() {
        let setup = TestEnv::new();
        let bounty_id = 1;
        let amount = 1000;
        setup.setup_escrow_in_state(EscrowStatus::Released, bounty_id, amount);
        setup
            .env
            .ledger()
            .set_timestamp(setup.env.ledger().timestamp() + 2000);
        let result = setup.client.try_refund(&bounty_id);
        assert!(result.is_err(), "Expected refund on Released state to fail");
        let stored = setup.client.get_escrow_info(&bounty_id);
        assert_eq!(
            stored.status,
            EscrowStatus::Released,
            "Escrow status should remain strictly unchanged"
        );
    }

    /* Incomplete recurring-lock prototype retained for follow-up implementation.
    // ========================================================================
    // RECURRING (SUBSCRIPTION) LOCK OPERATIONS
    // ========================================================================

    /// Create a recurring lock schedule that will lock `amount_per_period` tokens
    /// every `period` seconds, subject to the given end condition.
    ///
    /// The depositor must authorize this call. The first lock execution is **not**
    /// performed automatically — call [`execute_recurring_lock`] to trigger each
    /// period's lock.
    ///
    /// # Arguments
    /// * `depositor` — Address whose tokens will be drawn each period.
    /// * `bounty_id` — The bounty this recurring lock funds.
    /// * `amount_per_period` — Token amount to lock per period.
    /// * `period` — Duration between locks in seconds (must be >= 60).
    /// * `end_condition` — Cap / expiry / both.
    /// * `escrow_deadline` — Deadline applied to each individual lock.
    ///
    /// # Errors
    /// * `RecurringLockInvalidConfig` — Zero amount, zero period, period < 60s, or
    ///   end condition with zero cap.
    pub fn create_recurring_lock(
        env: Env,
        depositor: Address,
        bounty_id: u64,
        amount_per_period: i128,
        period: u64,
        end_condition: RecurringEndCondition,
        escrow_deadline: u64,
    ) -> Result<u64, Error> {
        reentrancy_guard::acquire(&env);

        // Contract must be initialized
        if !env.storage().instance().has(&DataKey::Admin) {
            reentrancy_guard::release(&env);
            return Err(Error::NotInitialized);
        }

        // Operational state checks
        if Self::check_paused(&env, symbol_short!("lock")) {
            reentrancy_guard::release(&env);
            return Err(Error::FundsPaused);
        }
        if Self::get_deprecation_state(&env).deprecated {
            reentrancy_guard::release(&env);
            return Err(Error::ContractDeprecated);
        }

        // Participant filter
        Self::check_participant_filter(&env, depositor.clone())?;

        // Authorization
        depositor.require_auth();

        // Validate config
        if amount_per_period <= 0 || period < 60 {
            reentrancy_guard::release(&env);
            return Err(Error::RecurringLockInvalidConfig);
        }

        // Validate end condition
        match &end_condition {
            RecurringEndCondition::MaxTotal(cap) => {
                if *cap <= 0 {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockInvalidConfig);
                }
            }
            RecurringEndCondition::EndTime(t) => {
                if *t <= env.ledger().timestamp() {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockInvalidConfig);
                }
            }
            RecurringEndCondition::Both(cap, t) => {
                if *cap <= 0 || *t <= env.ledger().timestamp() {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockInvalidConfig);
                }
            }
        }

        // Allocate recurring_id
        let recurring_id: u64 = env
            .storage()
            .persistent()
            .get(&DataKey::RecurringLockCounter)
            .unwrap_or(0_u64)
            + 1;
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockCounter, &recurring_id);

        let now = env.ledger().timestamp();

        let config = RecurringLockConfig {
            recurring_id,
            bounty_id,
            depositor: depositor.clone(),
            amount_per_period,
            period,
            end_condition,
            escrow_deadline,
        };

        let state = RecurringLockState {
            last_lock_time: 0,
            cumulative_locked: 0,
            execution_count: 0,
            cancelled: false,
            created_at: now,
        };

        // Store config and state
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockConfig(recurring_id), &config);
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockState(recurring_id), &state);

        // Update indexes
        let mut index: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::RecurringLockIndex)
            .unwrap_or(Vec::new(&env));
        index.push_back(recurring_id);
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockIndex, &index);

        let mut dep_index: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::DepositorRecurringIndex(depositor.clone()))
            .unwrap_or(Vec::new(&env));
        dep_index.push_back(recurring_id);
        env.storage().persistent().set(
            &DataKey::DepositorRecurringIndex(depositor.clone()),
            &dep_index,
        );

        emit_recurring_lock_created(
            &env,
            RecurringLockCreated {
                version: EVENT_VERSION_V2,
                recurring_id,
                bounty_id,
                depositor,
                amount_per_period,
                period,
                timestamp: now,
            },
        );

        reentrancy_guard::release(&env);
        Ok(recurring_id)
    }

    /// Execute the next period's lock for a recurring lock schedule.
    ///
    /// This is permissionless — anyone can call it once the period has elapsed.
    /// The depositor's tokens are transferred and a new escrow is created for
    /// the bounty with a unique sub-ID (`bounty_id * 1_000_000 + execution_count`).
    ///
    /// # Arguments
    /// * `recurring_id` — The recurring lock schedule to execute.
    ///
    /// # Errors
    /// * `RecurringLockNotFound` — No schedule with this ID.
    /// * `RecurringLockAlreadyCancelled` — Schedule was cancelled.
    /// * `RecurringLockPeriodNotElapsed` — Not enough time since last execution.
    /// * `RecurringLockCapExceeded` — Would exceed the total cap.
    /// * `RecurringLockExpired` — Past the end time.
    pub fn execute_recurring_lock(env: Env, recurring_id: u64) -> Result<(), Error> {
        reentrancy_guard::acquire(&env);

        // Contract must be initialized
        if !env.storage().instance().has(&DataKey::Admin) {
            reentrancy_guard::release(&env);
            return Err(Error::NotInitialized);
        }

        // Operational state checks
        if Self::check_paused(&env, symbol_short!("lock")) {
            reentrancy_guard::release(&env);
            return Err(Error::FundsPaused);
        }
        if Self::get_deprecation_state(&env).deprecated {
            reentrancy_guard::release(&env);
            return Err(Error::ContractDeprecated);
        }

        // Load config and state
        let config = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
            .ok_or_else(|| {
                reentrancy_guard::release(&env);
                Error::RecurringLockNotFound
            })?;

        let mut state = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
            .ok_or_else(|| {
                reentrancy_guard::release(&env);
                Error::RecurringLockNotFound
            })?;

        // Check not cancelled
        if state.cancelled {
            reentrancy_guard::release(&env);
            return Err(Error::RecurringLockAlreadyCancelled);
        }

        let now = env.ledger().timestamp();

        // Check period elapsed (first execution uses created_at as base)
        let base_time = if state.last_lock_time == 0 {
            state.created_at
        } else {
            state.last_lock_time
        };
        if now < base_time + config.period {
            reentrancy_guard::release(&env);
            return Err(Error::RecurringLockPeriodNotElapsed);
        }

        // Check end condition
        let amount = config.amount_per_period;
        match &config.end_condition {
            RecurringEndCondition::MaxTotal(cap) => {
                if state.cumulative_locked + amount > *cap {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockCapExceeded);
                }
            }
            RecurringEndCondition::EndTime(end_time) => {
                if now > *end_time {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockExpired);
                }
            }
            RecurringEndCondition::Both(cap, end_time) => {
                if state.cumulative_locked + amount > *cap {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockCapExceeded);
                }
                if now > *end_time {
                    reentrancy_guard::release(&env);
                    return Err(Error::RecurringLockExpired);
                }
            }
        }

        // Generate a unique bounty sub-ID for this execution.
        // Uses bounty_id * 1_000_000 + execution_count to avoid collisions.
        let sub_bounty_id = config
            .bounty_id
            .checked_mul(1_000_000)
            .and_then(|base| base.checked_add(state.execution_count as u64 + 1))
            .unwrap_or_else(|| {
                panic!("recurring lock sub-bounty ID overflow");
            });

        // Ensure sub-bounty doesn't already exist
        if env
            .storage()
            .persistent()
            .has(&DataKey::Escrow(sub_bounty_id))
        {
            reentrancy_guard::release(&env);
            return Err(Error::BountyExists);
        }

        let token_addr: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        let client = token::Client::new(&env, &token_addr);

        // Transfer from depositor to contract
        client.transfer(&config.depositor, &env.current_contract_address(), &amount);

        // Resolve fee config and deduct fees
        let (
            lock_fee_rate,
            _release_fee_rate,
            lock_fixed_fee,
            _release_fixed,
            _fee_recipient,
            fee_enabled,
        ) = Self::resolve_fee_config(&env);
        let fee_amount =
            Self::combined_fee_amount(amount, lock_fee_rate, lock_fixed_fee, fee_enabled);
        let net_amount = amount.checked_sub(fee_amount).unwrap_or(amount);
        if net_amount <= 0 {
            reentrancy_guard::release(&env);
            return Err(Error::InvalidAmount);
        }

        // Route fee
        if fee_amount > 0 {
            let fee_config = Self::get_fee_config_internal(&env);
            Self::route_fee_for_bounty(
                &env,
                &client,
                &fee_config,
                sub_bounty_id,
                fee_amount,
                lock_fee_rate,
                amount,
                events::FeeOperationType::Lock,
            )?;
        }

        // Create the escrow record
        let escrow = Escrow {
            depositor: config.depositor.clone(),
            amount: net_amount,
            status: EscrowStatus::Draft,
            deadline: config.escrow_deadline,
            refund_history: vec![&env],
            remaining_amount: net_amount,
            archived: false,
            archived_at: None,
            schema_version: ESCROW_SCHEMA_VERSION,
        };
        invariants::assert_escrow(&env, &escrow);

        Self::write_escrow(&env, sub_bounty_id, &escrow)?;
        Self::renew_escrow_record(&env, sub_bounty_id, false);

        // Update escrow indexes
        let mut index: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowIndex)
            .unwrap_or(Vec::new(&env));
        index.push_back(sub_bounty_id);
        env.storage()
            .persistent()
            .set(&DataKey::EscrowIndex, &index);
        Self::renew_escrow_index(&env, false);

        let mut dep_index: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::DepositorIndex(config.depositor.clone()))
            .unwrap_or(Vec::new(&env));
        dep_index.push_back(sub_bounty_id);
        env.storage().persistent().set(
            &DataKey::DepositorIndex(config.depositor.clone()),
            &dep_index,
        );
        Self::renew_depositor_index(&env, &config.depositor, false);

        // Update recurring lock state
        state.last_lock_time = now;
        state.cumulative_locked += net_amount;
        state.execution_count += 1;
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockState(recurring_id), &state);

        // Emit escrow lock event
        emit_funds_locked(
            &env,
            FundsLocked {
                version: EVENT_VERSION_V2,
                bounty_id: sub_bounty_id,
                amount,
                depositor: config.depositor.clone(),
                deadline: config.escrow_deadline,
            },
        );

        // Emit recurring execution event
        emit_recurring_lock_executed(
            &env,
            RecurringLockExecuted {
                version: EVENT_VERSION_V2,
                recurring_id,
                bounty_id: sub_bounty_id,
                amount_locked: net_amount,
                cumulative_locked: state.cumulative_locked,
                execution_count: state.execution_count,
                timestamp: now,
            },
        );

        multitoken_invariants::assert_after_lock(&env);

        audit_trail::log_action(
            &env,
            symbol_short!("rl_exec"),
            config.depositor,
            sub_bounty_id,
        );

        reentrancy_guard::release(&env);
        Ok(())
    }

    /// Cancel a recurring lock schedule. Only the depositor can cancel.
    ///
    /// Cancellation prevents future executions but does not affect already-locked
    /// escrows.
    pub fn cancel_recurring_lock(env: Env, recurring_id: u64) -> Result<(), Error> {
        reentrancy_guard::acquire(&env);

        let config = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
            .ok_or(Error::RecurringLockNotFound)?;

        let mut state = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
            .ok_or(Error::RecurringLockNotFound)?;

        if state.cancelled {
            reentrancy_guard::release(&env);
            return Err(Error::RecurringLockAlreadyCancelled);
        }

        // Only the depositor can cancel their own recurring lock
        config.depositor.require_auth();

        state.cancelled = true;
        env.storage()
            .persistent()
            .set(&DataKey::RecurringLockState(recurring_id), &state);

        let now = env.ledger().timestamp();
        emit_recurring_lock_cancelled(
            &env,
            RecurringLockCancelled {
                version: EVENT_VERSION_V2,
                recurring_id,
                cancelled_by: config.depositor,
                cumulative_locked: state.cumulative_locked,
                execution_count: state.execution_count,
                timestamp: now,
            },
        );

        reentrancy_guard::release(&env);
        Ok(())
    }

    /// View a recurring lock's configuration and current state.
    pub fn get_recurring_lock(
        env: Env,
        recurring_id: u64,
    ) -> Result<(RecurringLockConfig, RecurringLockState), Error> {
        let config = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
            .ok_or(Error::RecurringLockNotFound)?;
        let state = env
            .storage()
            .persistent()
            .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
            .ok_or(Error::RecurringLockNotFound)?;
        Ok((config, state))
    }

    /// List all recurring lock IDs for a given depositor.
    pub fn get_depositor_recurring_locks(env: Env, depositor: Address) -> Vec<u64> {
        env.storage()
            .persistent()
            .get(&DataKey::DepositorRecurringIndex(depositor))
            .unwrap_or(Vec::new(&env))
    }
    */
}

// Recurring lock operations below are commented out pending type/event stub definitions.
//
//     // ========================================================================
//     // RECURRING (SUBSCRIPTION) LOCK OPERATIONS
//     // ========================================================================
//
//     /// Create a recurring lock schedule that will lock `amount_per_period` tokens
//     /// every `period` seconds, subject to the given end condition.
//     ///
//     /// The depositor must authorize this call. The first lock execution is **not**
//     /// performed automatically — call [`execute_recurring_lock`] to trigger each
//     /// period's lock.
//     ///
//     /// # Arguments
//     /// * `depositor` — Address whose tokens will be drawn each period.
//     /// * `bounty_id` — The bounty this recurring lock funds.
//     /// * `amount_per_period` — Token amount to lock per period.
//     /// * `period` — Duration between locks in seconds (must be >= 60).
//     /// * `end_condition` — Cap / expiry / both.
//     /// * `escrow_deadline` — Deadline applied to each individual lock.
//     ///
//     /// # Errors
//     /// * `RecurringLockInvalidConfig` — Zero amount, zero period, period < 60s, or
//     ///   end condition with zero cap.
//     pub fn create_recurring_lock(
//         env: Env,
//         depositor: Address,
//         bounty_id: u64,
//         amount_per_period: i128,
//         period: u64,
//         end_condition: RecurringEndCondition,
//         escrow_deadline: u64,
//     ) -> Result<u64, Error> {
//         reentrancy_guard::acquire(&env);
//
//         // Contract must be initialized
//         if !env.storage().instance().has(&DataKey::Admin) {
//             reentrancy_guard::release(&env);
//             return Err(Error::NotInitialized);
//         }
//
//         // Operational state checks
//         if Self::check_paused(&env, symbol_short!("lock")) {
//             reentrancy_guard::release(&env);
//             return Err(Error::FundsPaused);
//         }
//         if Self::get_deprecation_state(&env).deprecated {
//             reentrancy_guard::release(&env);
//             return Err(Error::ContractDeprecated);
//         }
//
//         // Participant filter
//         Self::check_participant_filter(&env, depositor.clone())?;
//
//         // Authorization
//         depositor.require_auth();
//
//         // Validate config
//         if amount_per_period <= 0 || period < 60 {
//             reentrancy_guard::release(&env);
//             return Err(Error::RecurringLockInvalidConfig);
//         }
//
//         // Validate end condition
//         match &end_condition {
//             RecurringEndCondition::MaxTotal(cap) => {
//                 if *cap <= 0 {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockInvalidConfig);
//                 }
//             }
//             RecurringEndCondition::EndTime(t) => {
//                 if *t <= env.ledger().timestamp() {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockInvalidConfig);
//                 }
//             }
//             RecurringEndCondition::Both(cap, t) => {
//                 if *cap <= 0 || *t <= env.ledger().timestamp() {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockInvalidConfig);
//                 }
//             }
//         }
//
//         // Allocate recurring_id
//         let recurring_id: u64 = env
//             .storage()
//             .persistent()
//             .get(&DataKey::RecurringLockCounter)
//             .unwrap_or(0_u64)
//             + 1;
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockCounter, &recurring_id);
//
//         let now = env.ledger().timestamp();
//
//         let config = RecurringLockConfig {
//             recurring_id,
//             bounty_id,
//             depositor: depositor.clone(),
//             amount_per_period,
//             period,
//             end_condition,
//             escrow_deadline,
//         };
//
//         let state = RecurringLockState {
//             last_lock_time: 0,
//             cumulative_locked: 0,
//             execution_count: 0,
//             cancelled: false,
//             created_at: now,
//         };
//
//         // Store config and state
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockConfig(recurring_id), &config);
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockState(recurring_id), &state);
//
//         // Update indexes
//         let mut index: Vec<u64> = env
//             .storage()
//             .persistent()
//             .get(&DataKey::RecurringLockIndex)
//             .unwrap_or(Vec::new(&env));
//         index.push_back(recurring_id);
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockIndex, &index);
//
//         let mut dep_index: Vec<u64> = env
//             .storage()
//             .persistent()
//             .get(&DataKey::DepositorRecurringIndex(depositor.clone()))
//             .unwrap_or(Vec::new(&env));
//         dep_index.push_back(recurring_id);
//         env.storage().persistent().set(
//             &DataKey::DepositorRecurringIndex(depositor.clone()),
//             &dep_index,
//         );
//
//         emit_recurring_lock_created(
//             &env,
//             RecurringLockCreated {
//                 version: EVENT_VERSION_V2,
//                 recurring_id,
//                 bounty_id,
//                 depositor,
//                 amount_per_period,
//                 period,
//                 timestamp: now,
//             },
//         );
//
//         reentrancy_guard::release(&env);
//         Ok(recurring_id)
//     }
//
//     /// Execute the next period's lock for a recurring lock schedule.
//     ///
//     /// This is permissionless — anyone can call it once the period has elapsed.
//     /// The depositor's tokens are transferred and a new escrow is created for
//     /// the bounty with a unique sub-ID (`bounty_id * 1_000_000 + execution_count`).
//     ///
//     /// # Arguments
//     /// * `recurring_id` — The recurring lock schedule to execute.
//     ///
//     /// # Errors
//     /// * `RecurringLockNotFound` — No schedule with this ID.
//     /// * `RecurringLockAlreadyCancelled` — Schedule was cancelled.
//     /// * `RecurringLockPeriodNotElapsed` — Not enough time since last execution.
//     /// * `RecurringLockCapExceeded` — Would exceed the total cap.
//     /// * `RecurringLockExpired` — Past the end time.
//     pub fn execute_recurring_lock(env: Env, recurring_id: u64) -> Result<(), Error> {
//         reentrancy_guard::acquire(&env);
//
//         // Contract must be initialized
//         if !env.storage().instance().has(&DataKey::Admin) {
//             reentrancy_guard::release(&env);
//             return Err(Error::NotInitialized);
//         }
//
//         // Operational state checks
//         if Self::check_paused(&env, symbol_short!("lock")) {
//             reentrancy_guard::release(&env);
//             return Err(Error::FundsPaused);
//         }
//         if Self::get_deprecation_state(&env).deprecated {
//             reentrancy_guard::release(&env);
//             return Err(Error::ContractDeprecated);
//         }
//
//         // Load config and state
//         let config = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
//             .ok_or_else(|| {
//                 reentrancy_guard::release(&env);
//                 Error::RecurringLockNotFound
//             })?;
//
//         let mut state = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
//             .ok_or_else(|| {
//                 reentrancy_guard::release(&env);
//                 Error::RecurringLockNotFound
//             })?;
//
//         // Check not cancelled
//         if state.cancelled {
//             reentrancy_guard::release(&env);
//             return Err(Error::RecurringLockAlreadyCancelled);
//         }
//
//         let now = env.ledger().timestamp();
//
//         // Check period elapsed (first execution uses created_at as base)
//         let base_time = if state.last_lock_time == 0 {
//             state.created_at
//         } else {
//             state.last_lock_time
//         };
//         if now < base_time + config.period {
//             reentrancy_guard::release(&env);
//             return Err(Error::RecurringLockPeriodNotElapsed);
//         }
//
//         // Check end condition
//         let amount = config.amount_per_period;
//         match &config.end_condition {
//             RecurringEndCondition::MaxTotal(cap) => {
//                 if state.cumulative_locked + amount > *cap {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockCapExceeded);
//                 }
//             }
//             RecurringEndCondition::EndTime(end_time) => {
//                 if now > *end_time {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockExpired);
//                 }
//             }
//             RecurringEndCondition::Both(cap, end_time) => {
//                 if state.cumulative_locked + amount > *cap {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockCapExceeded);
//                 }
//                 if now > *end_time {
//                     reentrancy_guard::release(&env);
//                     return Err(Error::RecurringLockExpired);
//                 }
//             }
//         }
//
//         // Generate a unique bounty sub-ID for this execution.
//         // Uses bounty_id * 1_000_000 + execution_count to avoid collisions.
//         let sub_bounty_id = config
//             .bounty_id
//             .checked_mul(1_000_000)
//             .and_then(|base| base.checked_add(state.execution_count as u64 + 1))
//             .unwrap_or_else(|| {
//                 panic!("recurring lock sub-bounty ID overflow");
//             });
//
//         // Ensure sub-bounty doesn't already exist
//         if env
//             .storage()
//             .persistent()
//             .has(&DataKey::Escrow(sub_bounty_id))
//         {
//             reentrancy_guard::release(&env);
//             return Err(Error::BountyExists);
//         }
//
//         let token_addr: Address = env.storage().instance().get(&DataKey::Token).unwrap();
//         let client = token::Client::new(&env, &token_addr);
//
//         // Transfer from depositor to contract
//         client.transfer(&config.depositor, &env.current_contract_address(), &amount);
//
//         // Resolve fee config and deduct fees
//         let (
//             lock_fee_rate,
//             _release_fee_rate,
//             lock_fixed_fee,
//             _release_fixed,
//             _fee_recipient,
//             fee_enabled,
//         ) = Self::resolve_fee_config(&env);
//         let fee_amount =
//             Self::combined_fee_amount(amount, lock_fee_rate, lock_fixed_fee, fee_enabled);
//         let net_amount = amount.checked_sub(fee_amount).unwrap_or(amount);
//         if net_amount <= 0 {
//             reentrancy_guard::release(&env);
//             return Err(Error::InvalidAmount);
//         }
//
//         // Route fee
//         if fee_amount > 0 {
//             let fee_config = Self::get_fee_config_internal(&env);
//             Self::route_fee(
//                 &env,
//                 &client,
//                 &fee_config,
//                 sub_bounty_id,
//                 fee_amount,
//                 lock_fee_rate,
//                 events::FeeOperationType::Lock,
//             )?;
//         }
//
//         // Create the escrow record
//         let escrow = Escrow {
//             depositor: config.depositor.clone(),
//             amount: net_amount,
//             status: EscrowStatus::Draft,
//             deadline: config.escrow_deadline,
//             refund_history: vec![&env],
//             remaining_amount: net_amount,
//             archived: false,
//             archived_at: None,
//             schema_version: ESCROW_SCHEMA_VERSION,
//         };
//         invariants::assert_escrow(&env, &escrow);
//
//         env.storage()
//             .persistent()
//             .set(&DataKey::Escrow(sub_bounty_id), &escrow);
//
//         // Update escrow indexes
//         let mut index: Vec<u64> = env
//             .storage()
//             .persistent()
//             .get(&DataKey::EscrowIndex)
//             .unwrap_or(Vec::new(&env));
//         index.push_back(sub_bounty_id);
//         env.storage()
//             .persistent()
//             .set(&DataKey::EscrowIndex, &index);
//
//         let mut dep_index: Vec<u64> = env
//             .storage()
//             .persistent()
//             .get(&DataKey::DepositorIndex(config.depositor.clone()))
//             .unwrap_or(Vec::new(&env));
//         dep_index.push_back(sub_bounty_id);
//         env.storage().persistent().set(
//             &DataKey::DepositorIndex(config.depositor.clone()),
//             &dep_index,
//         );
//
//         // Update recurring lock state
//         state.last_lock_time = now;
//         state.cumulative_locked += net_amount;
//         state.execution_count += 1;
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockState(recurring_id), &state);
//
//         // Emit escrow lock event
//         emit_funds_locked(
//             &env,
//             FundsLocked {
//                 version: EVENT_VERSION_V2,
//                 bounty_id: sub_bounty_id,
//                 amount,
//                 depositor: config.depositor.clone(),
//                 deadline: config.escrow_deadline,
//             },
//         );
//
//         // Emit recurring execution event
//         emit_recurring_lock_executed(
//             &env,
//             RecurringLockExecuted {
//                 version: EVENT_VERSION_V2,
//                 recurring_id,
//                 bounty_id: sub_bounty_id,
//                 amount_locked: net_amount,
//                 cumulative_locked: state.cumulative_locked,
//                 execution_count: state.execution_count,
//                 timestamp: now,
//             },
//         );
//
//         multitoken_invariants::assert_after_lock(&env);
//
//         audit_trail::log_action(
//             &env,
//             symbol_short!("rl_exec"),
//             config.depositor,
//             sub_bounty_id,
//         );
//
//         reentrancy_guard::release(&env);
//         Ok(())
//     }
//
//     /// Cancel a recurring lock schedule. Only the depositor can cancel.
//     ///
//     /// Cancellation prevents future executions but does not affect already-locked
//     /// escrows.
//     pub fn cancel_recurring_lock(env: Env, recurring_id: u64) -> Result<(), Error> {
//         reentrancy_guard::acquire(&env);
//
//         let config = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
//             .ok_or_else(|| {
//                 reentrancy_guard::release(&env);
//                 Error::RecurringLockNotFound
//             })?;
//
//         let mut state = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
//             .ok_or_else(|| {
//                 reentrancy_guard::release(&env);
//                 Error::RecurringLockNotFound
//             })?;
//
//         if state.cancelled {
//             reentrancy_guard::release(&env);
//             return Err(Error::RecurringLockAlreadyCancelled);
//         }
//
//         // Only the depositor can cancel their own recurring lock
//         config.depositor.require_auth();
//
//         state.cancelled = true;
//         env.storage()
//             .persistent()
//             .set(&DataKey::RecurringLockState(recurring_id), &state);
//
//         let now = env.ledger().timestamp();
//         emit_recurring_lock_cancelled(
//             &env,
//             RecurringLockCancelled {
//                 version: EVENT_VERSION_V2,
//                 recurring_id,
//                 cancelled_by: config.depositor,
//                 cumulative_locked: state.cumulative_locked,
//                 execution_count: state.execution_count,
//                 timestamp: now,
//             },
//         );
//
//         reentrancy_guard::release(&env);
//         Ok(())
//     }
//
//     /// View a recurring lock's configuration and current state.
//     pub fn get_recurring_lock(
//         env: Env,
//         recurring_id: u64,
//     ) -> Result<(RecurringLockConfig, RecurringLockState), Error> {
//         let config = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockConfig>(&DataKey::RecurringLockConfig(recurring_id))
//             .ok_or(Error::RecurringLockNotFound)?;
//         let state = env
//             .storage()
//             .persistent()
//             .get::<DataKey, RecurringLockState>(&DataKey::RecurringLockState(recurring_id))
//             .ok_or(Error::RecurringLockNotFound)?;
//         Ok((config, state))
//     }
//
//     /// List all recurring lock IDs for a given depositor.
//     pub fn get_depositor_recurring_locks(env: Env, depositor: Address) -> Vec<u64> {
//         env.storage()
//             .persistent()
//             .get(&DataKey::DepositorRecurringIndex(depositor))
//             .unwrap_or(Vec::new(&env))
//     }
// }

// Pre-existing broken test modules excluded until their referenced types/methods are implemented:
// #[cfg(test)] mod test_batch_failure_mode;
// #[cfg(test)] mod test_batch_failure_modes;
#[cfg(test)]
mod test_admin_invalid_identifiers;
#[cfg(test)]
mod test_batch_failure_semantics;
#[cfg(test)]
mod test_batch_lock_funds_soa_boundary;
#[cfg(test)]
mod test_batch_lock_funds_soa_lifecycle;
#[cfg(test)]
mod test_deadline_variants;
#[cfg(test)]
mod test_dry_run_simulation;
#[cfg(test)]
mod test_e2e_upgrade_with_pause;
#[cfg(test)]
mod test_refund_boundaries;
// #[cfg(test)] mod test_escrow_expiry;
// #[cfg(test)] mod test_max_counts;
// Query-filter suite – enabled by issue #1882 (all referenced functions now
// implemented: query_escrows_by_status, query_escrows_by_depositor,
// get_escrow_ids_by_status, query_escrows_by_amount, query_escrows_by_deadline).
// #[cfg(test)] mod test_query_filters; // pre-existing breakage: depends on query/metadata/analytics API never implemented (see #1975 CI)
// #[cfg(test)] mod test_receipts;
// test_recurring_locks references unimplemented RecurringLock feature types
// #[cfg(test)] mod test_recurring_locks;
// #[cfg(test)] mod test_sandbox;
#[cfg(test)]
mod test_capability_tokens;
#[cfg(test)]
mod test_serialization_compatibility;
#[cfg(test)]
mod test_status_transitions;
#[cfg(test)]
mod test_upgrade_scenarios;

/// Privacy-leak regression tests for anonymous-lock query paths (issue #1466).
#[cfg(test)]
mod test_anonymization;

#[cfg(test)]
#[path = "tests/conversion_tests.rs"]
mod test_conversion;

#[cfg(test)]
mod test_gas_ci_thresholds;

#[cfg(test)]
mod test_gas;

#[cfg(test)]
mod test_gas_budget;

// TODO(drips-wave): re-enable — test_batch_lock_funds_soa_auth.rs is declared but was never committed

#[cfg(test)]
mod test_update_metadata_lifecycle;

#[cfg(test)]
mod test_refund_auth;

#[cfg(test)]
mod test_conditional_refund;

// #[cfg(test)] mod test_update_metadata_boundaries; // pre-existing breakage (#2031): invalid assertions and missing escrow check

#[contractclient(name = "RouterClient")]
pub trait Router {
    fn swap_exact_tokens_for_tokens(
        env: Env,
        amount_in: i128,
        amount_out_min: i128,
        path: Vec<Address>,
        to: Address,
        deadline: u64,
    ) -> Vec<i128>;

    fn get_amounts_out(env: Env, amount_in: i128, path: Vec<Address>) -> Vec<i128>;
}
