//! Slash402 — bonded optimistic x402 escrow with Reflector SEP-40 oracle slashing.
//!
//! Providers post a token bond tied to an Ed25519 signing key. Buyers open
//! escrow jobs backed by a provider-signed quote (`"S402Q" || ...`), locking
//! `slash_amount` of the provider's bond while holding `price` in escrow.
//!
//! Settlement is optimistic:
//! - On delivery, the provider commits a signed receipt (`"S402R" || ...`),
//!   starting a challenge window (`ChallengeWindowSec`).
//! - After `challenge_until`, anyone can settle: the bond unlocks and the
//!   provider receives `price`.
//! - If the provider fails to deliver past `deadline`, anyone can call
//!   `claim_timeout` to refund the buyer and slash the provider's bond to
//!   the buyer.
//! - During `Open` or the challenge window, anyone can submit a provider-signed
//!   receipt to `dispute_receipt` (HTTP status >= 400 or `delivered_at > deadline`)
//!   or `dispute_oracle` (deviation vs. fresh Reflector SEP-40 `lastprice` > `max_dev_bps`)
//!   to refund the buyer and slash the bond to the buyer.

#![no_std]

pub mod reflector;

use reflector::{Asset as ReflectorAsset, ReflectorClient};
use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, token, Address, Bytes,
    BytesN, Env, Symbol,
};

const QUOTE_DOMAIN: &[u8; 5] = b"S402Q";
const RECEIPT_DOMAIN: &[u8; 5] = b"S402R";
const BPS_DENOMINATOR: u128 = 10_000;

/// TTL parameters (in ledgers; ~5s per ledger on Stellar).
/// Clamped to `env.storage().max_ttl()` at runtime so tests never exceed host limits.
const INSTANCE_TTL_THRESHOLD: u32 = 17_280; // ~1 day
const INSTANCE_TTL_BUMP: u32 = 120_960; // ~7 days
const PERSISTENT_TTL_THRESHOLD: u32 = 17_280; // ~1 day
const PERSISTENT_TTL_BUMP: u32 = 518_400; // ~30 days

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    AlreadyInitialized = 1,
    NotInitialized = 2,
    InvalidConfig = 3,
    InvalidAmount = 4,
    Unauthorized = 5,
    BondNotFound = 6,
    InsufficientBond = 7,
    KeyRotationWhileLocked = 8,
    JobNotFound = 9,
    InvalidJobStatus = 10,
    DeadlinePassed = 11,
    DeadlineNotReached = 12,
    ChallengeWindowActive = 13,
    ChallengeWindowExpired = 14,
    NonceUsed = 15,
    NoReceiptViolation = 16,
    OraclePriceMissing = 17,
    OraclePriceStale = 18,
    OraclePriceInvalid = 19,
    DeviationWithinBounds = 20,
    Overflow = 21,
    InvalidStatusCode = 22,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    // Instance storage
    Admin,
    Token,
    Oracle,
    NextJobId,
    MaxOracleAgeSec,
    ChallengeWindowSec,
    // Persistent storage
    Bond(Address),
    Job(u64),
    UsedNonce(Address, u64),
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobStatus {
    Open,
    Delivered,
    Settled,
    Slashed,
    Refunded,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlashReason {
    Timeout,
    BadStatus,
    LateDelivery,
    OracleDeviation,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bond {
    pub staked: i128,
    pub locked: i128,
    pub ed25519_pk: BytesN<32>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Job {
    pub buyer: Address,
    pub provider: Address,
    pub asset: Symbol,
    pub amount: i128,
    pub slash_amount: i128,
    pub max_dev_bps: u32,
    pub deadline: u64,
    pub challenge_until: u64,
    pub req_hash: BytesN<32>,
    pub receipt_hash: Option<BytesN<32>>,
    pub status: JobStatus,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Initialized {
    #[topic]
    pub admin: Address,
    pub token: Address,
    pub oracle: Address,
    pub challenge_window_sec: u64,
    pub max_oracle_age_sec: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BondDeposited {
    #[topic]
    pub provider: Address,
    pub amount: i128,
    pub staked: i128,
    pub ed25519_pk: BytesN<32>,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BondWithdrawn {
    #[topic]
    pub provider: Address,
    pub amount: i128,
    pub staked: i128,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobOpened {
    #[topic]
    pub job_id: u64,
    #[topic]
    pub buyer: Address,
    #[topic]
    pub provider: Address,
    pub asset: Symbol,
    pub amount: i128,
    pub slash_amount: i128,
    pub max_dev_bps: u32,
    pub deadline: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliverySubmitted {
    #[topic]
    pub job_id: u64,
    #[topic]
    pub provider: Address,
    pub receipt_hash: BytesN<32>,
    pub challenge_until: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobSettled {
    #[topic]
    pub job_id: u64,
    #[topic]
    pub provider: Address,
    pub amount: i128,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobSlashed {
    #[topic]
    pub job_id: u64,
    #[topic]
    pub buyer: Address,
    #[topic]
    pub provider: Address,
    pub refund_amount: i128,
    pub slash_amount: i128,
    pub reason: SlashReason,
}

#[contract]
pub struct Slash402Contract;

#[contractimpl]
impl Slash402Contract {
    /// Initialize singleton protocol configuration.
    pub fn initialize(
        env: Env,
        admin: Address,
        token: Address,
        oracle: Address,
        challenge_window_sec: u64,
        max_oracle_age_sec: u64,
    ) -> Result<(), Error> {
        let inst = env.storage().instance();
        if inst.has(&DataKey::Admin) {
            return Err(Error::AlreadyInitialized);
        }
        if challenge_window_sec == 0 || max_oracle_age_sec == 0 {
            return Err(Error::InvalidConfig);
        }
        admin.require_auth();

        inst.set(&DataKey::Admin, &admin);
        inst.set(&DataKey::Token, &token);
        inst.set(&DataKey::Oracle, &oracle);
        inst.set(&DataKey::NextJobId, &1u64);
        inst.set(&DataKey::ChallengeWindowSec, &challenge_window_sec);
        inst.set(&DataKey::MaxOracleAgeSec, &max_oracle_age_sec);
        bump_instance(&env);

        Initialized {
            admin,
            token,
            oracle,
            challenge_window_sec,
            max_oracle_age_sec,
        }
        .publish(&env);
        Ok(())
    }

    /// Stake provider collateral and bind/update the provider's Ed25519 signing key.
    /// Key rotation is rejected while any bond is locked by active jobs.
    pub fn deposit_bond(
        env: Env,
        provider: Address,
        ed25519_pk: BytesN<32>,
        amount: i128,
    ) -> Result<(), Error> {
        let token_addr = require_token(&env)?;
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        provider.require_auth();

        let bond_key = DataKey::Bond(provider.clone());
        let pers = env.storage().persistent();
        let bond = if let Some(mut existing) = pers.get::<DataKey, Bond>(&bond_key) {
            if existing.locked > 0 && existing.ed25519_pk != ed25519_pk {
                return Err(Error::KeyRotationWhileLocked);
            }
            existing.staked = existing.staked.checked_add(amount).ok_or(Error::Overflow)?;
            existing.ed25519_pk = ed25519_pk.clone();
            existing
        } else {
            Bond {
                staked: amount,
                locked: 0,
                ed25519_pk: ed25519_pk.clone(),
            }
        };

        token::Client::new(&env, &token_addr).transfer(
            &provider,
            &env.current_contract_address(),
            &amount,
        );

        let staked = bond.staked;
        pers.set(&bond_key, &bond);
        bump_persistent(&env, &bond_key);
        bump_instance(&env);

        BondDeposited {
            provider,
            amount,
            staked,
            ed25519_pk,
        }
        .publish(&env);
        Ok(())
    }

    /// Withdraw unlocked provider bond (`staked - locked`).
    pub fn withdraw_bond(env: Env, provider: Address, amount: i128) -> Result<(), Error> {
        let token_addr = require_token(&env)?;
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        provider.require_auth();

        let bond_key = DataKey::Bond(provider.clone());
        let pers = env.storage().persistent();
        let mut bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        let available = bond
            .staked
            .checked_sub(bond.locked)
            .ok_or(Error::InsufficientBond)?;
        if amount > available {
            return Err(Error::InsufficientBond);
        }

        bond.staked = bond.staked.checked_sub(amount).ok_or(Error::Overflow)?;
        let staked = bond.staked;
        pers.set(&bond_key, &bond);
        bump_persistent(&env, &bond_key);
        bump_instance(&env);

        token::Client::new(&env, &token_addr).transfer(
            &env.current_contract_address(),
            &provider,
            &amount,
        );

        BondWithdrawn {
            provider,
            amount,
            staked,
        }
        .publish(&env);
        Ok(())
    }

    /// Open an optimistic escrow job backed by a provider-signed quote.
    #[allow(clippy::too_many_arguments)]
    pub fn open_job(
        env: Env,
        buyer: Address,
        provider: Address,
        asset: Symbol,
        price: i128,
        slash_amount: i128,
        max_dev_bps: u32,
        deadline: u64,
        job_nonce: u64,
        req_hash: BytesN<32>,
        quote_sig: BytesN<64>,
    ) -> Result<u64, Error> {
        let token_addr = require_token(&env)?;
        if price <= 0 || slash_amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        if max_dev_bps > BPS_DENOMINATOR as u32 {
            return Err(Error::InvalidConfig);
        }
        if deadline <= env.ledger().timestamp() {
            return Err(Error::DeadlinePassed);
        }
        buyer.require_auth();

        let pers = env.storage().persistent();
        let nonce_key = DataKey::UsedNonce(provider.clone(), job_nonce);
        if pers.has(&nonce_key) {
            return Err(Error::NonceUsed);
        }

        let bond_key = DataKey::Bond(provider.clone());
        let mut bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        let available = bond
            .staked
            .checked_sub(bond.locked)
            .ok_or(Error::InsufficientBond)?;
        if available < slash_amount {
            return Err(Error::InsufficientBond);
        }

        let quote_bytes = build_quote_bytes(
            &env,
            job_nonce,
            price,
            slash_amount,
            max_dev_bps,
            deadline,
            &req_hash,
        );
        env.crypto()
            .ed25519_verify(&bond.ed25519_pk, &quote_bytes, &quote_sig);

        // Effects before external token transfer.
        pers.set(&nonce_key, &true);
        bump_persistent(&env, &nonce_key);

        bond.locked = bond
            .locked
            .checked_add(slash_amount)
            .ok_or(Error::Overflow)?;
        pers.set(&bond_key, &bond);
        bump_persistent(&env, &bond_key);

        let inst = env.storage().instance();
        let job_id: u64 = inst.get(&DataKey::NextJobId).ok_or(Error::NotInitialized)?;
        let next_id = job_id.checked_add(1).ok_or(Error::Overflow)?;
        inst.set(&DataKey::NextJobId, &next_id);
        bump_instance(&env);

        let job = Job {
            buyer: buyer.clone(),
            provider: provider.clone(),
            asset: asset.clone(),
            amount: price,
            slash_amount,
            max_dev_bps,
            deadline,
            challenge_until: 0,
            req_hash,
            receipt_hash: None,
            status: JobStatus::Open,
        };
        let job_key = DataKey::Job(job_id);
        pers.set(&job_key, &job);
        bump_persistent(&env, &job_key);

        token::Client::new(&env, &token_addr).transfer(
            &buyer,
            &env.current_contract_address(),
            &price,
        );

        JobOpened {
            job_id,
            buyer,
            provider,
            asset,
            amount: price,
            slash_amount,
            max_dev_bps,
            deadline,
        }
        .publish(&env);
        Ok(job_id)
    }

    /// Submit a signed delivery receipt to start the challenge window.
    ///
    /// `status_code` is passed as `u32` because Soroban contract ABIs do not
    /// support `u16`, and validated to fit in `u16` before canonical encoding.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_delivery(
        env: Env,
        provider: Address,
        job_id: u64,
        quoted_oracle_price: i128,
        status_code: u32,
        delivered_at: u64,
        resp_hash: BytesN<32>,
        receipt_sig: BytesN<64>,
    ) -> Result<(), Error> {
        let inst = env.storage().instance();
        let challenge_window: u64 = inst
            .get(&DataKey::ChallengeWindowSec)
            .ok_or(Error::NotInitialized)?;
        let status_u16 = u16::try_from(status_code).map_err(|_| Error::InvalidStatusCode)?;
        provider.require_auth();

        let pers = env.storage().persistent();
        let job_key = DataKey::Job(job_id);
        let mut job: Job = pers.get(&job_key).ok_or(Error::JobNotFound)?;
        if job.provider != provider {
            return Err(Error::Unauthorized);
        }
        if job.status != JobStatus::Open {
            return Err(Error::InvalidJobStatus);
        }
        let now = env.ledger().timestamp();
        if now > job.deadline {
            return Err(Error::DeadlinePassed);
        }

        let bond_key = DataKey::Bond(provider.clone());
        let bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        let receipt_bytes = build_receipt_bytes(
            &env,
            job_id,
            quoted_oracle_price,
            status_u16,
            delivered_at,
            &resp_hash,
        );
        env.crypto()
            .ed25519_verify(&bond.ed25519_pk, &receipt_bytes, &receipt_sig);

        let receipt_hash: BytesN<32> = env.crypto().sha256(&receipt_bytes).into();
        let challenge_until = now.checked_add(challenge_window).ok_or(Error::Overflow)?;

        job.receipt_hash = Some(receipt_hash.clone());
        job.challenge_until = challenge_until;
        job.status = JobStatus::Delivered;

        pers.set(&job_key, &job);
        bump_persistent(&env, &job_key);
        bump_persistent(&env, &bond_key);
        bump_instance(&env);

        DeliverySubmitted {
            job_id,
            provider,
            receipt_hash,
            challenge_until,
        }
        .publish(&env);
        Ok(())
    }

    /// Permissionlessly settle a delivered job after `challenge_until` has passed.
    pub fn settle_job(env: Env, job_id: u64) -> Result<(), Error> {
        let token_addr = require_token(&env)?;

        let pers = env.storage().persistent();
        let job_key = DataKey::Job(job_id);
        let mut job: Job = pers.get(&job_key).ok_or(Error::JobNotFound)?;
        if job.status != JobStatus::Delivered {
            return Err(Error::InvalidJobStatus);
        }
        if env.ledger().timestamp() <= job.challenge_until {
            return Err(Error::ChallengeWindowActive);
        }

        let bond_key = DataKey::Bond(job.provider.clone());
        let mut bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        bond.locked = bond
            .locked
            .checked_sub(job.slash_amount)
            .ok_or(Error::Overflow)?;
        job.status = JobStatus::Settled;

        let provider = job.provider.clone();
        let amount = job.amount;

        pers.set(&job_key, &job);
        pers.set(&bond_key, &bond);
        bump_persistent(&env, &job_key);
        bump_persistent(&env, &bond_key);
        bump_instance(&env);

        token::Client::new(&env, &token_addr).transfer(
            &env.current_contract_address(),
            &provider,
            &amount,
        );

        JobSettled {
            job_id,
            provider,
            amount,
        }
        .publish(&env);
        Ok(())
    }

    /// Permissionlessly refund buyer and slash provider bond if an `Open` job passed `deadline`.
    pub fn claim_timeout(env: Env, job_id: u64) -> Result<(), Error> {
        let token_addr = require_token(&env)?;

        let pers = env.storage().persistent();
        let job_key = DataKey::Job(job_id);
        let mut job: Job = pers.get(&job_key).ok_or(Error::JobNotFound)?;
        if job.status != JobStatus::Open {
            return Err(Error::InvalidJobStatus);
        }
        if env.ledger().timestamp() <= job.deadline {
            return Err(Error::DeadlineNotReached);
        }

        slash_and_refund(&env, &token_addr, job_id, &mut job, SlashReason::Timeout)
    }

    /// Slash provider and refund buyer using a provider-signed receipt showing
    /// HTTP status >= 400 or `delivered_at > job.deadline`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispute_receipt(
        env: Env,
        job_id: u64,
        quoted_oracle_price: i128,
        status_code: u32,
        delivered_at: u64,
        resp_hash: BytesN<32>,
        receipt_sig: BytesN<64>,
    ) -> Result<(), Error> {
        let token_addr = require_token(&env)?;
        let status_u16 = u16::try_from(status_code).map_err(|_| Error::InvalidStatusCode)?;
        let pers = env.storage().persistent();
        let job_key = DataKey::Job(job_id);
        let mut job: Job = pers.get(&job_key).ok_or(Error::JobNotFound)?;
        ensure_disputable(&env, &job)?;

        let bond_key = DataKey::Bond(job.provider.clone());
        let bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        let receipt_bytes = build_receipt_bytes(
            &env,
            job_id,
            quoted_oracle_price,
            status_u16,
            delivered_at,
            &resp_hash,
        );
        env.crypto()
            .ed25519_verify(&bond.ed25519_pk, &receipt_bytes, &receipt_sig);

        let reason = if status_u16 >= 400 {
            SlashReason::BadStatus
        } else if delivered_at > job.deadline {
            SlashReason::LateDelivery
        } else {
            return Err(Error::NoReceiptViolation);
        };

        slash_and_refund(&env, &token_addr, job_id, &mut job, reason)
    }

    /// Slash provider and refund buyer if the signed receipt's `quoted_oracle_price`
    /// deviates from a fresh Reflector SEP-40 `lastprice(Asset::Other(asset))` by more
    /// than `job.max_dev_bps`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispute_oracle(
        env: Env,
        job_id: u64,
        quoted_oracle_price: i128,
        status_code: u32,
        delivered_at: u64,
        resp_hash: BytesN<32>,
        receipt_sig: BytesN<64>,
    ) -> Result<(), Error> {
        let token_addr = require_token(&env)?;
        let status_u16 = u16::try_from(status_code).map_err(|_| Error::InvalidStatusCode)?;
        let inst = env.storage().instance();
        let oracle_addr: Address = inst.get(&DataKey::Oracle).ok_or(Error::NotInitialized)?;
        let max_age: u64 = inst
            .get(&DataKey::MaxOracleAgeSec)
            .ok_or(Error::NotInitialized)?;

        let pers = env.storage().persistent();
        let job_key = DataKey::Job(job_id);
        let mut job: Job = pers.get(&job_key).ok_or(Error::JobNotFound)?;
        ensure_disputable(&env, &job)?;

        let bond_key = DataKey::Bond(job.provider.clone());
        let bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;
        let receipt_bytes = build_receipt_bytes(
            &env,
            job_id,
            quoted_oracle_price,
            status_u16,
            delivered_at,
            &resp_hash,
        );
        env.crypto()
            .ed25519_verify(&bond.ed25519_pk, &receipt_bytes, &receipt_sig);

        let oracle_client = ReflectorClient::new(&env, &oracle_addr);
        let price_data = oracle_client
            .lastprice(&ReflectorAsset::Other(job.asset.clone()))
            .ok_or(Error::OraclePriceMissing)?;

        let now = env.ledger().timestamp();
        if price_data.timestamp > now || now - price_data.timestamp > max_age {
            return Err(Error::OraclePriceStale);
        }
        if price_data.price <= 0 {
            return Err(Error::OraclePriceInvalid);
        }

        if !exceeds_max_deviation(quoted_oracle_price, price_data.price, job.max_dev_bps) {
            return Err(Error::DeviationWithinBounds);
        }

        slash_and_refund(
            &env,
            &token_addr,
            job_id,
            &mut job,
            SlashReason::OracleDeviation,
        )
    }

    /// View job record by ID.
    pub fn job(env: Env, job_id: u64) -> Result<Job, Error> {
        let key = DataKey::Job(job_id);
        let job: Job = env.storage().persistent().get(&key).ok_or(Error::JobNotFound)?;
        Ok(job)
    }

    /// View provider bond record.
    pub fn bond_of(env: Env, provider: Address) -> Result<Bond, Error> {
        let key = DataKey::Bond(provider);
        let bond: Bond = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(Error::BondNotFound)?;
        Ok(bond)
    }
}

fn require_token(env: &Env) -> Result<Address, Error> {
    env.storage()
        .instance()
        .get(&DataKey::Token)
        .ok_or(Error::NotInitialized)
}

fn bump_instance(env: &Env) {
    let max = env.storage().max_ttl();
    let extend_to = INSTANCE_TTL_BUMP.min(max);
    let threshold = INSTANCE_TTL_THRESHOLD.min(extend_to);
    env.storage().instance().extend_ttl(threshold, extend_to);
}

fn bump_persistent(env: &Env, key: &DataKey) {
    let max = env.storage().max_ttl();
    let extend_to = PERSISTENT_TTL_BUMP.min(max);
    let threshold = PERSISTENT_TTL_THRESHOLD.min(extend_to);
    env.storage().persistent().extend_ttl(key, threshold, extend_to);
}

fn ensure_disputable(env: &Env, job: &Job) -> Result<(), Error> {
    match job.status {
        JobStatus::Open => Ok(()),
        JobStatus::Delivered => {
            if env.ledger().timestamp() > job.challenge_until {
                return Err(Error::ChallengeWindowExpired);
            }
            Ok(())
        }
        _ => Err(Error::InvalidJobStatus),
    }
}

fn slash_and_refund(
    env: &Env,
    token_addr: &Address,
    job_id: u64,
    job: &mut Job,
    reason: SlashReason,
) -> Result<(), Error> {
    let pers = env.storage().persistent();
    let job_key = DataKey::Job(job_id);
    let bond_key = DataKey::Bond(job.provider.clone());
    let mut bond: Bond = pers.get(&bond_key).ok_or(Error::BondNotFound)?;

    bond.locked = bond
        .locked
        .checked_sub(job.slash_amount)
        .ok_or(Error::Overflow)?;
    bond.staked = bond
        .staked
        .checked_sub(job.slash_amount)
        .ok_or(Error::Overflow)?;
    job.status = JobStatus::Slashed;

    let refund_amount = job.amount;
    let slash_amount = job.slash_amount;
    let total_payout = refund_amount
        .checked_add(slash_amount)
        .ok_or(Error::Overflow)?;
    let buyer = job.buyer.clone();
    let provider = job.provider.clone();

    pers.set(&job_key, job);
    pers.set(&bond_key, &bond);
    bump_persistent(env, &job_key);
    bump_persistent(env, &bond_key);
    bump_instance(env);

    token::Client::new(env, token_addr).transfer(
        &env.current_contract_address(),
        &buyer,
        &total_payout,
    );

    JobSlashed {
        job_id,
        buyer,
        provider,
        refund_amount,
        slash_amount,
        reason,
    }
    .publish(env);
    Ok(())
}

/// Canonical big-endian Quote bytes:
/// `"S402Q" || job_nonce u64 || price i128 || slash_amount i128 || max_dev_bps u32 || deadline u64 || req_hash 32B`
fn build_quote_bytes(
    env: &Env,
    job_nonce: u64,
    price: i128,
    slash_amount: i128,
    max_dev_bps: u32,
    deadline: u64,
    req_hash: &BytesN<32>,
) -> Bytes {
    let mut buf = [0u8; 89];
    buf[0..5].copy_from_slice(QUOTE_DOMAIN);
    buf[5..13].copy_from_slice(&job_nonce.to_be_bytes());
    buf[13..29].copy_from_slice(&price.to_be_bytes());
    buf[29..45].copy_from_slice(&slash_amount.to_be_bytes());
    buf[45..49].copy_from_slice(&max_dev_bps.to_be_bytes());
    buf[49..57].copy_from_slice(&deadline.to_be_bytes());
    buf[57..89].copy_from_slice(&req_hash.to_array());
    Bytes::from_slice(env, &buf)
}

/// Canonical big-endian Receipt bytes:
/// `"S402R" || job_id u64 || quoted_oracle_price i128 || status_code u16 || delivered_at u64 || resp_hash 32B`
fn build_receipt_bytes(
    env: &Env,
    job_id: u64,
    quoted_oracle_price: i128,
    status_code: u16,
    delivered_at: u64,
    resp_hash: &BytesN<32>,
) -> Bytes {
    let mut buf = [0u8; 71];
    buf[0..5].copy_from_slice(RECEIPT_DOMAIN);
    buf[5..13].copy_from_slice(&job_id.to_be_bytes());
    buf[13..29].copy_from_slice(&quoted_oracle_price.to_be_bytes());
    buf[29..31].copy_from_slice(&status_code.to_be_bytes());
    buf[31..39].copy_from_slice(&delivered_at.to_be_bytes());
    buf[39..71].copy_from_slice(&resp_hash.to_array());
    Bytes::from_slice(env, &buf)
}

/// Exact overflow-free check for `|quoted - oracle| * 10_000 > max_dev_bps * oracle`.
/// Precondition: `oracle > 0`.
fn exceeds_max_deviation(quoted: i128, oracle: i128, max_dev_bps: u32) -> bool {
    let oracle_u = oracle as u128;
    let diff: u128 = if quoted >= oracle {
        (quoted as u128) - oracle_u
    } else if quoted >= 0 {
        oracle_u - (quoted as u128)
    } else {
        // Safe without overflow: oracle <= i128::MAX and (-quoted) <= i128::MAX + 1.
        oracle_u + quoted.unsigned_abs()
    };
    let lhs = mul_wide_u128(diff, BPS_DENOMINATOR);
    let rhs = mul_wide_u128(oracle_u, max_dev_bps as u128);
    lhs > rhs
}

/// Exact 128x128 -> 256-bit unsigned product `(high, low)`.
fn mul_wide_u128(a: u128, b: u128) -> (u128, u128) {
    let mask = u64::MAX as u128;
    let a_lo = a & mask;
    let a_hi = a >> 64;
    let b_lo = b & mask;
    let b_hi = b >> 64;

    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;

    let mid = (p0 >> 64) + (p1 & mask) + (p2 & mask);
    let lo = (p0 & mask) | (mid << 64);
    let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
    (hi, lo)
}

#[cfg(test)]
mod test;
