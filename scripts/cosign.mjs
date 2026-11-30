// Invoke a Soroban function whose authorization needs several signers (e.g. the co-signed
// reserve report: warehouse operator + inspector). Usage:
//   node cosign.mjs <contractId> <fn> '<json args>' <sourceIdentity> <signerIdentity>...
// JSON args: [{"u32":1},{"i128":"500000"}]  (supported types: u32, u64, i128, address, symbol, bool)
import { execSync } from "node:child_process";
import {
  Keypair, Networks, TransactionBuilder, Contract, rpc, nativeToScVal, Address, authorizeEntry,
} from "@stellar/stellar-sdk";

const RPC = process.env.RPC_URL || "https://soroban-testnet.stellar.org";
const PASS = Networks.TESTNET;
const [contractId, fn, argsJson, sourceName, ...signerNames] = process.argv.slice(2);
const secret = (n) => execSync(`stellar keys show ${n}`).toString().trim();
const kp = (n) => Keypair.fromSecret(secret(n));

const toScVal = (a) => {
  const [t, v] = Object.entries(a)[0];
  if (t === "address") return new Address(v).toScVal();
  if (t === "symbol") return nativeToScVal(v, { type: "symbol" });
  if (t === "bool") return nativeToScVal(v);
  return nativeToScVal(BigInt(v), { type: t });
};

const server = new rpc.Server(RPC);
const source = kp(sourceName);
const signers = Object.fromEntries([sourceName, ...signerNames].map((n) => { const k = kp(n); return [k.publicKey(), k]; }));
const account = await server.getAccount(source.publicKey());
const op = new Contract(contractId).call(fn, ...JSON.parse(argsJson).map(toScVal));
let tx = new TransactionBuilder(account, { fee: "1000000", networkPassphrase: PASS }).addOperation(op).setTimeout(120).build();

const sim = await server.simulateTransaction(tx);
if (rpc.Api.isSimulationError(sim)) { console.error("simulation failed:", sim.error); process.exit(1); }
const latest = (await server.getLatestLedger()).sequence;
const signed = [];
for (const entry of sim.result.auth) {
  const cred = entry.credentials;
  if (cred.type === "sorobanCredentialsSourceAccount") { signed.push(entry); continue; }
  const who = Address.fromScAddress(cred.value.address).toString();
  const k = signers[who];
  if (!k) { console.error("no key for signer", who); process.exit(1); }
  signed.push(await authorizeEntry(entry, k, latest + 100, PASS));
  console.log("  authorized by", who);
}
sim.result.auth = signed;
tx = rpc.assembleTransaction(tx, sim).build();
// Re-simulate with the signed entries so resource fees account for signature verification.
const sim2 = await server.simulateTransaction(tx);
if (rpc.Api.isSimulationError(sim2)) { console.error("re-simulation failed:", sim2.error); process.exit(1); }
tx = rpc.assembleTransaction(tx, sim2).build();
tx.sign(source);
const sent = await server.sendTransaction(tx);
if (sent.status === "ERROR") { console.error("send failed", JSON.stringify(sent.errorResult)); process.exit(1); }
const res = await server.pollTransaction(sent.hash, { attempts: 30 });
console.log(res.status === "SUCCESS" ? "  ✅" : "  ❌ " + res.status, `https://stellar.expert/explorer/testnet/tx/${sent.hash}`);
if (res.status !== "SUCCESS") process.exit(1);
