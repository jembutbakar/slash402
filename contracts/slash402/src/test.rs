use super::*;
use crate::reflector::{Asset as ReflectorAsset, MockOracle, MockOracleClient};
use ed25519_dalek::{Signer, SigningKey};
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::StellarAssetClient;

const CHALLENGE_WINDOW: u64 = 300;
const MAX_ORACLE_AGE: u64 = 120;
const INITIAL_TS: u64 = 1_700_000_000;
const BUYER_BALANCE: i128 = 10_000;
const PROVIDER_BALANCE: i128 = 10_000;
const BOND_AMOUNT: i128 = 1_000;
const JOB_PRICE: i128 = 200;
const SLASH_AMOUNT: i128 = 500;
const ORACLE_PRICE_100: i128 = 100_00000000000000; // 100 * 10^14

struct Fixture<'a> {
    env: Env,
    client: Slash402ContractClient<'a>,
    contract_id: Address,
    oracle_client: MockOracleClient<'a>,
    token: token::Client<'a>,
    buyer: Address,
    provider: Address,
    provider_sk: SigningKey,
    provider_pk: BytesN<32>,
    asset: Symbol,
}

fn setup<'a>() -> Fixture<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(INITIAL_TS);

    let admin = Address::generate(&env);
    let buyer = Address::generate(&env);
    let provider = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let token_addr = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();
    let sac = StellarAssetClient::new(&env, &token_addr);
    sac.mint(&buyer, &BUYER_BALANCE);
    sac.mint(&provider, &PROVIDER_BALANCE);

    let oracle_id = env.register(MockOracle, ());
    let contract_id = env.register(Slash402Contract, ());
    let client = Slash402ContractClient::new(&env, &contract_id);
    client.initialize(
        &admin,
        &token_addr,
        &oracle_id,
        &CHALLENGE_WINDOW,
        &MAX_ORACLE_AGE,
    );

    let provider_sk = SigningKey::from_bytes(&[42u8; 32]);
    let provider_pk = BytesN::from_array(&env, &provider_sk.verifying_key().to_bytes());
    let oracle_client = MockOracleClient::new(&env, &oracle_id);
    let token = token::Client::new(&env, &token_addr);
    let asset = Symbol::new(&env, "XLM");

    Fixture {
        env,
        client,
        contract_id,
        oracle_client,
        token,
        buyer,
        provider,
        provider_sk,
        provider_pk,
        asset,
    }
}

fn sign_quote(
    env: &Env,
    sk: &SigningKey,
    job_nonce: u64,
    price: i128,
    slash_amount: i128,
    max_dev_bps: u32,
    deadline: u64,
    req_hash: &BytesN<32>,
) -> BytesN<64> {
    let mut buf = [0u8; 89];
    buf[0..5].copy_from_slice(b"S402Q");
    buf[5..13].copy_from_slice(&job_nonce.to_be_bytes());
    buf[13..29].copy_from_slice(&price.to_be_bytes());
    buf[29..45].copy_from_slice(&slash_amount.to_be_bytes());
    buf[45..49].copy_from_slice(&max_dev_bps.to_be_bytes());
    buf[49..57].copy_from_slice(&deadline.to_be_bytes());
    buf[57..89].copy_from_slice(&req_hash.to_array());
    BytesN::from_array(env, &sk.sign(&buf).to_bytes())
}

fn sign_receipt(
    env: &Env,
    sk: &SigningKey,
    job_id: u64,
    quoted_oracle_price: i128,
    status_code: u16,
    delivered_at: u64,
    resp_hash: &BytesN<32>,
) -> BytesN<64> {
    let mut buf = [0u8; 71];
    buf[0..5].copy_from_slice(b"S402R");
    buf[5..13].copy_from_slice(&job_id.to_be_bytes());
    buf[13..29].copy_from_slice(&quoted_oracle_price.to_be_bytes());
    buf[29..31].copy_from_slice(&status_code.to_be_bytes());
    buf[31..39].copy_from_slice(&delivered_at.to_be_bytes());
    buf[39..71].copy_from_slice(&resp_hash.to_array());
    BytesN::from_array(env, &sk.sign(&buf).to_bytes())
}

fn open_default_job(f: &Fixture, nonce: u64, deadline: u64, max_dev_bps: u32) -> u64 {
    let req_hash = BytesN::from_array(&f.env, &[1u8; 32]);
    let quote_sig = sign_quote(
        &f.env,
        &f.provider_sk,
        nonce,
        JOB_PRICE,
        SLASH_AMOUNT,
        max_dev_bps,
        deadline,
        &req_hash,
    );
    f.client.open_job(
        &f.buyer,
        &f.provider,
        &f.asset,
        &JOB_PRICE,
        &SLASH_AMOUNT,
        &max_dev_bps,
        &deadline,
        &nonce,
        &req_hash,
        &quote_sig,
    )
}

#[test]
fn happy_settle() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let deadline = INITIAL_TS + 600;
    let job_id = open_default_job(&f, 1, deadline, 100);
    assert_eq!(job_id, 1);

    let bond = f.client.bond_of(&f.provider);
    assert_eq!(bond.staked, BOND_AMOUNT);
    assert_eq!(bond.locked, SLASH_AMOUNT);
    assert_eq!(f.token.balance(&f.buyer), BUYER_BALANCE - JOB_PRICE);
    assert_eq!(f.token.balance(&f.contract_id), BOND_AMOUNT + JOB_PRICE);

    let resp_hash = BytesN::from_array(&f.env, &[9u8; 32]);
    let delivered_at = INITIAL_TS + 50;
    let receipt_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        200,
        delivered_at,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &ORACLE_PRICE_100,
        &200,
        &delivered_at,
        &resp_hash,
        &receipt_sig,
    );

    let delivered = f.client.job(&job_id);
    assert_eq!(delivered.status, JobStatus::Delivered);
    assert_eq!(delivered.challenge_until, INITIAL_TS + CHALLENGE_WINDOW);
    assert!(delivered.receipt_hash.is_some());

    // Advance strictly past challenge_until.
    f.env
        .ledger()
        .set_timestamp(INITIAL_TS + CHALLENGE_WINDOW + 1);
    f.client.settle_job(&job_id);

    let settled = f.client.job(&job_id);
    assert_eq!(settled.status, JobStatus::Settled);
    let bond_after = f.client.bond_of(&f.provider);
    assert_eq!(bond_after.staked, BOND_AMOUNT);
    assert_eq!(bond_after.locked, 0);
    assert_eq!(
        f.token.balance(&f.provider),
        PROVIDER_BALANCE - BOND_AMOUNT + JOB_PRICE
    );
    assert_eq!(f.token.balance(&f.contract_id), BOND_AMOUNT);
}

#[test]
fn premature_settle_fails() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let job_id = open_default_job(&f, 1, INITIAL_TS + 600, 100);

    // Settling while still Open fails.
    assert_eq!(
        f.client.try_settle_job(&job_id),
        Err(Ok(Error::InvalidJobStatus))
    );

    let resp_hash = BytesN::from_array(&f.env, &[2u8; 32]);
    let receipt_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        200,
        INITIAL_TS,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &ORACLE_PRICE_100,
        &200,
        &INITIAL_TS,
        &resp_hash,
        &receipt_sig,
    );

    // Exact challenge_until boundary is not yet past.
    f.env
        .ledger()
        .set_timestamp(INITIAL_TS + CHALLENGE_WINDOW);
    assert_eq!(
        f.client.try_settle_job(&job_id),
        Err(Ok(Error::ChallengeWindowActive))
    );

    // One second later succeeds.
    f.env
        .ledger()
        .set_timestamp(INITIAL_TS + CHALLENGE_WINDOW + 1);
    f.client.settle_job(&job_id);
    assert_eq!(f.client.job(&job_id).status, JobStatus::Settled);
}

#[test]
fn timeout_slash() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let deadline = INITIAL_TS + 600;
    let job_id = open_default_job(&f, 1, deadline, 100);

    // At exact deadline, timeout cannot be claimed yet.
    f.env.ledger().set_timestamp(deadline);
    assert_eq!(
        f.client.try_claim_timeout(&job_id),
        Err(Ok(Error::DeadlineNotReached))
    );

    // Past deadline, buyer gets refund + slash amount.
    f.env.ledger().set_timestamp(deadline + 1);
    f.client.claim_timeout(&job_id);

    assert_eq!(f.client.job(&job_id).status, JobStatus::Slashed);
    let bond = f.client.bond_of(&f.provider);
    assert_eq!(bond.staked, BOND_AMOUNT - SLASH_AMOUNT);
    assert_eq!(bond.locked, 0);
    assert_eq!(f.token.balance(&f.buyer), BUYER_BALANCE + SLASH_AMOUNT);
    assert_eq!(f.token.balance(&f.contract_id), BOND_AMOUNT - SLASH_AMOUNT);
}

#[test]
fn bad_status_receipt_slash() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let job_id = open_default_job(&f, 1, INITIAL_TS + 600, 100);

    let resp_hash = BytesN::from_array(&f.env, &[3u8; 32]);
    let good_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        200,
        INITIAL_TS + 10,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &ORACLE_PRICE_100,
        &200,
        &(INITIAL_TS + 10),
        &resp_hash,
        &good_sig,
    );

    // Clean 200 on-time receipt cannot trigger dispute_receipt.
    assert_eq!(
        f.client.try_dispute_receipt(
            &job_id,
            &ORACLE_PRICE_100,
            &200,
            &(INITIAL_TS + 10),
            &resp_hash,
            &good_sig,
        ),
        Err(Ok(Error::NoReceiptViolation))
    );

    // Provider-signed 500 error receipt slashes and refunds (catches equivocation too).
    let bad_resp = BytesN::from_array(&f.env, &[4u8; 32]);
    let bad_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        500,
        INITIAL_TS + 12,
        &bad_resp,
    );
    f.client.dispute_receipt(
        &job_id,
        &ORACLE_PRICE_100,
        &500,
        &(INITIAL_TS + 12),
        &bad_resp,
        &bad_sig,
    );

    assert_eq!(f.client.job(&job_id).status, JobStatus::Slashed);
    assert_eq!(f.client.bond_of(&f.provider).staked, BOND_AMOUNT - SLASH_AMOUNT);
    assert_eq!(f.client.bond_of(&f.provider).locked, 0);
    assert_eq!(f.token.balance(&f.buyer), BUYER_BALANCE + SLASH_AMOUNT);
}

#[test]
fn late_delivery_receipt_slash() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let deadline = INITIAL_TS + 600;
    let job_id = open_default_job(&f, 1, deadline, 100);

    // Dispute directly while Open using an off-chain receipt with delivered_at > deadline.
    let resp_hash = BytesN::from_array(&f.env, &[5u8; 32]);
    let late_ts = deadline + 1;
    let late_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        200,
        late_ts,
        &resp_hash,
    );
    f.client.dispute_receipt(
        &job_id,
        &ORACLE_PRICE_100,
        &200,
        &late_ts,
        &resp_hash,
        &late_sig,
    );

    assert_eq!(f.client.job(&job_id).status, JobStatus::Slashed);
    assert_eq!(f.token.balance(&f.buyer), BUYER_BALANCE + SLASH_AMOUNT);
}

#[test]
fn oracle_deviation_slash() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    // max_dev_bps = 100 (1.00%).
    let job_id = open_default_job(&f, 1, INITIAL_TS + 600, 100);

    f.oracle_client.set_price(
        &ReflectorAsset::Other(f.asset.clone()),
        &ORACLE_PRICE_100,
        &(INITIAL_TS - 10),
    );

    // Exact 100 bps (101 vs 100) is within bounds and does not slash.
    let resp_hash = BytesN::from_array(&f.env, &[6u8; 32]);
    let ok_price = 101_00000000000000i128;
    let ok_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ok_price,
        200,
        INITIAL_TS,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &ok_price,
        &200,
        &INITIAL_TS,
        &resp_hash,
        &ok_sig,
    );
    assert_eq!(
        f.client.try_dispute_oracle(
            &job_id,
            &ok_price,
            &200,
            &INITIAL_TS,
            &resp_hash,
            &ok_sig,
        ),
        Err(Ok(Error::DeviationWithinBounds))
    );

    // 101 bps (101.01 vs 100) exceeds max_dev_bps = 100 and slashes.
    let bad_resp = BytesN::from_array(&f.env, &[7u8; 32]);
    let bad_price = 101_01000000000000i128;
    let bad_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        bad_price,
        200,
        INITIAL_TS,
        &bad_resp,
    );
    f.client.dispute_oracle(
        &job_id,
        &bad_price,
        &200,
        &INITIAL_TS,
        &bad_resp,
        &bad_sig,
    );

    assert_eq!(f.client.job(&job_id).status, JobStatus::Slashed);
    assert_eq!(f.client.bond_of(&f.provider).staked, BOND_AMOUNT - SLASH_AMOUNT);
    assert_eq!(f.client.bond_of(&f.provider).locked, 0);
    assert_eq!(f.token.balance(&f.buyer), BUYER_BALANCE + SLASH_AMOUNT);
}

#[test]
fn stale_oracle_guard() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let job_id = open_default_job(&f, 1, INITIAL_TS + 600, 100);

    let bad_price = 150_00000000000000i128;
    let resp_hash = BytesN::from_array(&f.env, &[8u8; 32]);
    let receipt_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        bad_price,
        200,
        INITIAL_TS,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &bad_price,
        &200,
        &INITIAL_TS,
        &resp_hash,
        &receipt_sig,
    );

    // No price stored yet -> OraclePriceMissing.
    assert_eq!(
        f.client.try_dispute_oracle(
            &job_id,
            &bad_price,
            &200,
            &INITIAL_TS,
            &resp_hash,
            &receipt_sig,
        ),
        Err(Ok(Error::OraclePriceMissing))
    );

    // Stale by 1 second -> OraclePriceStale.
    f.oracle_client.set_price(
        &ReflectorAsset::Other(f.asset.clone()),
        &ORACLE_PRICE_100,
        &(INITIAL_TS - MAX_ORACLE_AGE - 1),
    );
    assert_eq!(
        f.client.try_dispute_oracle(
            &job_id,
            &bad_price,
            &200,
            &INITIAL_TS,
            &resp_hash,
            &receipt_sig,
        ),
        Err(Ok(Error::OraclePriceStale))
    );

    // Future timestamp -> OraclePriceStale.
    f.oracle_client.set_price(
        &ReflectorAsset::Other(f.asset.clone()),
        &ORACLE_PRICE_100,
        &(INITIAL_TS + 1),
    );
    assert_eq!(
        f.client.try_dispute_oracle(
            &job_id,
            &bad_price,
            &200,
            &INITIAL_TS,
            &resp_hash,
            &receipt_sig,
        ),
        Err(Ok(Error::OraclePriceStale))
    );

    // Job must still be Delivered and untouched.
    assert_eq!(f.client.job(&job_id).status, JobStatus::Delivered);
    assert_eq!(f.client.bond_of(&f.provider).staked, BOND_AMOUNT);
}

#[test]
fn bond_underflow_and_withdraw_locked_fails() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);

    // Opening job locks SLASH_AMOUNT (500), leaving 500 available.
    let _job1 = open_default_job(&f, 1, INITIAL_TS + 600, 100);

    // Cannot withdraw 501 (1 into locked bond).
    assert_eq!(
        f.client.try_withdraw_bond(&f.provider, &(SLASH_AMOUNT + 1)),
        Err(Ok(Error::InsufficientBond))
    );

    // Withdrawing exactly unlocked 500 succeeds.
    let available = BOND_AMOUNT - SLASH_AMOUNT;
    f.client.withdraw_bond(&f.provider, &available);
    let bond = f.client.bond_of(&f.provider);
    assert_eq!(bond.staked, SLASH_AMOUNT);
    assert_eq!(bond.locked, SLASH_AMOUNT);

    // Withdrawing even 1 more fails.
    assert_eq!(
        f.client.try_withdraw_bond(&f.provider, &1),
        Err(Ok(Error::InsufficientBond))
    );

    // Opening a second job when available bond < slash_amount fails.
    let req_hash = BytesN::from_array(&f.env, &[11u8; 32]);
    let deadline = INITIAL_TS + 600;
    let sig = sign_quote(
        &f.env,
        &f.provider_sk,
        2,
        JOB_PRICE,
        SLASH_AMOUNT,
        100,
        deadline,
        &req_hash,
    );
    assert_eq!(
        f.client.try_open_job(
            &f.buyer,
            &f.provider,
            &f.asset,
            &JOB_PRICE,
            &SLASH_AMOUNT,
            &100,
            &deadline,
            &2,
            &req_hash,
            &sig,
        ),
        Err(Ok(Error::InsufficientBond))
    );
}

#[test]
fn replay_key_rotation_and_window_guards() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let deadline = INITIAL_TS + 600;
    let job_id = open_default_job(&f, 7, deadline, 100);

    // Replaying the same (provider, job_nonce) quote fails.
    let req_hash = BytesN::from_array(&f.env, &[1u8; 32]);
    let quote_sig = sign_quote(
        &f.env,
        &f.provider_sk,
        7,
        JOB_PRICE,
        SLASH_AMOUNT,
        100,
        deadline,
        &req_hash,
    );
    assert_eq!(
        f.client.try_open_job(
            &f.buyer,
            &f.provider,
            &f.asset,
            &JOB_PRICE,
            &SLASH_AMOUNT,
            &100,
            &deadline,
            &7,
            &req_hash,
            &quote_sig,
        ),
        Err(Ok(Error::NonceUsed))
    );

    // Rotating Ed25519 key while bond is locked fails.
    let other_pk = BytesN::from_array(&f.env, &[99u8; 32]);
    assert_eq!(
        f.client.try_deposit_bond(&f.provider, &other_pk, &100),
        Err(Ok(Error::KeyRotationWhileLocked))
    );

    // Deliver and expire challenge window; disputing afterward fails.
    let resp_hash = BytesN::from_array(&f.env, &[12u8; 32]);
    let bad_sig = sign_receipt(
        &f.env,
        &f.provider_sk,
        job_id,
        ORACLE_PRICE_100,
        500,
        INITIAL_TS + 5,
        &resp_hash,
    );
    f.client.submit_delivery(
        &f.provider,
        &job_id,
        &ORACLE_PRICE_100,
        &500,
        &(INITIAL_TS + 5),
        &resp_hash,
        &bad_sig,
    );
    f.env
        .ledger()
        .set_timestamp(INITIAL_TS + CHALLENGE_WINDOW + 1);
    assert_eq!(
        f.client.try_dispute_receipt(
            &job_id,
            &ORACLE_PRICE_100,
            &500,
            &(INITIAL_TS + 5),
            &resp_hash,
            &bad_sig,
        ),
        Err(Ok(Error::ChallengeWindowExpired))
    );

    // Status code exceeding u16::MAX is rejected cleanly.
    assert_eq!(
        f.client.try_dispute_receipt(
            &job_id,
            &ORACLE_PRICE_100,
            &(u16::MAX as u32 + 1),
            &(INITIAL_TS + 5),
            &resp_hash,
            &bad_sig,
        ),
        Err(Ok(Error::InvalidStatusCode))
    );
}

#[test]
#[should_panic]
fn invalid_quote_signature_rejected() {
    let f = setup();
    f.client
        .deposit_bond(&f.provider, &f.provider_pk, &BOND_AMOUNT);
    let wrong_sk = SigningKey::from_bytes(&[7u8; 32]);
    let req_hash = BytesN::from_array(&f.env, &[1u8; 32]);
    let deadline = INITIAL_TS + 600;
    let bad_sig = sign_quote(
        &f.env,
        &wrong_sk,
        1,
        JOB_PRICE,
        SLASH_AMOUNT,
        100,
        deadline,
        &req_hash,
    );
    f.client.open_job(
        &f.buyer,
        &f.provider,
        &f.asset,
        &JOB_PRICE,
        &SLASH_AMOUNT,
        &100,
        &deadline,
        &1,
        &req_hash,
        &bad_sig,
    );
}

#[test]
fn deviation_helper_handles_extreme_values() {
    assert!(!exceeds_max_deviation(100, 100, 0));
    assert!(exceeds_max_deviation(101, 100, 99));
    assert!(!exceeds_max_deviation(101, 100, 100));
    assert!(exceeds_max_deviation(0, 100, 9_999));
    assert!(!exceeds_max_deviation(0, 100, 10_000));
    assert!(exceeds_max_deviation(-1, 100, 10_000));
    assert!(exceeds_max_deviation(i128::MIN, i128::MAX, 10_000));
    assert!(!exceeds_max_deviation(i128::MAX, i128::MAX, 0));
}
