# Tensile testnet integration handoff

Everything frontend and backend need to talk to the Tensile contracts on Stellar testnet.

> Testnet only. These contracts are not audited and the admin is centralized. Do not use real funds.

## Network

| Setting | Value |
| --- | --- |
| Network | `testnet` |
| Soroban RPC | `https://soroban-testnet.stellar.org` |
| Horizon | `https://horizon-testnet.stellar.org` |
| Network passphrase | `Test SDF Network ; September 2015` |
| Friendbot | `https://friendbot.stellar.org?addr=<G...>` |
| Explorer | `https://stellar.expert/explorer/testnet` |

## Contract addresses

These are also in `deployments/testnet.env`.

| Contract | ID |
| --- | --- |
| Passport | `CDOSCMD52KDTLK47ZBONKNI6TG4QB62PIJSTAH2ESFGEFQP224HBMNTC` |
| Credit (vault + loans) | `CC5FR5QORBNN5UCI5N7UIXIRDXHOJQLMS4AGWFBNFMU47FPADI5N2VHU` |
| Market | `CDGDMM56CG4Y6XIZTCX6KYFIMQBUBPSSEFQFDO6QBKCFINWCAJBLTDHH` |
| TUSDC Stellar Asset Contract | `CDUFJ4IHF7PUKGNNE4ZA4NGXJ6XZQFTNOM5GIVUH2ITBBTDM5VFBQTE2` |
| Demo passkey wallet | `CAZKEZWQAAVFOX6NUJS5HM7MJX44WVOVSU6GCYO5JSV3K3BRLEGOH3I6` |

## Test stablecoin

| Setting | Value |
| --- | --- |
| Asset | `TUSDC:GB2XYPICSNBE57WC5QOPJBP6SRAME26M54L67ONQEDZL7TI2E5PJSGWX` |
| SAC address | `CDUFJ4IHF7PUKGNNE4ZA4NGXJ6XZQFTNOM5GIVUH2ITBBTDM5VFBQTE2` |
| Decimals | `7` |
| Base units | `1 TUSDC = 10_000_000` |
| Issuer / admin | `GB2XYPICSNBE57WC5QOPJBP6SRAME26M54L67ONQEDZL7TI2E5PJSGWX` |

All contract amounts are integer base units. Example: `600 TUSDC/tonne = 6_000_000_000`, `500 tonnes = 500_000 kg`.

TUSDC is a test asset. The admin/issuer can mint it for testing through the SAC `mint` function.

## Public account addresses

Send only these public addresses. Never send the matching secret keys, `~/.config/stellar/identity/*.toml`, or `stellar keys show` output.

| Role | Address |
| --- | --- |
| Admin / issuer / AI agent / price updater | `GB2XYPICSNBE57WC5QOPJBP6SRAME26M54L67ONQEDZL7TI2E5PJSGWX` |
| Warehouse operator | `GD53RHBD6JLO56KCWX2B3AUSSHHLZAERBWXIWGULDLVKUQP3RE7RCS3K` |
| Inspector | `GBZMQTU3OOHHO2MAIQVIBGUNFL4S3W4M4GBTIK3ORERZ24ULSG7DYALP` |
| Owner / borrower | `GDM7QT6LO2NCOVPQOONX5Y5I4M53YEK2LQZSEMCG7D32SXYLN564PSEC` |
| Lender | `GBFGKLCYMUB32RIEQ3BPF2YGVMEBV5XOAPQFSXQ5LP4UDPHXFWOWFT5Y` |
| Buyer | `GAK2BB2D4H4K5O5SNILCKG2AI6IMO4KM6FQO4KOYO6BRABDHWHTZUYCA` |
| Liquidator | `GB7RU3AQER24PX3BBYYJFKPJGT2JMTRFNL5JHURTUDADDMJWV234MOEZ` |
| Treasury | `GBQ5ZS6KXLN2IFY73RXTIHKB7VDZYOZL4TALG7EH5RNKARS4YISC2MJL` |

## ABIs and generated clients

The exact contract specs fetched from chain are in:

```text
deployments/interfaces/passport.json
deployments/interfaces/credit.json
deployments/interfaces/market.json
deployments/interfaces/tusdc.json
```

Regenerate them with:

```bash
source deployments/testnet.env
stellar contract info interface --id "$PASSPORT" --network testnet --output json-formatted > passport.json
```

Generate a TypeScript client package from a contract:

```bash
stellar contract bindings typescript \
  --contract-id "$PASSPORT" \
  --network testnet \
  --output-dir web/src/contracts/passport
```

The TypeScript generator still works in CLI 30 but is marked deprecated; the JavaScript Stellar SDK's `Contract` client is the preferred long-term path.

## Contract surfaces

### Passport

Lot lifecycle, KYC, warehouses and liens.

```text
request_mint(owner, warehouse: u32, material: Symbol, kg: i128, cert_hash: BytesN<32>) -> u64
finalize(lot_id: u64)
transfer(from, to, lot_id)
approve(owner, spender: Option<Address>, lot_id)
transfer_from(spender, from, to, lot_id)
request_redemption(lot_id)
confirm_release(lot_id)
lot(lot_id) -> Lot
warehouse(warehouse: u32) -> Warehouse
is_kyc(account) -> bool
```

Admin and pipeline operations:

```text
set_kyc(account, ok)
add_warehouse(operator, inspector, max_staleness: u64) -> u32
unfreeze(warehouse: u32)
set_credit(credit)                 # one-time
ai_review(lot_id, ok)
attest_inspection(lot_id, ok)
attest_custody(lot_id)
submit_reserve(warehouse: u32, reserve_kg: i128)
poke(warehouse: u32) -> bool
```

Lien operations (`lock`, `unlock`, `lien_transfer`) are for the Credit contract, not the frontend.

### Credit

```text
deposit(lender, assets: i128) -> shares
withdraw(lender, shares: i128) -> assets
open_loan(borrower, lot_id, amount: i128)
repay(payer, lot_id, amount: i128) -> paid
liquidate(liquidator, lot_id, max_repay: i128) -> debt_paid

debt_of(lot_id) -> i128
loan(lot_id) -> Loan
lot_value(lot_id) -> i128
max_borrow(lot_id) -> i128
price(material) -> Price
total_assets() -> i128
total_debt() -> i128
total_shares() -> i128
shares_of(lender) -> i128
preview_redeem(shares) -> i128
config() -> Config
```

Admin and price agent:

```text
force_price(material, per_tonne)   # admin, unbounded
set_price(material, per_tonne)     # price updater, bounded
set_config(config)                 # admin
```

### Market

```text
list(seller, lot_id, price: i128)
cancel(seller, lot_id)
buy(buyer, lot_id, max_price: i128)

listing(lot_id) -> Listing
index(material) -> Option<IndexPoint>
```

### TUSDC SAC

Standard SEP-41 token surface, including:

```text
balance(id) -> i128
transfer(from, to, amount)
approve(from, spender, amount, expiration_ledger)
allowance(from, spender) -> i128
transfer_from(spender, from, to, amount)
mint(to, amount)
burn(from, amount)
decimals() -> u32
name() -> String
symbol() -> String
```

## Authorization model

### Normal accounts

Use `@stellar/stellar-sdk` or another Stellar SDK. Build the contract call, simulate it, sign the transaction and any Soroban auth entries, then submit.

The transaction source account pays the XLM fee.

### Passkey wallet

A passkey wallet is a Soroban custom account whose `__check_auth` verifies a WebAuthn assertion.

Flow:

1. Frontend registers a P-256/ES256 credential with `navigator.credentials.create`.
2. Export the public key as uncompressed SEC-1: `0x04 || X || Y` (130 hex characters).
3. Backend deploys `tensile_passkey_wallet.wasm` with `--public_key <hex>` and KYC's the resulting wallet address.
4. Use the wallet address as the user's address.
5. To authorize a call, simulate it, take each auth entry's payload, call `navigator.credentials.get({ challenge: payload })`, convert the DER signature to 64-byte `r || s` with low S, and attach `{ authenticator_data, client_data_json, signature }` as the auth entry signature.
6. A relayer can pay the XLM fee and submit the transaction; the passkey wallet does not need XLM.

`scripts/passkey_demo.mjs` is the reference implementation. Its demo wallet is `CAZKEZWQAAVFOX6NUJS5HM7MJX44WVOVSU6GCYO5JSV3K3BRLEGOH3I6`.

### Multi-party authorization

`submit_reserve` requires both the warehouse operator and the inspector to authorize the same transaction. `scripts/cosign.mjs` shows how to collect and attach multiple auth signatures.

## Roles and backend responsibilities

Keep all secret keys on the backend. The frontend should only ever hold the user's wallet/passkey.

Backend needs signers for:

- Admin actions: KYC, warehouses, `force_price`, config, test TUSDC mint.
- AI agent: `ai_review`.
- Warehouse operator: `attest_custody`, `confirm_release`, reserve co-signing.
- Inspector: `attest_inspection`, reserve co-signing.
- Price updater: `set_price` (bounded).
- Relayer/fee payer: submit passkey-authorized transactions.

Recommended backend endpoints:

```text
GET  /api/config                  # IDs, network, asset, decimals
GET  /api/lots/:id
GET  /api/warehouses/:id
GET  /api/prices/:material
GET  /api/loans/:lotId
GET  /api/listings/:lotId
GET  /api/events

POST /api/kyc                     # admin
POST /api/warehouses              # admin
POST /api/faucet                  # mint test TUSDC
POST /api/passkey-wallet          # deploy + KYC a passkey wallet
POST /api/quote                   # simulate a call and return fees/auth requirements
POST /api/submit                  # relay a signed transaction
POST /api/agent/review            # AI review result
POST /api/price                   # bounded price update
POST /api/reserve                 # co-signed operator + inspector report
```

## Events to index

Soroban event topics:

| Contract | Topics |
| --- | --- |
| Passport | `["lot","requested"]`, `["lot","minted"]`, `["lot","transfer"]`, `["lot","lien"]`, `["lot","burned"]`, `["reserve","report"]`, `["warehouse","frozen"]` |
| Credit | `["vault","deposit"]`, `["vault","withdraw"]`, `["loan","opened"]`, `["loan","repaid"]`, `["loan","liquidated"]`, `["price","set"]` |
| Market | `["market","listed"]`, `["market","sold"]` |

Use Soroban RPC `getEvents` and filter by the three contract IDs.

## Error codes

### Passport

```text
1 AlreadySet          2 NotKyc             3 UnknownWarehouse
4 UnknownLot          5 DuplicateCertificate 6 BadState
7 MissingAiReview     8 MissingInspection  9 MissingCustody
10 WarehouseFrozen    11 ReserveStale      12 ReserveInsufficient
13 Locked             14 NotOwner          15 NotLienHolder
16 NotApproved        17 InvalidAmount     18 NotCovered
19 NotCreditContract
```

### Credit

```text
1 InvalidAmount       2 NotOwner           3 LotNotActive
4 LoanExists          5 NoLoan             6 NoPrice
7 PriceStale          8 PriceMoveTooLarge  9 PriceTooSoon
10 ExceedsLtv         11 InsufficientCash  12 InsufficientShares
13 Healthy            14 InvalidConfig
```

### Market

```text
1 InvalidAmount       2 NotOwner           3 NoListing
4 StaleListing        5 PriceAboveMax      6 PriceBelowDebt
7 InvalidFee
```

## Current risk parameters

| Setting | Value |
| --- | --- |
| Max LTV | 65% (`6500` bps) |
| Liquidation threshold | 80% (`8000` bps) |
| Borrow APR | 12% (`1200` bps) |
| Origination fee | 1% (`100` bps) |
| Price haircut | 5% (`500` bps) |
| Max price move per update | 10% (`1000` bps) |
| Min price interval | 600 seconds |
| Max price age for borrowing | 86,400 seconds |
| Market fee | 25 bps (0.25%) |
| Warehouse max reserve staleness | 172,800 seconds (2 days) |

## User flows

1. **Onboard:** admin KYC's the user wallet; optionally deploy a passkey wallet and KYC it.
2. **Mint a passport:** owner `request_mint` → AI agent `ai_review` → inspector `attest_inspection` → operator `attest_custody` → operator + inspector `submit_reserve` → owner `finalize`.
3. **Borrow:** lender `deposit` → owner `open_loan`; Credit places a lien on the lot.
4. **Repay:** anyone `repay`; full repayment lifts the lien in the same call.
5. **Sell:** seller `list` → buyer `buy`; the sale pays off debt, pays the fee and seller, and transfers title atomically.
6. **Liquidate:** when debt exceeds 80% of value, a KYC'd liquidator calls `liquidate`.
7. **Redeem:** owner `request_redemption` → operator `confirm_release`; the lot is burned.

## What not to send

- Secret keys or identity TOML files.
- `~/.git-credentials`, `.env` files containing secrets.
- Admin or relayer private keys in frontend code.
- The checked-in `deployments/testnet-demo.log` is from this deployment and contains no secrets.
- On-chain source verification and build attestations: [`deployments/VERIFICATION.md`](VERIFICATION.md).
