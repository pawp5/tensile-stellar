# Verified WASM

These are the exact GitHub Actions release artifacts deployed to testnet. Each was built
from `github:pawp5/tensile-stellar` with Rust 1.92.0 and Stellar CLI 30.0.1.

| File | SHA-256 |
| --- | --- |
| `tensile_passport.wasm` | `eec8c7e305f70209ec89de5dfe049288d9f3f8004127022c7eae78127100d458` |
| `tensile_credit.wasm` | `f1c3a3fcd54e2269e2fa89a489b7d015a49dff1afc31aa83dda07eccc769bad2` |
| `tensile_market.wasm` | `7458363fda0d67231b7988c4622a8f7c4672bde05be66fa6d7f44253b10f20d2` |
| `tensile_passkey_wallet.wasm` | `02f82474990640630c5612de10d80f988d4fa0c9399a6542f48f746d9a6acc54` |

Deploy these directly with:

```bash
WASM_DIR=deployments/verified-wasm ./scripts/deploy_testnet.sh
```

The matching releases and attestations are listed in
[`../VERIFICATION.md`](../VERIFICATION.md). Do not rebuild these files for a deployment
that needs to verify against the published attestations; use the files above.
