# Contract verification

The four Tensile contracts on Stellar testnet are built from public source with SEP-55
metadata and GitHub build attestations. The on-chain WASM hashes match the release
artifacts byte-for-byte.

## Verify it yourself

1. Open **Stellar Lab → Contract Explorer**:
   <https://lab.stellar.org/smart-contracts/contract-explorer>
2. Select **Testnet** in the network selector.
3. Paste a contract ID from the table below.
4. Open the **Build info** tab (and **Source code**). Lab reads `source_repo` from the
   on-chain WASM, fetches the GitHub attestation for the exact WASM hash, and shows the
   repository and commit.

> Stellar Expert's separate testnet source-validation pipeline still reports these
> contracts as `unverified` (the same is true for other attested testnet projects). Stellar
> Lab performs the SEP-55 check directly and is the explorer that renders the verified
> build/source for this deployment.

## Deployed WASM

| Contract | Contract ID | WASM SHA-256 | Stellar Lab | Build |
| --- | --- | --- | --- | --- |
| Passport | `CDOSCMD52KDTLK47ZBONKNI6TG4QB62PIJSTAH2ESFGEFQP224HBMNTC` | `eec8c7e305f70209ec89de5dfe049288d9f3f8004127022c7eae78127100d458` | [open](https://lab.stellar.org/smart-contracts/contract-explorer?$=smartContracts$explorer$contractId=CDOSCMD52KDTLK47ZBONKNI6TG4QB62PIJSTAH2ESFGEFQP224HBMNTC;;) | [release](https://github.com/pawp5/tensile-stellar/releases/tag/verify-46454455928-1-passport) |
| Credit | `CC5FR5QORBNN5UCI5N7UIXIRDXHOJQLMS4AGWFBNFMU47FPADI5N2VHU` | `f1c3a3fcd54e2269e2fa89a489b7d015a49dff1afc31aa83dda07eccc769bad2` | [open](https://lab.stellar.org/smart-contracts/contract-explorer?$=smartContracts$explorer$contractId=CC5FR5QORBNN5UCI5N7UIXIRDXHOJQLMS4AGWFBNFMU47FPADI5N2VHU;;) | [release](https://github.com/pawp5/tensile-stellar/releases/tag/verify-46454455928-1-credit) |
| Market | `CDGDMM56CG4Y6XIZTCX6KYFIMQBUBPSSEFQFDO6QBKCFINWCAJBLTDHH` | `7458363fda0d67231b7988c4622a8f7c4672bde05be66fa6d7f44253b10f20d2` | [open](https://lab.stellar.org/smart-contracts/contract-explorer?$=smartContracts$explorer$contractId=CDGDMM56CG4Y6XIZTCX6KYFIMQBUBPSSEFQFDO6QBKCFINWCAJBLTDHH;;) | [release](https://github.com/pawp5/tensile-stellar/releases/tag/verify-46454455928-1-market) |
| Passkey wallet | `CAZKEZWQAAVFOX6NUJS5HM7MJX44WVOVSU6GCYO5JSV3K3BRLEGOH3I6` | `02f82474990640630c5612de10d80f988d4fa0c9399a6542f48f746d9a6acc54` | [open](https://lab.stellar.org/smart-contracts/contract-explorer?$=smartContracts$explorer$contractId=CAZKEZWQAAVFOX6NUJS5HM7MJX44WVOVSU6GCYO5JSV3K3BRLEGOH3I6;;) | [release](https://github.com/pawp5/tensile-stellar/releases/tag/verify-46454455928-1-passkey-wallet) |

Build run: <https://github.com/pawp5/tensile-stellar/actions/runs/46454455928>  
Attestations: <https://github.com/pawp5/tensile-stellar/attestations>

## What is embedded

```
rsver: 1.92.0
rssdkver: 30.0.0#414dd7dd95e6798db7d23899f94187017e41077d
cliver: 30.0.1#f2a7b74175c34585f3b30a1abf42a2d41cbcc390
source_repo: github:pawp5/tensile-stellar
```

The exact source commit comes from the GitHub attestation, not from a mutable branch
name. Each contract has its own single-subject attestation so SEP-55 verifiers that inspect
`subject[0]` match correctly.

## Reproduce

```bash
# 1. Fetch the bytecode the network is actually running.
stellar contract fetch \
  --id CDOSCMD52KDTLK47ZBONKNI6TG4QB62PIJSTAH2ESFGEFQP224HBMNTC \
  --network testnet \
  --out-file passport.onchain.wasm

sha256sum passport.onchain.wasm
# eec8c7e305f70209ec89de5dfe049288d9f3f8004127022c7eae78127100d458

stellar contract info meta --wasm passport.onchain.wasm
# source_repo: github:pawp5/tensile-stellar

# 2. Rebuild the release artifact from source with the pinned toolchain.
git clone https://github.com/pawp5/tensile-stellar
cd tensile-stellar
rustup toolchain install 1.92.0
rustup target add wasm32v1-none --toolchain 1.92.0
# install Stellar CLI 30.0.1, then:
stellar contract build --out-dir artifacts \
  --meta source_repo=github:pawp5/tensile-stellar
sha256sum artifacts/tensile_passport.wasm
```

The GitHub Actions workflow `.github/workflows/verify-contracts.yml` performs the same
build, asserts the four hashes, creates the release assets, and emits the attestations.

## On-chain state after the demo

- Lot 1 burned after redemption; lot 2 active and owned by the liquidator; lot 3 pending
  mint request from the passkey wallet.
- Warehouse 1: 10,000 kg outstanding, 510,000 kg reserve.
- Credit: 0 debt, 250,000 TUSDC total assets.
- Passkey wallet: KYC'd; a passkey-authorized mint succeeded and a tampered assertion was
  rejected.
