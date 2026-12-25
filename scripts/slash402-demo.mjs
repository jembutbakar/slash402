// Slash402 end-to-end demo on Stellar testnet.
//
// One command, no setup, no secrets:
//   npm run demo:slash402
//
// Creates three fresh testnet accounts via friendbot (buyer, honest provider,
// lying provider), uploads and deploys dist/slash402.wasm, initializes it with
// the native XLM SAC and the live Reflector SEP-40 testnet oracle, and runs:
//   Scene A (honest): quote + deliver real Reflector XLM price -> wait 10s
//                     challenge window -> settle_job.
//   Scene B (lying):  quote + deliver oracle price * 1.30 -> buyer calls
//                     dispute_oracle -> buyer refunded + provider bond slashed.
//
// Saves a full run log (no secret keys) to demo-run.json. Testnet only.
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import {
  rpc,
  Account,
  Keypair,
  Networks,
  TransactionBuilder,
  BASE_FEE,
  Operation,
  Contract,
  Address,
  Asset,
  nativeToScVal,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, "..");

const RPC_URL = process.env.STELLAR_RPC_URL ?? "https://soroban-testnet.stellar.org";
const PASSPHRASE = Networks.TESTNET;
const ORACLE_ID =
  process.env.REFLECTOR_ORACLE_ID ??
  "CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63";
const CHALLENGE_WINDOW_SEC = 10n;
const MAX_ORACLE_AGE_SEC = 3600n;
const ASSET_SYMBOL = "XLM";

const STROOPS_PER_XLM = 10_000_000n;
const BOND_AMOUNT = 5n * STROOPS_PER_XLM; // 5 XLM
const JOB_PRICE = 1n * STROOPS_PER_XLM; // 1 XLM
const SLASH_AMOUNT = 2n * STROOPS_PER_XLM; // 2 XLM
const MAX_DEV_BPS = 200; // 2.00%
const DEADLINE_OFFSET_SEC = 300n; // now + 300s

const server = new rpc.Server(RPC_URL);
const explorerTx = (hash) => `https://stellar.expert/explorer/testnet/tx/${hash}`;
const explorerContract = (id) => `https://stellar.expert/explorer/testnet/contract/${id}`;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------------------------------------------------------------------------
// Canonical signing bytes — must match contracts/slash402/src/lib.rs exactly
// ---------------------------------------------------------------------------

function writeI128BE(buf, offset, value) {
  const v = BigInt(value);
  const min = -(1n << 127n);
  const max = (1n << 127n) - 1n;
  if (v < min || v > max) {
    throw new RangeError(`i128 out of range: ${v}`);
  }
  const u = BigInt.asUintN(128, v);
  buf.writeBigUInt64BE(u >> 64n, offset);
  buf.writeBigUInt64BE(u & 0xffff_ffff_ffff_ffffn, offset + 8);
}

/**
 * Quote canonical bytes (89 bytes):
 *   "S402Q" || job_nonce u64 || price i128 || slash_amount i128
 *           || max_dev_bps u32 || deadline u64 || req_hash 32B
 */
function buildQuoteBytes({ jobNonce, price, slashAmount, maxDevBps, deadline, reqHash }) {
  if (reqHash.length !== 32) {
    throw new Error(`reqHash must be 32 bytes, got ${reqHash.length}`);
  }
  const buf = Buffer.alloc(89);
  buf.write("S402Q", 0, "ascii");
  buf.writeBigUInt64BE(BigInt(jobNonce), 5);
  writeI128BE(buf, 13, price);
  writeI128BE(buf, 29, slashAmount);
  buf.writeUInt32BE(maxDevBps, 45);
  buf.writeBigUInt64BE(BigInt(deadline), 49);
  reqHash.copy(buf, 57);
  return buf;
}

/**
 * Receipt canonical bytes (71 bytes):
 *   "S402R" || job_id u64 || quoted_oracle_price i128 || status_code u16
 *           || delivered_at u64 || resp_hash 32B
 * Note: contract ABI takes status_code as u32, but canonical bytes encode u16 BE.
 */
function buildReceiptBytes({ jobId, quotedOraclePrice, statusCode, deliveredAt, respHash }) {
  if (respHash.length !== 32) {
    throw new Error(`respHash must be 32 bytes, got ${respHash.length}`);
  }
  if (!Number.isInteger(statusCode) || statusCode < 0 || statusCode > 0xffff) {
    throw new RangeError(`statusCode must fit in u16: ${statusCode}`);
  }
  const buf = Buffer.alloc(71);
  buf.write("S402R", 0, "ascii");
  buf.writeBigUInt64BE(BigInt(jobId), 5);
  writeI128BE(buf, 13, quotedOraclePrice);
  buf.writeUInt16BE(statusCode, 29);
  buf.writeBigUInt64BE(BigInt(deliveredAt), 31);
  respHash.copy(buf, 39);
  return buf;
}

// ---------------------------------------------------------------------------
// Formatting / JSON helpers
// ---------------------------------------------------------------------------

function fmtXlm(stroops) {
  const v = BigInt(stroops);
  const sign = v < 0n ? "-" : "";
  const abs = v < 0n ? -v : v;
  const whole = abs / STROOPS_PER_XLM;
  const frac = (abs % STROOPS_PER_XLM).toString().padStart(7, "0");
  return `${sign}${whole}.${frac}`;
}

function fmtSignedXlm(stroops) {
  const v = BigInt(stroops);
  return `${v >= 0n ? "+" : ""}${fmtXlm(v)}`;
}

function jsonSafe(value) {
  if (typeof value === "bigint") return value.toString();
  if (Buffer.isBuffer(value) || value instanceof Uint8Array) {
    return Buffer.from(value).toString("hex");
  }
  if (Array.isArray(value)) return value.map(jsonSafe);
  if (value && typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      out[k] = jsonSafe(v);
    }
    return out;
  }
  return value;
}

function sha256(data) {
  return createHash("sha256").update(data).digest();
}

// ---------------------------------------------------------------------------
// Stellar RPC helpers
// ---------------------------------------------------------------------------

const txLog = [];
const feesPaid = new Map(); // publicKey -> bigint stroops

function recordFee(publicKey, feeStroops) {
  const prev = feesPaid.get(publicKey) ?? 0n;
  feesPaid.set(publicKey, prev + BigInt(feeStroops));
}

async function fund(kp, label) {
  const url = `https://friendbot.stellar.org/?addr=${kp.publicKey()}`;
  let lastErr;
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
      const body = await res.text();
      lastErr = new Error(
        `friendbot failed for ${label} (${kp.publicKey()}): HTTP ${res.status} ${body}`,
      );
      if (res.status < 500 && res.status !== 429) throw lastErr;
    } catch (err) {
      lastErr = err;
    }
    if (attempt < 3) {
      console.log(`   retrying friendbot for ${label} (attempt ${attempt + 1}/3)...`);
      await sleep(1500 * attempt);
    }
  }
  throw lastErr;
}

async function submit(sourceKp, operation, label, { pollMs = 1000, retryOnError = null } = {}) {
  const maxAttempts = retryOnError ? 4 : 1;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    const account = await server.getAccount(sourceKp.publicKey());
    const tx = new TransactionBuilder(account, {
      fee: BASE_FEE,
      networkPassphrase: PASSPHRASE,
    })
      .addOperation(operation)
      .setTimeout(60)
      .build();

    const sim = await server.simulateTransaction(tx);
    if (rpc.Api.isSimulationError(sim)) {
      if (retryOnError && attempt < maxAttempts && retryOnError(sim.error)) {
        console.log(`   ${label}: transient simulation error, waiting for next ledger...`);
        await sleep(3000);
        continue;
      }
      throw new Error(`${label} simulation failed: ${sim.error}`);
    }

    const prepared = rpc.assembleTransaction(tx, sim).build();
    prepared.sign(sourceKp);
    const sent = await server.sendTransaction(prepared);
    if (sent.status === "ERROR") {
      throw new Error(`${label} rejected: ${JSON.stringify(sent.errorResult)}`);
    }

    let result = await server.getTransaction(sent.hash);
    while (result.status === "NOT_FOUND") {
      await sleep(pollMs);
      result = await server.getTransaction(sent.hash);
    }
    if (result.status !== "SUCCESS") {
      throw new Error(
        `${label} failed on-chain: ${result.status} ${explorerTx(sent.hash)}`,
      );
    }

    const rawFee =
      typeof result.resultXdr?.feeCharged === "function"
        ? result.resultXdr.feeCharged()
        : result.resultXdr?.feeCharged;
    if (rawFee === undefined || rawFee === null) {
      throw new Error(`${label}: missing resultXdr.feeCharged`);
    }
    const feeCharged = BigInt(rawFee);
    recordFee(sourceKp.publicKey(), feeCharged);

    const entry = {
      label,
      hash: sent.hash,
      explorer: explorerTx(sent.hash),
      source: sourceKp.publicKey(),
      ledger: result.ledger,
      fee_charged_stroops: feeCharged.toString(),
    };
    txLog.push(entry);
    console.log(`  ${label}: ${sent.hash}`);
    console.log(`    ${entry.explorer} (ledger ${result.ledger}, fee ${fmtXlm(feeCharged)} XLM)`);
    return { hash: sent.hash, returnValue: result.returnValue, ledger: result.ledger, feeCharged };
  }
  throw new Error(`${label} exhausted retries`);
}

async function simulateRead(operation, sourcePublicKey) {
  const src = new Account(sourcePublicKey, "0");
  const tx = new TransactionBuilder(src, {
    fee: BASE_FEE,
    networkPassphrase: PASSPHRASE,
  })
    .addOperation(operation)
    .setTimeout(30)
    .build();
  const sim = await server.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) {
    throw new Error(`read simulation failed: ${sim.error}`);
  }
  if (!sim.result?.retval) {
    throw new Error("read simulation returned no retval");
  }
  return scValToNative(sim.result.retval);
}

async function getLedgerTimestamp() {
  const ledger = await server.getLatestLedger();
  return { sequence: ledger.sequence, timestamp: BigInt(ledger.closeTime) };
}

async function getBalance(xlmContract, address, readerPublicKey) {
  const val = await simulateRead(
    xlmContract.call("balance", new Address(address).toScVal()),
    readerPublicKey,
  );
  return BigInt(val);
}

async function readReflectorXlmPrice(readerPublicKey) {
  const oracle = new Contract(ORACLE_ID);
  const assetArg = xdr.ScVal.scvVec([
    xdr.ScVal.scvSymbol("Other"),
    xdr.ScVal.scvSymbol(ASSET_SYMBOL),
  ]);
  const [priceData, decimals, ledger] = await Promise.all([
    simulateRead(oracle.call("lastprice", assetArg), readerPublicKey),
    simulateRead(oracle.call("decimals"), readerPublicKey),
    getLedgerTimestamp(),
  ]);
  if (!priceData || priceData.price === undefined || priceData.timestamp === undefined) {
    throw new Error(`Reflector lastprice(Other(${ASSET_SYMBOL})) returned empty`);
  }
  const price = BigInt(priceData.price);
  const timestamp = BigInt(priceData.timestamp);
  const ageSec = ledger.timestamp - timestamp;
  if (price <= 0n) {
    throw new Error(`Reflector returned non-positive price: ${price}`);
  }
  if (ageSec < 0n || ageSec > MAX_ORACLE_AGE_SEC) {
    throw new Error(
      `Reflector price is stale/future: age=${ageSec}s (max ${MAX_ORACLE_AGE_SEC}s)`,
    );
  }
  return {
    asset: ASSET_SYMBOL,
    price,
    decimals: Number(decimals),
    timestamp,
    ledger_sequence: ledger.sequence,
    ledger_timestamp: ledger.timestamp,
    age_sec: ageSec,
    human_price: formatScaledDecimal(price, Number(decimals)),
  };
}

function formatScaledDecimal(value, decimals) {
  const s = value.toString().padStart(decimals + 1, "0");
  const intPart = s.slice(0, s.length - decimals);
  const fracPart = s.slice(s.length - decimals).replace(/0+$/, "") || "0";
  return `${intPart}.${fracPart}`;
}

async function snapshotBalances(xlmContract, slashContract, addresses, readerPublicKey) {
  const [buyer, honestProvider, lyingProvider, contract] = await Promise.all([
    getBalance(xlmContract, addresses.buyer, readerPublicKey),
    getBalance(xlmContract, addresses.honestProvider, readerPublicKey),
    getBalance(xlmContract, addresses.lyingProvider, readerPublicKey),
    getBalance(xlmContract, addresses.contract, readerPublicKey),
  ]);
  const fees = {
    buyer: feesPaid.get(addresses.buyer) ?? 0n,
    honestProvider: feesPaid.get(addresses.honestProvider) ?? 0n,
    lyingProvider: feesPaid.get(addresses.lyingProvider) ?? 0n,
  };
  let honestBond = null;
  let lyingBond = null;
  try {
    honestBond = jsonSafe(
      await simulateRead(
        slashContract.call("bond_of", new Address(addresses.honestProvider).toScVal()),
        readerPublicKey,
      ),
    );
  } catch {
    honestBond = null;
  }
  try {
    lyingBond = jsonSafe(
      await simulateRead(
        slashContract.call("bond_of", new Address(addresses.lyingProvider).toScVal()),
        readerPublicKey,
      ),
    );
  } catch {
    lyingBond = null;
  }
  return {
    wallets: { buyer, honestProvider, lyingProvider, contract },
    fees,
    bonds: { honestProvider: honestBond, lyingProvider: lyingBond },
  };
}

function computeDeltas(before, after) {
  const result = {};
  for (const role of ["buyer", "honestProvider", "lyingProvider"]) {
    const rawDelta = after.wallets[role] - before.wallets[role];
    const feeDelta = after.fees[role] - before.fees[role];
    const protocolDelta = rawDelta + feeDelta;
    result[role] = {
      before_stroops: before.wallets[role].toString(),
      after_stroops: after.wallets[role].toString(),
      before_xlm: fmtXlm(before.wallets[role]),
      after_xlm: fmtXlm(after.wallets[role]),
      raw_delta_stroops: rawDelta.toString(),
      raw_delta_xlm: fmtSignedXlm(rawDelta),
      fees_paid_stroops: feeDelta.toString(),
      fees_paid_xlm: fmtXlm(feeDelta),
      protocol_delta_stroops: protocolDelta.toString(),
      protocol_delta_xlm: fmtSignedXlm(protocolDelta),
    };
  }
  const cDelta = after.wallets.contract - before.wallets.contract;
  result.contract = {
    before_stroops: before.wallets.contract.toString(),
    after_stroops: after.wallets.contract.toString(),
    before_xlm: fmtXlm(before.wallets.contract),
    after_xlm: fmtXlm(after.wallets.contract),
    raw_delta_stroops: cDelta.toString(),
    raw_delta_xlm: fmtSignedXlm(cDelta),
  };
  return result;
}

function printDeltas(title, deltas, roles) {
  console.log(`   Balances (${title}):`);
  for (const role of roles) {
    const d = deltas[role];
    if (role === "contract") {
      console.log(
        `     contract:       ${d.before_xlm} -> ${d.after_xlm} XLM (delta ${d.raw_delta_xlm} XLM)`,
      );
    } else {
      console.log(
        `     ${role.padEnd(14)} ${d.before_xlm} -> ${d.after_xlm} XLM ` +
          `(net ${d.protocol_delta_xlm} XLM, gas -${d.fees_paid_xlm} XLM, raw ${d.raw_delta_xlm} XLM)`,
      );
    }
  }
}

async function waitPastTimestamp(targetTs, label) {
  while (true) {
    const ledger = await getLedgerTimestamp();
    if (ledger.timestamp > targetTs) {
      console.log(
        `   ${label}: ledger ${ledger.sequence} closeTime=${ledger.timestamp} > challenge_until=${targetTs}`,
      );
      return ledger;
    }
    const remaining = targetTs - ledger.timestamp + 1n;
    console.log(
      `   waiting for challenge window (${remaining}s left; ledger=${ledger.timestamp}, challenge_until=${targetTs})...`,
    );
    await sleep(2500);
  }
}

function serializeBalanceSnapshot(snap) {
  return {
    wallets_stroops: {
      buyer: snap.wallets.buyer.toString(),
      honestProvider: snap.wallets.honestProvider.toString(),
      lyingProvider: snap.wallets.lyingProvider.toString(),
      contract: snap.wallets.contract.toString(),
    },
    wallets_xlm: {
      buyer: fmtXlm(snap.wallets.buyer),
      honestProvider: fmtXlm(snap.wallets.honestProvider),
      lyingProvider: fmtXlm(snap.wallets.lyingProvider),
      contract: fmtXlm(snap.wallets.contract),
    },
    bonds: snap.bonds,
  };
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

async function main() {
  const wasmPath = resolve(ROOT, "dist/slash402.wasm");
  if (!existsSync(wasmPath)) {
    throw new Error(`slash402.wasm not found at ${wasmPath}`);
  }
  const wasm = readFileSync(wasmPath);
  const wasmSha256 = sha256(wasm).toString("hex");
  const xlmSac = Asset.native().contractId(PASSPHRASE);
  const xlmContract = new Contract(xlmSac);

  console.log("=== Slash402 Testnet End-to-End Demo ===");
  console.log(`RPC:      ${RPC_URL}`);
  console.log(`XLM SAC:  ${xlmSac}`);
  console.log(`Oracle:   ${ORACLE_ID}`);
  console.log(`Config:   challenge_window_sec=${CHALLENGE_WINDOW_SEC}, max_oracle_age_sec=${MAX_ORACLE_AGE_SEC}`);
  console.log(`WASM:     dist/slash402.wasm (${wasm.length} bytes, sha256=${wasmSha256.slice(0, 16)}...)`);

  console.log("\n1) Creating & funding 3 fresh testnet accounts via friendbot...");
  const buyer = Keypair.random();
  const honestProvider = Keypair.random();
  const lyingProvider = Keypair.random();
  // Separate Ed25519 signing keys bound in each provider's on-chain Bond record.
  const honestSigningKey = Keypair.random();
  const lyingSigningKey = Keypair.random();

  await Promise.all([
    fund(buyer, "buyer"),
    fund(honestProvider, "honestProvider"),
    fund(lyingProvider, "lyingProvider"),
  ]);
  console.log(`   buyer:            ${buyer.publicKey()}`);
  console.log(`   honestProvider:   ${honestProvider.publicKey()}`);
  console.log(`     ed25519_pk:     ${Buffer.from(honestSigningKey.rawPublicKey()).toString("hex")}`);
  console.log(`   lyingProvider:    ${lyingProvider.publicKey()}`);
  console.log(`     ed25519_pk:     ${Buffer.from(lyingSigningKey.rawPublicKey()).toString("hex")}`);

  console.log("\n2) Uploading + deploying dist/slash402.wasm...");
  await submit(buyer, Operation.uploadContractWasm({ wasm }), "upload wasm");
  const { returnValue: deployed } = await submit(
    buyer,
    Operation.createCustomContract({
      address: new Address(buyer.publicKey()),
      wasmHash: sha256(wasm),
      salt: randomBytes(32),
    }),
    "deploy slash402",
  );
  const contractId = Address.fromScVal(deployed).toString();
  const contract = new Contract(contractId);
  console.log(`   contract: ${contractId}`);
  console.log(`   explorer: ${explorerContract(contractId)}`);

  console.log("\n3) Initializing Slash402 contract...");
  await submit(
    buyer,
    contract.call(
      "initialize",
      new Address(buyer.publicKey()).toScVal(),
      new Address(xlmSac).toScVal(),
      new Address(ORACLE_ID).toScVal(),
      nativeToScVal(CHALLENGE_WINDOW_SEC, { type: "u64" }),
      nativeToScVal(MAX_ORACLE_AGE_SEC, { type: "u64" }),
    ),
    "initialize",
  );

  const addresses = {
    buyer: buyer.publicKey(),
    honestProvider: honestProvider.publicKey(),
    lyingProvider: lyingProvider.publicKey(),
    contract: contractId,
  };

  console.log("\n4) Reading live Reflector SEP-40 XLM price via simulation...");
  const oracleA = await readReflectorXlmPrice(buyer.publicKey());
  console.log(
    `   XLM/USD = ${oracleA.human_price} (raw=${oracleA.price}, decimals=${oracleA.decimals}, ` +
      `ts=${oracleA.timestamp}, age=${oracleA.age_sec}s)`,
  );

  const balancesStart = await snapshotBalances(xlmContract, contract, addresses, buyer.publicKey());

  // =========================================================================
  // Scene A — Honest provider delivers real Reflector price, settles cleanly
  // =========================================================================
  console.log("\n5) Scene A (HONEST): bond 5 XLM -> open_job 1 XLM/2 XLM slash -> honest receipt -> wait 10s -> settle_job");
  const sceneABefore = balancesStart;

  const sceneADeposit = await submit(
    honestProvider,
    contract.call(
      "deposit_bond",
      new Address(honestProvider.publicKey()).toScVal(),
      xdr.ScVal.scvBytes(honestSigningKey.rawPublicKey()),
      nativeToScVal(BOND_AMOUNT, { type: "i128" }),
    ),
    "sceneA deposit_bond (5 XLM)",
  );

  const ledgerA = await getLedgerTimestamp();
  const nonceA = 1n;
  const deadlineA = ledgerA.timestamp + DEADLINE_OFFSET_SEC;
  const reqHashA = sha256(`slash402:demo:sceneA:${contractId}:${nonceA}`);
  const quoteBytesA = buildQuoteBytes({
    jobNonce: nonceA,
    price: JOB_PRICE,
    slashAmount: SLASH_AMOUNT,
    maxDevBps: MAX_DEV_BPS,
    deadline: deadlineA,
    reqHash: reqHashA,
  });
  const quoteSigA = honestSigningKey.sign(quoteBytesA);

  const sceneAOpen = await submit(
    buyer,
    contract.call(
      "open_job",
      new Address(buyer.publicKey()).toScVal(),
      new Address(honestProvider.publicKey()).toScVal(),
      xdr.ScVal.scvSymbol(ASSET_SYMBOL),
      nativeToScVal(JOB_PRICE, { type: "i128" }),
      nativeToScVal(SLASH_AMOUNT, { type: "i128" }),
      nativeToScVal(MAX_DEV_BPS, { type: "u32" }),
      nativeToScVal(deadlineA, { type: "u64" }),
      nativeToScVal(nonceA, { type: "u64" }),
      xdr.ScVal.scvBytes(reqHashA),
      xdr.ScVal.scvBytes(quoteSigA),
    ),
    "sceneA open_job",
  );
  const jobIdA = BigInt(scValToNative(sceneAOpen.returnValue));
  console.log(`   job_id: ${jobIdA}`);

  const deliveredAtA = (await getLedgerTimestamp()).timestamp;
  const respPayloadA = JSON.stringify({
    scene: "A",
    asset: ASSET_SYMBOL,
    price: oracleA.price.toString(),
    decimals: oracleA.decimals,
    oracle_ts: oracleA.timestamp.toString(),
  });
  const respHashA = sha256(respPayloadA);
  const receiptBytesA = buildReceiptBytes({
    jobId: jobIdA,
    quotedOraclePrice: oracleA.price,
    statusCode: 200,
    deliveredAt: deliveredAtA,
    respHash: respHashA,
  });
  const receiptSigA = honestSigningKey.sign(receiptBytesA);

  const sceneADeliver = await submit(
    honestProvider,
    contract.call(
      "submit_delivery",
      new Address(honestProvider.publicKey()).toScVal(),
      nativeToScVal(jobIdA, { type: "u64" }),
      nativeToScVal(oracleA.price, { type: "i128" }),
      nativeToScVal(200, { type: "u32" }),
      nativeToScVal(deliveredAtA, { type: "u64" }),
      xdr.ScVal.scvBytes(respHashA),
      xdr.ScVal.scvBytes(receiptSigA),
    ),
    "sceneA submit_delivery (real price)",
  );

  const jobADelivered = await simulateRead(
    contract.call("job", nativeToScVal(jobIdA, { type: "u64" })),
    buyer.publicKey(),
  );
  const challengeUntilA = BigInt(jobADelivered.challenge_until);
  await waitPastTimestamp(challengeUntilA, "sceneA ready");

  const sceneASettle = await submit(
    buyer,
    contract.call("settle_job", nativeToScVal(jobIdA, { type: "u64" })),
    "sceneA settle_job",
    {
      retryOnError: (err) =>
        err.includes("Error(Contract, #13)") || err.includes("ChallengeWindowActive"),
    },
  );

  const [jobAAfter, sceneAAfter] = await Promise.all([
    simulateRead(contract.call("job", nativeToScVal(jobIdA, { type: "u64" })), buyer.publicKey()),
    snapshotBalances(xlmContract, contract, addresses, buyer.publicKey()),
  ]);
  const sceneADeltas = computeDeltas(sceneABefore, sceneAAfter);
  const statusA = Array.isArray(jobAAfter.status) ? jobAAfter.status[0] : jobAAfter.status;
  console.log(`   job ${jobIdA} status: ${statusA}`);
  console.log(
    `   honest bond after: staked=${fmtXlm(sceneAAfter.bonds.honestProvider.staked)} XLM, ` +
      `locked=${fmtXlm(sceneAAfter.bonds.honestProvider.locked)} XLM`,
  );
  printDeltas("Scene A", sceneADeltas, ["buyer", "honestProvider", "contract"]);

  // =========================================================================
  // Scene B — Lying provider quotes 1.30x oracle price, gets slashed
  // =========================================================================
  console.log("\n6) Scene B (LYING): bond 5 XLM -> open_job -> lying receipt (oracle * 1.30) -> dispute_oracle");
  const sceneBBefore = sceneAAfter;

  const sceneBDeposit = await submit(
    lyingProvider,
    contract.call(
      "deposit_bond",
      new Address(lyingProvider.publicKey()).toScVal(),
      xdr.ScVal.scvBytes(lyingSigningKey.rawPublicKey()),
      nativeToScVal(BOND_AMOUNT, { type: "i128" }),
    ),
    "sceneB deposit_bond (5 XLM)",
  );

  const [oracleB, ledgerB] = await Promise.all([
    readReflectorXlmPrice(buyer.publicKey()),
    getLedgerTimestamp(),
  ]);
  const lyingPrice = (oracleB.price * 130n) / 100n;
  console.log(
    `   real oracle=${oracleB.price} (${oracleB.human_price}), lying quote=${lyingPrice} ` +
      `(${formatScaledDecimal(lyingPrice, oracleB.decimals)}, +3000 bps > max_dev_bps=${MAX_DEV_BPS})`,
  );

  const nonceB = 2n;
  const deadlineB = ledgerB.timestamp + DEADLINE_OFFSET_SEC;
  const reqHashB = sha256(`slash402:demo:sceneB:${contractId}:${nonceB}`);
  const quoteBytesB = buildQuoteBytes({
    jobNonce: nonceB,
    price: JOB_PRICE,
    slashAmount: SLASH_AMOUNT,
    maxDevBps: MAX_DEV_BPS,
    deadline: deadlineB,
    reqHash: reqHashB,
  });
  const quoteSigB = lyingSigningKey.sign(quoteBytesB);

  const sceneBOpen = await submit(
    buyer,
    contract.call(
      "open_job",
      new Address(buyer.publicKey()).toScVal(),
      new Address(lyingProvider.publicKey()).toScVal(),
      xdr.ScVal.scvSymbol(ASSET_SYMBOL),
      nativeToScVal(JOB_PRICE, { type: "i128" }),
      nativeToScVal(SLASH_AMOUNT, { type: "i128" }),
      nativeToScVal(MAX_DEV_BPS, { type: "u32" }),
      nativeToScVal(deadlineB, { type: "u64" }),
      nativeToScVal(nonceB, { type: "u64" }),
      xdr.ScVal.scvBytes(reqHashB),
      xdr.ScVal.scvBytes(quoteSigB),
    ),
    "sceneB open_job",
  );
  const jobIdB = BigInt(scValToNative(sceneBOpen.returnValue));
  console.log(`   job_id: ${jobIdB}`);

  // Pre-sign receipt right before submitting so dispute_oracle fires immediately
  // inside the 10-second challenge window.
  const deliveredAtB = (await getLedgerTimestamp()).timestamp;
  const respPayloadB = JSON.stringify({
    scene: "B",
    asset: ASSET_SYMBOL,
    price: lyingPrice.toString(),
    decimals: oracleB.decimals,
    oracle_ts: oracleB.timestamp.toString(),
  });
  const respHashB = sha256(respPayloadB);
  const receiptBytesB = buildReceiptBytes({
    jobId: jobIdB,
    quotedOraclePrice: lyingPrice,
    statusCode: 200,
    deliveredAt: deliveredAtB,
    respHash: respHashB,
  });
  const receiptSigB = lyingSigningKey.sign(receiptBytesB);

  const sceneBDeliver = await submit(
    lyingProvider,
    contract.call(
      "submit_delivery",
      new Address(lyingProvider.publicKey()).toScVal(),
      nativeToScVal(jobIdB, { type: "u64" }),
      nativeToScVal(lyingPrice, { type: "i128" }),
      nativeToScVal(200, { type: "u32" }),
      nativeToScVal(deliveredAtB, { type: "u64" }),
      xdr.ScVal.scvBytes(respHashB),
      xdr.ScVal.scvBytes(receiptSigB),
    ),
    "sceneB submit_delivery (oracle * 1.30)",
    { pollMs: 750 },
  );

  // Call dispute_oracle immediately while within the 10s challenge window.
  const sceneBDispute = await submit(
    buyer,
    contract.call(
      "dispute_oracle",
      nativeToScVal(jobIdB, { type: "u64" }),
      nativeToScVal(lyingPrice, { type: "i128" }),
      nativeToScVal(200, { type: "u32" }),
      nativeToScVal(deliveredAtB, { type: "u64" }),
      xdr.ScVal.scvBytes(respHashB),
      xdr.ScVal.scvBytes(receiptSigB),
    ),
    "sceneB dispute_oracle (slash + refund)",
    { pollMs: 750 },
  );

  const [jobBAfter, sceneBAfter] = await Promise.all([
    simulateRead(contract.call("job", nativeToScVal(jobIdB, { type: "u64" })), buyer.publicKey()),
    snapshotBalances(xlmContract, contract, addresses, buyer.publicKey()),
  ]);
  const sceneBDeltas = computeDeltas(sceneBBefore, sceneBAfter);
  const overallDeltas = computeDeltas(balancesStart, sceneBAfter);

  const statusB = Array.isArray(jobBAfter.status) ? jobBAfter.status[0] : jobBAfter.status;
  console.log(`   job ${jobIdB} status: ${statusB}`);
  console.log(
    `   lying bond after: staked=${fmtXlm(sceneBAfter.bonds.lyingProvider.staked)} XLM, ` +
      `locked=${fmtXlm(sceneBAfter.bonds.lyingProvider.locked)} XLM (2.0000000 XLM slashed)`,
  );
  printDeltas("Scene B", sceneBDeltas, ["buyer", "lyingProvider", "contract"]);

  console.log("\n=== Overall Balances (Start -> End) ===");
  printDeltas("Overall", overallDeltas, ["buyer", "honestProvider", "lyingProvider", "contract"]);

  // Build demo-run.json (public keys only, never secret keys).
  const runLog = {
    timestamp: new Date().toISOString(),
    network: "testnet",
    rpc_url: RPC_URL,
    wasm: {
      path: "dist/slash402.wasm",
      bytes: wasm.length,
      sha256: wasmSha256,
    },
    contract_id: contractId,
    contract_explorer: explorerContract(contractId),
    xlm_sac: xlmSac,
    oracle_id: ORACLE_ID,
    config: {
      challenge_window_sec: Number(CHALLENGE_WINDOW_SEC),
      max_oracle_age_sec: Number(MAX_ORACLE_AGE_SEC),
      asset: ASSET_SYMBOL,
      bond_amount_stroops: BOND_AMOUNT.toString(),
      job_price_stroops: JOB_PRICE.toString(),
      slash_amount_stroops: SLASH_AMOUNT.toString(),
      max_dev_bps: MAX_DEV_BPS,
      deadline_offset_sec: Number(DEADLINE_OFFSET_SEC),
    },
    accounts: {
      buyer: buyer.publicKey(),
      honest_provider: {
        address: honestProvider.publicKey(),
        ed25519_pk: Buffer.from(honestSigningKey.rawPublicKey()).toString("hex"),
      },
      lying_provider: {
        address: lyingProvider.publicKey(),
        ed25519_pk: Buffer.from(lyingSigningKey.rawPublicKey()).toString("hex"),
      },
    },
    scene_a_honest: {
      job_id: jobIdA.toString(),
      job_nonce: nonceA.toString(),
      deadline: deadlineA.toString(),
      oracle_snapshot: jsonSafe(oracleA),
      quoted_oracle_price: oracleA.price.toString(),
      req_hash: reqHashA.toString("hex"),
      resp_hash: respHashA.toString("hex"),
      challenge_until: challengeUntilA.toString(),
      txs: {
        deposit_bond: { hash: sceneADeposit.hash, explorer: explorerTx(sceneADeposit.hash) },
        open_job: { hash: sceneAOpen.hash, explorer: explorerTx(sceneAOpen.hash) },
        submit_delivery: { hash: sceneADeliver.hash, explorer: explorerTx(sceneADeliver.hash) },
        settle_job: { hash: sceneASettle.hash, explorer: explorerTx(sceneASettle.hash) },
      },
      final_job: jsonSafe(jobAAfter),
      balances_before: serializeBalanceSnapshot(sceneABefore),
      balances_after: serializeBalanceSnapshot(sceneAAfter),
      deltas: sceneADeltas,
    },
    scene_b_lying: {
      job_id: jobIdB.toString(),
      job_nonce: nonceB.toString(),
      deadline: deadlineB.toString(),
      oracle_snapshot: jsonSafe(oracleB),
      quoted_oracle_price: lyingPrice.toString(),
      deviation_bps: 3000,
      req_hash: reqHashB.toString("hex"),
      resp_hash: respHashB.toString("hex"),
      txs: {
        deposit_bond: { hash: sceneBDeposit.hash, explorer: explorerTx(sceneBDeposit.hash) },
        open_job: { hash: sceneBOpen.hash, explorer: explorerTx(sceneBOpen.hash) },
        submit_delivery: { hash: sceneBDeliver.hash, explorer: explorerTx(sceneBDeliver.hash) },
        dispute_oracle: { hash: sceneBDispute.hash, explorer: explorerTx(sceneBDispute.hash) },
      },
      final_job: jsonSafe(jobBAfter),
      balances_before: serializeBalanceSnapshot(sceneBBefore),
      balances_after: serializeBalanceSnapshot(sceneBAfter),
      deltas: sceneBDeltas,
    },
    balances_start: serializeBalanceSnapshot(balancesStart),
    balances_end: serializeBalanceSnapshot(sceneBAfter),
    overall_deltas: overallDeltas,
    transactions: txLog,
  };

  const outPath = resolve(ROOT, "demo-run.json");
  writeFileSync(outPath, JSON.stringify(runLog, null, 2) + "\n");
  console.log(`\nSaved full run log to ${outPath}`);
  console.log(`Contract:      ${contractId}`);
  console.log(`Scene A tx:    ${sceneASettle.hash} (${explorerTx(sceneASettle.hash)})`);
  console.log(`Scene B tx:    ${sceneBDispute.hash} (${explorerTx(sceneBDispute.hash)})`);
}

main().catch((err) => {
  console.error("SLASH402 DEMO FAILED:", err?.stack ?? err?.message ?? err);
  process.exit(1);
});
