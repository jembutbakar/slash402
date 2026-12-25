# Slash402 — DoraHacks Submission Package

> Copy-paste fields for **Stellar Hacks: Full Orbit** (`https://dorahacks.io/hackathon/stellar-hacks-full-orbit`).
> Replace `<GITHUB_REPO_URL>` after pushing publicly. Do not include secrets.

---

## DoraHacks Copy-Paste Fields

### Project Name
```text
Slash402
```

### Tagline
```text
AI can sell. It cannot lie. Bonded optimistic x402 escrow with Reflector SEP-40 oracle slashing on Stellar Soroban.
```

### Description
```text
AI can sell. It cannot lie.

HTTP 402 (x402) lets AI agents pay for API calls, but it does not stop a provider from timing out, returning HTTP 500, delivering late, or fabricating data. Slash402 fixes that on Stellar Soroban with bonded optimistic escrow and cryptographically provable slashing backed by the live Reflector SEP-40 price oracle.

How it works:
1. A provider stakes collateral in XLM (or any Soroban token) and binds an Ed25519 signing key (`deposit_bond`). Key rotation is blocked while any bond is locked.
2. On an unpaid HTTP 402 request, the provider returns a canonical Ed25519-signed quote ("S402Q" || nonce || price || slash_amount || max_dev_bps || deadline || req_hash).
3. The buyer calls `open_job`, escrowing the payment and locking `slash_amount` from the provider's bond while recording `UsedNonce(provider, job_nonce)` against replay.
4. On delivery, the provider submits a signed receipt ("S402R" || job_id || quoted_oracle_price || status_code || delivered_at || resp_hash), starting a challenge window.
5. After `challenge_until`, anyone can call `settle_job` to unlock the bond and pay the provider. Before finality, anyone can trigger one of three slash paths to refund the buyer AND pay the slashed bond to the buyer:
   - `claim_timeout`: job stayed Open past deadline (`Timeout`).
   - `dispute_receipt`: provider-signed receipt shows HTTP status >= 400 (`BadStatus`) or `delivered_at > deadline` (`LateDelivery`).
   - `dispute_oracle`: signed receipt's `quoted_oracle_price` deviates from fresh Reflector SEP-40 `lastprice` by more than `max_dev_bps` (`OracleDeviation`), checked with exact overflow-free 256-bit arithmetic (`mul_wide_u128`).

Live Testnet Proof (run `2026-12-25T15:21:45.857Z`):
- Contract ID: CA3CV6JITZRWEXV7I6VPOSDMCRSX7MQ4LEOO5T32LTCLW4ELTR3KVNKG
- Reflector SEP-40 Oracle: CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63
- Scene A (Honest settle, live XLM/USD 0.11790884987304, job 1 -> Settled):
  https://stellar.expert/explorer/testnet/tx/65ed67a367769afbc0e8b3f1918a5a85539c41852ad16ac40c9c82b7a0f27c35
- Scene B (Lying 1.30x oracle quote = +3000 bps > 200 bps max, job 2 -> Slashed, buyer refunded 1 XLM + slashed 2 XLM):
  https://stellar.expert/explorer/testnet/tx/2286fe23b005d87229139688c7be1bb90e971d45f53ec0640b954e6b2dacd7c2

Verify it yourself in one command (no wallet or secrets required):
  npm install && npm run demo:slash402

Rust unit tests:
  cargo test (11/11 passing — happy settle, premature settle guard, timeout slash, bad status & late receipt slashes, oracle deviation boundary, stale/missing/future oracle guard, bond lock/underflow, replay & key rotation lock, invalid signature rejection, extreme i128 deviation math).

Honest limitations: the bundled HTTP 402 server (`scripts/slash402-server.mjs`) is demo-grade (does not verify `x-slash402-job` on-chain yet, ephemeral keypair by default); `dispute_oracle` reads current Reflector `lastprice` rather than historical price at `delivered_at`; single token per deployment and `Asset::Other(Symbol)` only; immutable config (no pause/upgrade); `JobStatus::Refunded` enum variant is unused; no frontend UI yet; unaudited, testnet only.
```

### Tech Stack
```text
Rust, Soroban (soroban-sdk 30.1.0), Stellar Testnet, Reflector SEP-40 Price Oracle, Ed25519 signatures, Node.js (v24 / @stellar/stellar-sdk 17.5), node:http (HTTP 402 demo server)
```

### Repository URL
```text
<GITHUB_REPO_URL>
```
*(Placeholder — e.g. `https://github.com/Kuriare7Rz/slash402` once created and pushed.)*

### Demo Transaction Links (Stellar Testnet)
- **Contract Explorer:** `https://stellar.expert/explorer/testnet/contract/CA3CV6JITZRWEXV7I6VPOSDMCRSX7MQ4LEOO5T32LTCLW4ELTR3KVNKG`
- **Scene A — Honest `settle_job` (Job 1 → `Settled`):** `https://stellar.expert/explorer/testnet/tx/65ed67a367769afbc0e8b3f1918a5a85539c41852ad16ac40c9c82b7a0f27c35`
- **Scene B — Lying `dispute_oracle` (Job 2 → `Slashed`, refund + 2 XLM slash):** `https://stellar.expert/explorer/testnet/tx/2286fe23b005d87229139688c7be1bb90e971d45f53ec0640b954e6b2dacd7c2`
- **Upload WASM:** `https://stellar.expert/explorer/testnet/tx/b075ddad54f2541e7e7a792f1dd2364b87091f4a78250a31da1696e2ea262649`
- **Deploy Contract:** `https://stellar.expert/explorer/testnet/tx/3a29c0a35652728706fe7beb366952476021dde5bb291e8cfb54733cf8d8b6dd`
- **Initialize:** `https://stellar.expert/explorer/testnet/tx/8c44ed951f032de03d7630c7316163990ba4308ef0030d2c66ade0d33f569b31`
- **Scene A `deposit_bond`:** `https://stellar.expert/explorer/testnet/tx/65a3583a3a62681a12ea0546d0f42ac0feaa562ad5829a4a9913cbeee1cf53a3`
- **Scene A `open_job`:** `https://stellar.expert/explorer/testnet/tx/7998bdc15aac6d940ca44cce21f1f2c96e32e2d7e12411e8da685f1719bb2947`
- **Scene A `submit_delivery`:** `https://stellar.expert/explorer/testnet/tx/6ab8d48ac3dbf566a791db28a325f6ec115ab960c2261faace80af80e549cb44`
- **Scene B `deposit_bond`:** `https://stellar.expert/explorer/testnet/tx/f1455a2cc9fcfdda0873503e92a958b803731e9474c1ef676f03d5e322a537db`
- **Scene B `open_job`:** `https://stellar.expert/explorer/testnet/tx/49e05589e908467e4450d193f0decacad512b7b94b7e57ebff12fc968bf9f42e`
- **Scene B `submit_delivery`:** `https://stellar.expert/explorer/testnet/tx/6396e9b6cde7fc71087c7ea94519fbb7d5d580c5805d7393d3db47994123fe94`

---

## 2-Minute Video Script (Storyboard)

Total runtime: **~2:00** (record terminal + Stellar Expert side-by-side).

### 1. Hook (0:00 – 0:15)
- **Visual:** Title card or terminal banner: `Slash402 — AI can sell. It cannot lie.`
- **Voiceover:**
  > "AI agents can now sell APIs over HTTP 402 — pay per request, settle in seconds. But HTTP 402 only solves payment. What happens when an AI agent takes your money and lies? Slash402 puts a bonded Soroban escrow and a live Reflector oracle behind every response."

### 2. Setup (0:15 – 0:40)
- **Visual:** Run `npm run demo:slash402` in terminal (or step through `demo-output.txt`). Show lines 1–4: 3 fresh friendbot accounts, WASM upload/deploy/init, live Reflector XLM/USD price read.
- **Voiceover:**
  > "One command — no wallet, no secrets. We create three fresh Stellar testnet accounts: a buyer, an honest provider, and a lying provider. We deploy Slash402, initialize it with native XLM and the live Reflector SEP-40 oracle, and read XLM/USD right off testnet: about 0.1179 dollars."

### 3. Honest Settle (0:40 – 1:05)
- **Visual:** Terminal Scene A output (`deposit_bond` → `open_job` → `submit_delivery` → 10s challenge window → `settle_job`), then open `settle_job` tx on Stellar Expert.
- **Voiceover:**
  > "First, the honest provider stakes a 5 XLM bond tied to its Ed25519 key. The buyer opens a 1 XLM job with a 2 XLM slash penalty and a 2 percent oracle tolerance. The provider signs and delivers the real Reflector price. After the 10-second challenge window passes with no dispute, settlement pays the provider 1 XLM and unlocks its 5 XLM bond. Clean, permissionless, pennies in fees."

### 4. Lying Slash (1:05 – 1:35)
- **Visual:** Terminal Scene B output (quote `0.1533` = `+3000 bps` vs `200 bps` max → `dispute_oracle` → `Job 2 status: Slashed`, bond `5 -> 3 XLM`, buyer net `+2.0 XLM`). Open `dispute_oracle` tx on Stellar Expert.
- **Voiceover:**
  > "Now the lying provider stakes 5 XLM, takes the job, and signs a fabricated price — 30 percent above Reflector, fifteen times past the 2 percent bound. Inside the challenge window, the buyer calls `dispute_oracle` with the provider's own signed receipt. Slash402 verifies the signature, checks Reflector's fresh price using exact 256-bit math, refunds the buyer's 1 XLM, and slashes 2 XLM from the liar's bond straight to the buyer."

### 5. Why It Works (1:35 – 1:50)
- **Visual:** Quick flash of `README.md` 3-slash-paths table + `cargo test` (`11 passed`).
- **Voiceover:**
  > "It covers all three failure modes: timeouts, HTTP 4xx/5xx or late receipts, and oracle-verifiable lies — with domain-separated signatures, nonce anti-replay, stale-oracle guards, and key-rotation locks. Stellar makes this viable for micropayments because finality takes 5 seconds and every dispute costs a fraction of a cent."

### 6. Close (1:50 – 2:00)
- **Visual:** Final terminal summary showing contract ID, explorer links, and `npm install && npm run demo:slash402`.
- **Voiceover:**
  > "Every hash is live on Stellar testnet, and anyone can reproduce the entire demo in one command. Slash402 — AI can sell. It cannot lie."
