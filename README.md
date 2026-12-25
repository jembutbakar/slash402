# Slash402

**AI can sell. It cannot lie.**

Slash402 is a bonded optimistic escrow protocol on **Stellar Soroban** for HTTP `402 Payment Required` (`x402`) APIs and AI agents. Every provider stakes a token bond tied to an Ed25519 signing key. Buyers lock payment against a provider-signed quote. Honest delivery settles automatically after a short challenge window; timeouts, error/late receipts, and oracle-verifiable lies refund the buyer **and** slash the provider's bond directly to the buyer.

Built for **Stellar Hacks: Full Orbit** (Dec 2026). Live on Stellar Testnet with the real **Reflector SEP-40** price oracle.

---

## The Problem

Agent-to-agent payments via HTTP `402` solve *paying* an API, not *trusting* it:

- A buyer agent pays before inspecting the payload.
- If the provider times out, returns HTTP `500`, delivers late, or fabricates a price quote (e.g. reporting XLM at `$0.153` when the market is `$0.118`), the buyer has no on-chain recourse.
- Traditional reputation scores are slow, gameable, and never make the cheated buyer whole.

Slash402 flips the incentive: providers post skin-in-the-game collateral before accepting jobs, and any violation is cryptographically provable on-chain against the provider's own Ed25519 signature and Reflector's SEP-40 oracle feed.

---

## How It Works

```text
  Provider                        Slash402 Contract (Soroban)                 Buyer / Watcher
  --------                        ---------------------------                 ---------------
  1. deposit_bond(pk, 5 XLM) ---> Locks bond; binds ed25519_pk
                                  (no key rotation while locked)

  2. HTTP 402 + signed quote ------------------------------------------------> Verifies quote
     "S402Q" || nonce || price || slash || max_dev_bps || deadline || req_hash

                                  Escrows 1 XLM; locks 2 XLM bond <----------- 3. open_job(...)
                                  Marks UsedNonce(provider, nonce)

  4. submit_delivery(receipt) --> Verifies ed25519_sig("S402R" || ...)
     "S402R" || job_id || quoted_price || status_code || delivered_at || resp_hash
                                  Stores receipt_hash; starts challenge window

     +--------------------------- After challenge_until ---------------------+
     |                                                                       |
     |  HONEST PATH: settle_job(job_id) (permissionless)                     |
     |    - Unlocks 2 XLM bond                                               |
     |    - Pays 1 XLM escrow -> Provider                                    |
     |    - Job status -> Settled                                            |
     |                                                                       |
     |  SLASH PATHS (Open, or Delivered within challenge window):            |
     |    - claim_timeout(job_id)          -> past deadline, never delivered |
     |    - dispute_receipt(job_id, ...)   -> status >= 400 or late delivery |
     |    - dispute_oracle(job_id, ...)    -> |quoted - Reflector| > max_dev |
     |    All slash paths:                                                   |
     |      - Unlocks & deducts 2 XLM from provider bond                     |
     |      - Sends 1 XLM refund + 2 XLM slash = 3 XLM -> Buyer              |
     |      - Job status -> Slashed                                          |
     +-----------------------------------------------------------------------+
```

Notice that `settle_job`, `claim_timeout`, `dispute_receipt`, and `dispute_oracle` are all **permissionless** — any watcher, buyer, or bot can trigger them once their conditions hold.

---

## 3 Slash Paths

Every slash path atomically marks the job `Slashed`, unlocks and deducts `slash_amount` from the provider's `staked` bond, and transfers `amount + slash_amount` (escrow refund + slash payout) to the buyer.

| Path / Entrypoint | When Callable | On-Chain Proof Checked | `SlashReason` Event |
|---|---|---|---|
| **1. Non-delivery timeout**<br>`claim_timeout(job_id)` | `Open` and `ledger.timestamp > job.deadline` | Clock passed `deadline` with no delivery submitted | `Timeout` |
| **2. Bad or late receipt**<br>`dispute_receipt(job_id, ...)` | `Open`, or `Delivered` with `ledger.timestamp <= challenge_until` | Valid provider Ed25519 signature over `"S402R"` receipt showing `status_code >= 400` or `delivered_at > job.deadline` | `BadStatus` or `LateDelivery` |
| **3. Oracle deviation**<br>`dispute_oracle(job_id, ...)` | `Open`, or `Delivered` with `ledger.timestamp <= challenge_until` | Valid provider Ed25519 signature over `"S402R"` receipt whose `quoted_oracle_price` deviates from fresh Reflector SEP-40 `lastprice(Asset::Other(asset))` by more than `job.max_dev_bps` | `OracleDeviation` |

Because `dispute_receipt` and `dispute_oracle` accept any valid provider-signed receipt for `job_id` (not only the one committed in `submit_delivery`), a provider that equivocates — giving the buyer a bad or lying receipt off-chain while submitting a clean receipt on-chain — still gets slashed during the challenge window.

---

## Live Testnet Proof

All links point to the latest end-to-end testnet run captured in [`demo-run.json`](demo-run.json) and [`demo-output.txt`](demo-output.txt) (timestamp: `2026-12-25T15:21:45.857Z`).

### Deployment & Configuration

| Item | Value |
|---|---|
| Network / RPC | Stellar Testnet (`https://soroban-testnet.stellar.org`) |
| Contract ID | [`CA3CV6JITZRWEXV7I6VPOSDMCRSX7MQ4LEOO5T32LTCLW4ELTR3KVNKG`](https://stellar.expert/explorer/testnet/contract/CA3CV6JITZRWEXV7I6VPOSDMCRSX7MQ4LEOO5T32LTCLW4ELTR3KVNKG) |
| Native XLM SAC | `CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC` |
| Reflector SEP-40 Oracle | `CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63` |
| WASM | `dist/slash402.wasm` (21,153 bytes, sha256 `4e677de5813513b22f16b7aa272e5b6bf42e444730f23351989393fe4f534a7f`) |
| Demo Config | `bond = 5 XLM`, `price = 1 XLM`, `slash = 2 XLM`, `max_dev_bps = 200` (2.00%), `challenge_window_sec = 10`, `max_oracle_age_sec = 3600`, `deadline_offset_sec = 300` |
| Live Reflector XLM/USD | `0.11790884987304` (raw `11790884987304`, 14 decimals; Scene A age `49s`, Scene B age `89s`) |
| Lying Provider Quote | `0.15328150483495` (raw `15328150483495`, `1.30x` oracle = `+3000 bps` > `200 bps`) |

### Key Verification Transactions

| Step | Scene | Ledger | Fee | Explorer Link |
|---|---|---:|---:|---|
| `upload wasm` | Setup | 6437676 | 0.0053341 XLM | [`b075ddad…2649`](https://stellar.expert/explorer/testnet/tx/b075ddad54f2541e7e7a792f1dd2364b87091f4a78250a31da1696e2ea262649) |
| `deploy slash402` | Setup | 6437677 | 0.0014938 XLM | [`3a29c0a3…b6dd`](https://stellar.expert/explorer/testnet/tx/3a29c0a35652728706fe7beb366952476021dde5bb291e8cfb54733cf8d8b6dd) |
| `initialize` | Setup | 6437678 | 0.0039319 XLM | [`8c44ed95…9b31`](https://stellar.expert/explorer/testnet/tx/8c44ed951f032de03d7630c7316163990ba4308ef0030d2c66ade0d33f569b31) |
| `deposit_bond` (5 XLM) | A (Honest) | 6437679 | 0.0131252 XLM | [`65a3583a…53a3`](https://stellar.expert/explorer/testnet/tx/65a3583a3a62681a12ea0546d0f42ac0feaa562ad5829a4a9913cbeee1cf53a3) |
| `open_job` (Job 1) | A (Honest) | 6437680 | 0.0085178 XLM | [`7998bdc1…2947`](https://stellar.expert/explorer/testnet/tx/7998bdc15aac6d940ca44cce21f1f2c96e32e2d7e12411e8da685f1719bb2947) |
| `submit_delivery` (real price) | A (Honest) | 6437681 | 0.0009851 XLM | [`6ab8d48a…cb44`](https://stellar.expert/explorer/testnet/tx/6ab8d48ac3dbf566a791db28a325f6ec115ab960c2261faace80af80e549cb44) |
| **`settle_job` (Job 1 → `Settled`)** | **A (Honest)** | **6437685** | **0.0009909 XLM** | [**`65ed67a3…7c35`**](https://stellar.expert/explorer/testnet/tx/65ed67a367769afbc0e8b3f1918a5a85539c41852ad16ac40c9c82b7a0f27c35) |
| `deposit_bond` (5 XLM) | B (Lying) | 6437686 | 0.0036654 XLM | [`f1455a2c…37db`](https://stellar.expert/explorer/testnet/tx/f1455a2cc9fcfdda0873503e92a958b803731e9474c1ef676f03d5e322a537db) |
| `open_job` (Job 2) | B (Lying) | 6437687 | 0.0085178 XLM | [`49e05589…f42e`](https://stellar.expert/explorer/testnet/tx/49e05589e908467e4450d193f0decacad512b7b94b7e57ebff12fc968bf9f42e) |
| `submit_delivery` (`1.30x` oracle) | B (Lying) | 6437688 | 0.0009851 XLM | [`6396e9b6…fe94`](https://stellar.expert/explorer/testnet/tx/6396e9b6cde7fc71087c7ea94519fbb7d5d580c5805d7393d3db47994123fe94) |
| **`dispute_oracle` (Job 2 → `Slashed`)** | **B (Lying)** | **6437689** | **0.0011296 XLM** | [**`2286fe23…d7c2`**](https://stellar.expert/explorer/testnet/tx/2286fe23b005d87229139688c7be1bb90e971d45f53ec0640b954e6b2dacd7c2) |

### Verified Balance Deltas (Testnet XLM)

Snapshot start is immediately after `initialize` (buyer paid `0.0107598 XLM` gas for upload/deploy/init).

| Scene | Account | Before (XLM) | After (XLM) | Protocol Net (XLM) | Gas Paid (XLM) | Raw Delta (XLM) | Final Bond State |
|---|---|---:|---:|---:|---:|---:|---|
| **A (Honest)** | Buyer | 9999.9892402 | 9998.9797315 | `-1.0000000` | `-0.0095087` | `-1.0095087` | — |
| **A (Honest)** | Honest Provider | 10000.0000000 | 9995.9858897 | `-4.0000000` | `-0.0141103` | `-4.0141103` | `staked=5.0000000`, `locked=0` |
| **A (Honest)** | Contract | 0.0000000 | 5.0000000 | `+5.0000000` | `0.0000000` | `+5.0000000` | Holds 5 XLM unstaked bond |
| **B (Lying)** | Buyer | 9998.9797315 | 10000.9700841 | `+2.0000000` | `-0.0096474` | `+1.9903526` | — |
| **B (Lying)** | Lying Provider | 10000.0000000 | 9994.9953495 | `-5.0000000` | `-0.0046505` | `-5.0046505` | `staked=3.0000000`, `locked=0` |
| **B (Lying)** | Contract | 5.0000000 | 8.0000000 | `+3.0000000` | `0.0000000` | `+3.0000000` | Holds 5 + 3 XLM bonds |
| **Overall** | Buyer | 9999.9892402 | 10000.9700841 | `+1.0000000` | `-0.0191561` | `+0.9808439` | — |
| **Overall** | Honest Provider | 10000.0000000 | 9995.9858897 | `-4.0000000` | `-0.0141103` | `-4.0141103` | `5.0000000` withdrawable |
| **Overall** | Lying Provider | 10000.0000000 | 9994.9953495 | `-5.0000000` | `-0.0046505` | `-5.0046505` | `3.0000000` withdrawable |
| **Overall** | Contract | 0.0000000 | 8.0000000 | `+8.0000000` | `0.0000000` | `+8.0000000` | `5.0000000` + `3.0000000` |

Why is the honest provider's wallet delta `-4.0000000 XLM`? It staked `5 XLM` as a reusable bond and received `1 XLM` escrow payout; its `5 XLM` bond remains unlocked and withdrawable at any time via `withdraw_bond`. Why is the buyer's overall protocol net `+1.0000000 XLM`? It paid `1 XLM` for the honest answer (Scene A) and received its `1 XLM` refund plus `2 XLM` slashed from the lying provider's bond (Scene B).

---

## One-Command Run

No wallet, no private keys, no config needed. Uses the committed prebuilt `dist/slash402.wasm` and Node.js:

```bash
npm install && npm run demo:slash402
```

This creates three fresh friendbot testnet accounts (`buyer`, `honestProvider`, `lyingProvider`), uploads and deploys a new instance of `Slash402Contract`, initializes it with native XLM SAC + the live Reflector SEP-40 testnet oracle, runs Scene A (honest settle after waiting out the 10s challenge window) and Scene B (`1.30x` oracle lie → `dispute_oracle` slash + refund), prints every Stellar Expert link and balance delta, and writes `demo-run.json` (public keys only — no secret keys).

Optional environment variables:
- `STELLAR_RPC_URL` (default: `https://soroban-testnet.stellar.org`)
- `REFLECTOR_ORACLE_ID` (default: `CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63`)

### Unit Tests (Rust / Soroban)

```bash
cargo test
```

11/11 unit tests passing (`contracts/slash402/src/test.rs`):
- `happy_settle`
- `premature_settle_fails`
- `timeout_slash`
- `bad_status_receipt_slash`
- `late_delivery_receipt_slash`
- `oracle_deviation_slash`
- `stale_oracle_guard`
- `bond_underflow_and_withdraw_locked_fails`
- `replay_key_rotation_and_window_guards`
- `invalid_quote_signature_rejected`
- `deviation_helper_handles_extreme_values`

### Rebuild the WASM (Optional)

Requires Rust with the `wasm32v1-none` target (and Stellar CLI for `stellar contract build`):

```bash
stellar contract build
```

---

## HTTP 402 Server Usage (Demo)

Start the minimal zero-extra-dep `node:http` x402 server:

```bash
npm run serve:slash402
# or: node scripts/slash402-server.mjs
```

1. **Unpaid request** → HTTP `402 Payment Required` with a signed Slash402 quote (`"S402Q"`):

   ```bash
   curl -i http://127.0.0.1:4020/price/xlm
   ```

2. **Request referencing an opened job ID** → HTTP `200 OK` with live Reflector XLM/USD data and a signed Slash402 receipt (`"S402R"`):

   ```bash
   curl -i -H "x-slash402-job: 1" http://127.0.0.1:4020/price/xlm
   ```

Environment variables: `HOST` (`127.0.0.1`), `PORT` (`4020`), `STELLAR_RPC_URL`, `REFLECTOR_ORACLE_ID`, `PROVIDER_SECRET` (optional; defaults to an ephemeral keypair per run), `PROVIDER_ADDRESS`, `INITIAL_JOB_NONCE` (`1`), `DEMO_QUOTE_PRICE_OVERRIDE` (manual testing only).

> **Warning — demo-grade server only:** `scripts/slash402-server.mjs` does **not** verify on-chain that `x-slash402-job` exists, is `Open`, is funded, targets this provider, matches the issued quote, or has not already been served. It uses an in-memory nonce counter and an ephemeral Ed25519 keypair unless `PROVIDER_SECRET` is provided.

---

## Architecture & Entrypoints

### Repository Layout

```text
contracts/slash402/src/
  lib.rs          Slash402Contract (bond, escrow, receipt/oracle slashing, 256-bit math)
  reflector.rs    Minimal SEP-40 / Reflector client trait + unit-test MockOracle
  test.rs         11 Soroban unit tests covering lifecycle, slash paths, and guards
scripts/
  slash402-demo.mjs     One-command Stellar testnet end-to-end demo
  slash402-server.mjs   Minimal HTTP 402 quote/receipt demo server
dist/
  slash402.wasm         Prebuilt Soroban contract (21,153 bytes)
demo-run.json           Full JSON log from the latest testnet run (no secrets)
demo-output.txt         Captured stdout from the latest testnet run
```

### Contract Entrypoints (`Slash402Contract`)

| Function | Caller / Auth | Summary |
|---|---|---|
| `initialize(admin, token, oracle, challenge_window_sec, max_oracle_age_sec)` | `admin` | One-time singleton config (`AlreadyInitialized`, `InvalidConfig`). |
| `deposit_bond(provider, ed25519_pk, amount)` | `provider` | Stake bond collateral and bind/update Ed25519 signing key (blocks rotation while `locked > 0`). |
| `withdraw_bond(provider, amount)` | `provider` | Withdraw unlocked collateral (`staked - locked`). |
| `open_job(buyer, provider, asset, price, slash_amount, max_dev_bps, deadline, job_nonce, req_hash, quote_sig) -> u64` | `buyer` | Verify provider quote signature, consume `(provider, job_nonce)`, lock `slash_amount`, escrow `price`. |
| `submit_delivery(provider, job_id, quoted_oracle_price, status_code, delivered_at, resp_hash, receipt_sig)` | `provider` | Verify receipt signature, store `receipt_hash`, set `challenge_until = now + challenge_window_sec`. |
| `settle_job(job_id)` | Permissionless | After `challenge_until`, unlock `slash_amount` and transfer `price` to provider. |
| `claim_timeout(job_id)` | Permissionless | On `Open` job past `deadline`, refund `price` + slash `slash_amount` to buyer (`Timeout`). |
| `dispute_receipt(job_id, quoted_oracle_price, status_code, delivered_at, resp_hash, receipt_sig)` | Permissionless | Verify signed receipt with `status_code >= 400` (`BadStatus`) or `delivered_at > deadline` (`LateDelivery`); refund + slash buyer. |
| `dispute_oracle(job_id, quoted_oracle_price, status_code, delivered_at, resp_hash, receipt_sig)` | Permissionless | Verify signed receipt and fresh Reflector `lastprice`; if deviation `> max_dev_bps`, refund + slash buyer (`OracleDeviation`). |
| `job(job_id) -> Job` | Read-only | Fetch stored `Job` record. |
| `bond_of(provider) -> Bond` | Read-only | Fetch stored `Bond` record (`staked`, `locked`, `ed25519_pk`). |

### Canonical Signing Formats (Big-Endian)

- **Quote (`89` bytes):** `"S402Q"` (5B) `|| job_nonce u64 || price i128 || slash_amount i128 || max_dev_bps u32 || deadline u64 || req_hash 32B`
- **Receipt (`71` bytes):** `"S402R"` (5B) `|| job_id u64 || quoted_oracle_price i128 || status_code u16 || delivered_at u64 || resp_hash 32B`

Soroban contract ABIs do not support `u16`, so `status_code` is accepted as `u32`, validated with `u16::try_from`, and encoded as `u16` big-endian in the signed receipt payload.

### Storage & TTL

- **Instance storage:** `Admin`, `Token`, `Oracle`, `NextJobId`, `MaxOracleAgeSec`, `ChallengeWindowSec` (threshold `17_280` ledgers ~1 day, bump `120_960` ledgers ~7 days, clamped to `env.storage().max_ttl()`).
- **Persistent storage:** `Bond(Address)`, `Job(u64)`, `UsedNonce(Address, u64)` (threshold `17_280` ledgers ~1 day, bump `518_400` ledgers ~30 days, clamped to `env.storage().max_ttl()`).

---

## Security Notes

- **Domain-separated canonical signatures:** Distinct 5-byte prefixes (`"S402Q"` vs `"S402R"`) and fixed big-endian layouts prevent cross-message signature confusion.
- **Anti-replay:** `UsedNonce(provider, job_nonce)` is persisted on `open_job`; replaying the same quote reverts with `Error::NonceUsed`.
- **Key-rotation lock:** `deposit_bond` reverts with `Error::KeyRotationWhileLocked` if a provider attempts to swap `ed25519_pk` while `bond.locked > 0`, stopping providers from invalidating receipts on active jobs.
- **Checks-effects-interactions:** Nonce marking, bond updates, and job status transitions happen before external `token::Client::transfer` calls.
- **Stale / invalid oracle guard:** `dispute_oracle` reverts on missing price (`OraclePriceMissing`), future or expired timestamp (`price_data.timestamp > now || now - price_data.timestamp > max_age` → `OraclePriceStale`), and non-positive price (`OraclePriceInvalid`).
- **Exact 256-bit deviation math:** `exceeds_max_deviation` computes `|quoted - oracle| * 10_000 > max_dev_bps * oracle` via `mul_wide_u128` (`u128 x u128 -> (u128, u128)`), avoiding intermediate overflow across the full `i128` range (tested at `i128::MIN` and `i128::MAX`).
- **ABI bounds validation:** `status_code: u32` is checked against `u16::MAX` (`Error::InvalidStatusCode`) before canonical encoding.

---

## Honest Limitations

- **Demo-grade HTTP 402 server:** `scripts/slash402-server.mjs` does not verify `x-slash402-job` on-chain before serving data, has no persistent nonce store, and defaults to an ephemeral keypair.
- **Spot oracle check at dispute time:** `dispute_oracle` reads Reflector's current `lastprice` rather than a historical price at `delivered_at`. In fast-moving markets, setting `max_dev_bps` too tight relative to `challenge_window_sec` and `max_oracle_age_sec` could allow unfair slashes.
- **Single token & `Asset::Other(Symbol)` only:** Each contract deployment holds one token contract (`initialize`), and oracle lookups only query `ReflectorAsset::Other(Symbol)` (not `ReflectorAsset::Stellar(Address)` pairs).
- **Immutable config / no upgrade or pause:** Admin cannot rotate the oracle, adjust bounds, or pause/upgrade after `initialize`.
- **Unused enum variant:** `JobStatus::Refunded` is declared in the enum but unused; all timeout and dispute resolutions finalize as `JobStatus::Slashed`.
- **Off-chain equivocation window:** `submit_delivery` does not compare its receipt against what the buyer actually received off-chain; buyers (or watchers) must detect mismatches and call `dispute_receipt` or `dispute_oracle` before `challenge_until`.
- **No frontend UI yet & not audited:** Interaction is via CLI/scripts/Soroban RPC. Testnet only — do not use with real funds.

---

## Roadmap

1. **Production x402 provider middleware:** Verify `job_id` state, funding, buyer/provider match, and `req_hash` on-chain before serving responses; persistent nonce storage and durable key management.
2. **Historical oracle price checks:** Query Reflector historical price API (`price(asset, timestamp)`) anchored to `delivered_at` to eliminate dispute-time volatility drift.
3. **Multi-asset & USDC support:** Support `ReflectorAsset::Stellar(Address)` feeds and USDC-denominated bonds/escrows.
4. **Watcher bot & buyer SDK:** Drop-in `fetch402()` client that negotiates HTTP `402`, opens escrow jobs, verifies receipts locally, and auto-files disputes.
5. **Reputation indexing & UI dashboard:** Read-only explorer showing live provider bond depth, settled/slashed history, and one-click dispute proofs.
6. **External security audit** before any mainnet deployment.

---

## License

[MIT](LICENSE)
