// Minimal HTTP 402 demo server for Slash402 (node:http, zero extra deps).
//
// DEMO-GRADE ONLY — NOT PRODUCTION SAFE:
// - Does NOT verify on-chain that x-slash402-job exists, is Open, is funded,
//   targets this provider, matches the issued quote, or wasn't already served.
// - Generates an ephemeral Ed25519 keypair unless PROVIDER_SECRET is supplied.
// - Stores no persistent nonce/quote state (in-memory nonce counter only).
// - Optionally allows DEMO_QUOTE_PRICE_OVERRIDE for manual testing only.
//
// Usage:
//   node scripts/slash402-server.mjs
//   curl -i http://127.0.0.1:4020/price/xlm
//   curl -i -H "x-slash402-job: 1" http://127.0.0.1:4020/price/xlm
import http from "node:http";
import { createHash } from "node:crypto";
import {
  rpc,
  Account,
  Keypair,
  Networks,
  TransactionBuilder,
  BASE_FEE,
  Contract,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";

const HOST = process.env.HOST ?? "127.0.0.1";
const PORT = Number(process.env.PORT ?? 4020);
const RPC_URL = process.env.STELLAR_RPC_URL ?? "https://soroban-testnet.stellar.org";
const ORACLE_ID =
  process.env.REFLECTOR_ORACLE_ID ??
  "CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63";

const QUOTE_PRICE = 10_000_000n; // 1 XLM in stroops
const SLASH_AMOUNT = 20_000_000n; // 2 XLM in stroops
const MAX_DEV_BPS = 200; // 2.00%
const DEADLINE_SEC = 300n;

// Demo provider identity + Ed25519 signing key.
// If PROVIDER_SECRET is set, that Stellar keypair signs quotes & receipts;
// otherwise an ephemeral keypair is created for this process lifetime.
const providerKp = process.env.PROVIDER_SECRET
  ? Keypair.fromSecret(process.env.PROVIDER_SECRET)
  : Keypair.random();
const providerAddress = process.env.PROVIDER_ADDRESS ?? providerKp.publicKey();
const ed25519PkHex = Buffer.from(providerKp.rawPublicKey()).toString("hex");

const soroban = new rpc.Server(RPC_URL);
let nextNonce = BigInt(process.env.INITIAL_JOB_NONCE ?? "1");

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

// Matches contracts/slash402/src/lib.rs build_quote_bytes (89 bytes BE).
function buildQuoteBytes({ jobNonce, price, slashAmount, maxDevBps, deadline, reqHash }) {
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

// Matches contracts/slash402/src/lib.rs build_receipt_bytes (71 bytes BE).
// Note: ABI uses u32 for status_code, canonical bytes encode u16 BE.
function buildReceiptBytes({ jobId, quotedOraclePrice, statusCode, deliveredAt, respHash }) {
  const buf = Buffer.alloc(71);
  buf.write("S402R", 0, "ascii");
  buf.writeBigUInt64BE(BigInt(jobId), 5);
  writeI128BE(buf, 13, quotedOraclePrice);
  buf.writeUInt16BE(statusCode, 29);
  buf.writeBigUInt64BE(BigInt(deliveredAt), 31);
  respHash.copy(buf, 39);
  return buf;
}

function sha256(data) {
  return createHash("sha256").update(data).digest();
}

function sendJson(res, statusCode, body) {
  const payload = JSON.stringify(body, null, 2) + "\n";
  res.writeHead(statusCode, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(payload),
    "Cache-Control": "no-store",
  });
  res.end(payload);
}

async function fetchReflectorXlmPrice() {
  const oracle = new Contract(ORACLE_ID);
  const src = new Account(providerKp.publicKey(), "0");
  const assetArg = xdr.ScVal.scvVec([
    xdr.ScVal.scvSymbol("Other"),
    xdr.ScVal.scvSymbol("XLM"),
  ]);

  const txPrice = new TransactionBuilder(src, {
    fee: BASE_FEE,
    networkPassphrase: Networks.TESTNET,
  })
    .addOperation(oracle.call("lastprice", assetArg))
    .setTimeout(30)
    .build();
  const txDec = new TransactionBuilder(src, {
    fee: BASE_FEE,
    networkPassphrase: Networks.TESTNET,
  })
    .addOperation(oracle.call("decimals"))
    .setTimeout(30)
    .build();

  const [simPrice, simDec] = await Promise.all([
    soroban.simulateTransaction(txPrice),
    soroban.simulateTransaction(txDec),
  ]);
  if (rpc.Api.isSimulationError(simPrice)) {
    throw new Error(`Reflector lastprice simulation failed: ${simPrice.error}`);
  }
  if (rpc.Api.isSimulationError(simDec)) {
    throw new Error(`Reflector decimals simulation failed: ${simDec.error}`);
  }
  const priceData = scValToNative(simPrice.result.retval);
  if (!priceData || priceData.price === undefined) {
    throw new Error("Reflector returned empty lastprice for Other(XLM)");
  }
  return {
    price: BigInt(priceData.price),
    oracleTimestamp: BigInt(priceData.timestamp),
    decimals: Number(scValToNative(simDec.result.retval)),
  };
}

function parseJobIdHeader(raw) {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const id = BigInt(trimmed);
  if (id > 0xffff_ffff_ffff_ffffn) return null;
  return id;
}

const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url ?? "/", `http://${req.headers.host ?? `${HOST}:${PORT}`}`);

    if (url.pathname !== "/price/xlm") {
      return sendJson(res, 404, { error: "not_found", path: url.pathname });
    }
    if (req.method !== "GET") {
      return sendJson(res, 405, { error: "method_not_allowed" });
    }

    const jobHeader = req.headers["x-slash402-job"];
    const nowSec = BigInt(Math.floor(Date.now() / 1000));

    // Unpaid request -> HTTP 402 Payment Required with signed Slash402 quote.
    if (jobHeader === undefined || String(jobHeader).trim() === "") {
      const jobNonce = nextNonce++;
      const deadline = nowSec + DEADLINE_SEC;
      const reqHash = sha256(`GET /price/xlm?nonce=${jobNonce}`);
      const quoteBytes = buildQuoteBytes({
        jobNonce,
        price: QUOTE_PRICE,
        slashAmount: SLASH_AMOUNT,
        maxDevBps: MAX_DEV_BPS,
        deadline,
        reqHash,
      });
      const quoteSig = providerKp.sign(quoteBytes);

      return sendJson(res, 402, {
        price: QUOTE_PRICE.toString(),
        slash_amount: SLASH_AMOUNT.toString(),
        max_dev_bps: MAX_DEV_BPS,
        deadline: deadline.toString(),
        job_nonce: jobNonce.toString(),
        req_hash: reqHash.toString("hex"),
        quote_sig: Buffer.from(quoteSig).toString("hex"),
        provider: providerAddress,
        ed25519_pk: ed25519PkHex,
        asset: "XLM",
        note: "demo-grade: quote uses in-memory nonce and ephemeral key unless PROVIDER_SECRET is set",
      });
    }

    // Paid request (demo-grade: trusts header without on-chain job verification).
    const jobId = parseJobIdHeader(String(jobHeader));
    if (jobId === null) {
      return sendJson(res, 400, {
        error: "invalid_job_id",
        detail: "x-slash402-job must be an unsigned u64 decimal integer",
      });
    }

    const oracle = await fetchReflectorXlmPrice();
    const quotedOraclePrice = process.env.DEMO_QUOTE_PRICE_OVERRIDE
      ? BigInt(process.env.DEMO_QUOTE_PRICE_OVERRIDE)
      : oracle.price;

    const data = {
      symbol: "XLM",
      price: quotedOraclePrice.toString(),
      decimals: oracle.decimals,
      oracle_timestamp: oracle.oracleTimestamp.toString(),
    };
    const respHash = sha256(JSON.stringify(data));
    const statusCode = 200;
    const deliveredAt = nowSec;
    const receiptBytes = buildReceiptBytes({
      jobId,
      quotedOraclePrice,
      statusCode,
      deliveredAt,
      respHash,
    });
    const receiptSig = providerKp.sign(receiptBytes);

    return sendJson(res, 200, {
      job_id: jobId.toString(),
      asset: "XLM",
      data,
      quoted_oracle_price: quotedOraclePrice.toString(),
      status_code: statusCode,
      delivered_at: deliveredAt.toString(),
      resp_hash: respHash.toString("hex"),
      receipt_sig: Buffer.from(receiptSig).toString("hex"),
      provider: providerAddress,
      ed25519_pk: ed25519PkHex,
      note: "demo-grade: x-slash402-job is NOT verified on-chain",
    });
  } catch (err) {
    return sendJson(res, 502, {
      error: "server_error",
      detail: err?.message ?? String(err),
    });
  }
});

server.listen(PORT, HOST, () => {
  console.log(`Slash402 DEMO HTTP 402 server listening on http://${HOST}:${PORT}`);
  console.log(`WARNING: demo-grade only (does not verify x-slash402-job on-chain).`);
  console.log(`provider:   ${providerAddress}`);
  console.log(`ed25519_pk: ${ed25519PkHex}`);
  console.log(`oracle:     ${ORACLE_ID} (${RPC_URL})`);
});
