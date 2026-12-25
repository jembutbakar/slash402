// ArisanOrbit end-to-end demo on Stellar testnet.
//
// One command, no setup, no secrets:
//   npm install && npm run demo
//
// It creates three throwaway testnet accounts (friendbot), uploads and
// deploys the arisan contract, opens a 3-member circle contributing
// 1 XLM per round, plays a full round, and prints the on-chain state
// plus explorer links for every transaction. Testnet only — the XLM
// here is worthless by design.
import { readFileSync, existsSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import {
  rpc,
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

const RPC_URL = process.env.STELLAR_RPC_URL ?? "https://soroban-testnet.stellar.org";
const PASSPHRASE = Networks.TESTNET;
const server = new rpc.Server(RPC_URL);
const explorer = (hash) => `https://stellar.expert/explorer/testnet/tx/${hash}`;

async function fund(kp) {
  const res = await fetch(`https://friendbot.stellar.org/?addr=${kp.publicKey()}`);
  if (!res.ok) throw new Error(`friendbot failed for ${kp.publicKey()}: ${res.status}`);
}

async function submit(sourceKp, operation, label) {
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
    await new Promise((r) => setTimeout(r, 1500));
    result = await server.getTransaction(sent.hash);
  }
  if (result.status !== "SUCCESS") {
    throw new Error(`${label} failed on-chain: ${result.status} ${explorer(sent.hash)}`);
  }
  console.log(`  ${label}: ${explorer(sent.hash)}`);
  return { hash: sent.hash, returnValue: result.returnValue };
}

const addrVec = (addrs) =>
  xdr.ScVal.scvVec(addrs.map((a) => new Address(a).toScVal()));

async function main() {
  const wasmPath = ["dist/arisan.wasm", "target/wasm32v1-none/release/arisan.wasm"].find(
    existsSync,
  );
  if (!wasmPath) throw new Error("arisan.wasm not found — run `stellar contract build` first");
  const wasm = readFileSync(wasmPath);

  console.log("1) Creating 3 member accounts (friendbot, testnet)…");
  const members = [Keypair.random(), Keypair.random(), Keypair.random()];
  const names = ["Sari", "Budi", "Rina"];
  for (const [i, kp] of members.entries()) {
    await fund(kp);
    console.log(`   ${names[i]}: ${kp.publicKey()}`);
  }
  const admin = members[0];

  console.log("2) Uploading + deploying the arisan contract…");
  await submit(admin, Operation.uploadContractWasm({ wasm }), "upload wasm");
  const wasmHash = createHash("sha256").update(wasm).digest();
  const { returnValue: deployed } = await submit(
    admin,
    Operation.createCustomContract({
      address: new Address(admin.publicKey()),
      wasmHash,
      salt: randomBytes(32),
    }),
    "deploy",
  );
  const contractId = Address.fromScVal(deployed).toString();
  console.log(`   contract: ${contractId}`);
  console.log(
    `   explorer: https://stellar.expert/explorer/testnet/contract/${contractId}`,
  );
  const contract = new Contract(contractId);
  const xlmSac = Asset.native().contractId(PASSPHRASE);
  const amount = 10_000_000n; // 1 XLM in stroops

  console.log("3) Opening the circle: 3 members, 1 XLM/round, payout order Sari→Budi→Rina…");
  await submit(
    admin,
    contract.call(
      "initialize",
      new Address(admin.publicKey()).toScVal(),
      new Address(xlmSac).toScVal(),
      addrVec(members.map((m) => m.publicKey())),
      nativeToScVal(amount, { type: "i128" }),
    ),
    "initialize",
  );

  console.log("4) Round 1: everyone contributes 1 XLM; last payment releases the 3 XLM pot to Sari…");
  for (const [i, kp] of members.entries()) {
    const { returnValue } = await submit(
      kp,
      contract.call("contribute", new Address(kp.publicKey()).toScVal()),
      `${names[i]} contributes`,
    );
    console.log(`   round complete: ${scValToNative(returnValue)}`);
  }

  console.log("5) On-chain state after round 1 (read-only simulation)…");
  const account = await server.getAccount(admin.publicKey());
  const readTx = new TransactionBuilder(account, {
    fee: BASE_FEE,
    networkPassphrase: PASSPHRASE,
  })
    .addOperation(contract.call("state"))
    .setTimeout(60)
    .build();
  const sim = await server.simulateTransaction(readTx);
  const state = scValToNative(sim.result.retval);
  console.log(
    JSON.stringify(
      state,
      (_, v) => (typeof v === "bigint" ? v.toString() : v),
      2,
    ),
  );
  console.log(
    `\nDone. Round ${Number(state.round) + 1} is open, next recipient is ${names[Number(state.round)]}. ` +
      "The contract — not an organizer — held and paid the pot.",
  );
}

main().catch((e) => {
  console.error("DEMO FAILED:", e.message);
  process.exit(1);
});
