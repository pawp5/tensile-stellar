// Live passkey demo on testnet: a fresh secp256r1 (P-256) key plays the role of a device passkey.
// We deploy a passkey wallet for it, KYC the wallet, then have it request a Material Passport.
// The wallet's authorization is a WebAuthn-format assertion (authenticatorData + clientDataJSON
// whose challenge is the Soroban auth payload, signed with P-256) verified on-chain by
// the wallet's __check_auth. A tampered assertion is shown to be rejected.
//
// In the app, the same assertion comes from navigator.credentials.get() (Face ID / Touch ID);
// here node:crypto stands in for the authenticator so the flow can run headless.
import { execSync } from "node:child_process";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";
import {
  Keypair, Networks, TransactionBuilder, Contract, rpc, nativeToScVal, Address, authorizeEntry,
} from "@stellar/stellar-sdk";

const RPC = "https://soroban-testnet.stellar.org";
const PASS = Networks.TESTNET;
const repoRoot = fileURLToPath(new URL("..", import.meta.url));
const walletWasm = process.env.PASSKEY_WALLET_WASM
  || `${repoRoot}deployments/verified-wasm/tensile_passkey_wallet.wasm`;
const env = Object.fromEntries(
  execSync("cat ../deployments/testnet.env").toString().trim().split("\n").map((l) => l.split("=")),
);
const sh = (c) => execSync(c, { stdio: ["ignore", "pipe", "pipe"] }).toString().trim();
const server = new rpc.Server(RPC);
const admin = Keypair.fromSecret(sh("stellar keys show tensile-admin"));

// 1. "Register" a passkey: P-256 keypair; public key as uncompressed SEC-1 (0x04||X||Y).
const { privateKey, publicKey } = crypto.generateKeyPairSync("ec", { namedCurve: "P-256" });
const jwk = publicKey.export({ format: "jwk" });
const pub = Buffer.concat([Buffer.from([4]), Buffer.from(jwk.x, "base64url"), Buffer.from(jwk.y, "base64url")]);
console.log("passkey public key:", pub.toString("hex").slice(0, 20) + "…");

// 2. Deploy the wallet and KYC it.
const wallet = sh(`cd .. && stellar contract deploy --wasm ${walletWasm} --source tensile-admin --network testnet -- --public_key ${pub.toString("hex")}`);
console.log("passkey wallet:", wallet);
sh(`stellar contract invoke --network testnet --id ${env.PASSPORT} --source tensile-admin -- set_kyc --account ${wallet} --ok true`);

// WebAuthn assertion over a Soroban auth payload.
const N = BigInt("0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
function assertion(payload, tamper = false) {
  const authData = Buffer.concat([
    crypto.createHash("sha256").update("tensile.app").digest(), // rpIdHash
    Buffer.from([0x05]), // flags: user present + user verified
    Buffer.from([0, 0, 0, 1]), // sign count
  ]);
  const clientData = Buffer.from(JSON.stringify({
    type: "webauthn.get",
    challenge: Buffer.from(payload).toString("base64url"),
    origin: "https://tensile.app",
    crossOrigin: false,
  }));
  const msg = Buffer.concat([authData, crypto.createHash("sha256").update(clientData).digest()]);
  const sig = crypto.sign("sha256", msg, { key: privateKey, dsaEncoding: "ieee-p1363" });
  // Soroban requires low-S signatures.
  let s = BigInt("0x" + sig.subarray(32).toString("hex"));
  if (s > N / 2n) s = N - s;
  const fixed = Buffer.concat([sig.subarray(0, 32), Buffer.from(s.toString(16).padStart(64, "0"), "hex")]);
  if (tamper) fixed[5] ^= 1;
  return nativeToScVal(
    { authenticator_data: authData, client_data_json: clientData, signature: fixed },
    { type: { authenticator_data: ["symbol", null], client_data_json: ["symbol", null], signature: ["symbol", null] } },
  );
}

async function run(tamper) {
  const certHash = crypto.createHash("sha256").update(`MTC-PASSKEY-${Date.now()}-${tamper}`).digest();
  const op = new Contract(env.PASSPORT).call(
    "request_mint",
    new Address(wallet).toScVal(),
    nativeToScVal(Number(env.WAREHOUSE_ID), { type: "u32" }),
    nativeToScVal("REBAR_B500B", { type: "symbol" }),
    nativeToScVal(25000n, { type: "i128" }),
    nativeToScVal(certHash),
  );
  let tx = new TransactionBuilder(await server.getAccount(admin.publicKey()), { fee: "2000000", networkPassphrase: PASS })
    .addOperation(op).setTimeout(120).build();
  const sim = await server.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) throw new Error(sim.error);
  const latest = (await server.getLatestLedger()).sequence;
  sim.result.auth = await Promise.all(sim.result.auth.map((e) =>
    e.credentials.type === "sorobanCredentialsSourceAccount" ? e
      : authorizeEntry(e, async (_pre, payload) => ({ signatureScVal: assertion(payload, tamper) }), latest + 60, PASS)));
  tx = rpc.assembleTransaction(tx, sim).build();
  const sim2 = await server.simulateTransaction(tx); // enforce mode: runs __check_auth on-chain logic
  if (rpc.Api.isSimulationError(sim2)) return { ok: false, err: sim2.error.split("\n")[0] };
  tx = rpc.assembleTransaction(tx, sim2).build();
  tx.sign(admin);
  const sent = await server.sendTransaction(tx);
  const res = await server.pollTransaction(sent.hash, { attempts: 30 });
  return { ok: res.status === "SUCCESS", hash: sent.hash };
}

const good = await run(false);
if (!good.ok) { console.error("passkey-signed request failed", good); process.exit(1); }
console.log("✅ passkey-authorized request_mint:", `https://stellar.expert/explorer/testnet/tx/${good.hash}`);
const bad = await run(true);
console.log(bad.ok ? "!! tampered assertion was accepted" : `⛔ tampered passkey assertion rejected: ${bad.err.slice(0, 120)}`);
if (bad.ok) process.exit(1);
console.log(`PASSKEY_WALLET_LIVE=${wallet}`);
