#!/usr/bin/env bash
# Deploy Tensile to Stellar testnet: identities, test stablecoin (a Stellar asset + its SAC),
# passport, credit and market. (Passkey wallets are deployed per user: see passkey_demo.mjs.) Writes deployments/testnet.env.
set -euo pipefail
cd "$(dirname "$0")/.."
NET=testnet
WASM=${WASM_DIR:-target/wasm32v1-none/release}
ASSET_CODE=${ASSET_CODE:-TUSDC}
# SEP-55 source link embedded in the WASM. Override when deploying a fork.
SOURCE_REPO=${SOURCE_REPO:-github:pawp5/tensile-stellar}

say() { printf '\n== %s\n' "$*"; }
inv() { stellar contract invoke --network $NET "$@"; }

if [ -z "${WASM_DIR:-}" ]; then
  say "build"
  stellar contract build --meta source_repo="$SOURCE_REPO" >/dev/null
else
  say "using prebuilt WASM from $WASM"
fi

say "identities (funded by friendbot)"
for k in tensile-admin tensile-operator tensile-inspector tensile-owner tensile-lender tensile-buyer tensile-liquidator tensile-treasury; do
  stellar keys address $k >/dev/null 2>&1 || stellar keys generate $k --network $NET --fund >/dev/null
done
A() { stellar keys address "tensile-$1"; }
ADMIN=$(A admin)

say "stablecoin: $ASSET_CODE issued by admin, wrapped by its Stellar Asset Contract"
USDC=$(stellar contract id asset --asset "$ASSET_CODE:$ADMIN" --network $NET)
stellar contract asset deploy --asset "$ASSET_CODE:$ADMIN" --source tensile-admin --network $NET >/dev/null 2>&1 || true
for k in owner lender buyer liquidator treasury; do
  stellar tx new change-trust --source tensile-$k --line "$ASSET_CODE:$ADMIN" --network $NET >/dev/null 2>&1 || true
done
for k in owner lender buyer liquidator; do
  inv --id "$USDC" --source tensile-admin -- mint --to "$(A $k)" --amount 10000000000000 >/dev/null  # 1,000,000 TUSDC
done

say "passport"
PASSPORT=$(stellar contract deploy --wasm $WASM/tensile_passport.wasm --source tensile-admin --network $NET -- \
  --admin "$ADMIN" --ai_agent "$ADMIN")

say "credit"
CONFIG='{"ltv_bps":"6500","liq_bps":"8000","apr_bps":"1200","orig_fee_bps":"100","haircut_bps":"500","max_price_move_bps":"1000","min_price_interval":600,"max_price_age":86400}'
CREDIT=$(stellar contract deploy --wasm $WASM/tensile_credit.wasm --source tensile-admin --network $NET -- \
  --admin "$ADMIN" --passport "$PASSPORT" --token "$USDC" --treasury "$(A treasury)" --price_updater "$ADMIN" --config "$CONFIG")

say "market"
MARKET=$(stellar contract deploy --wasm $WASM/tensile_market.wasm --source tensile-admin --network $NET -- \
  --admin "$ADMIN" --passport "$PASSPORT" --credit "$CREDIT" --token "$USDC" --treasury "$(A treasury)" --fee_bps 25)

say "wiring"
inv --id "$PASSPORT" --source tensile-admin -- set_credit --credit "$CREDIT" >/dev/null
for k in owner buyer liquidator; do
  inv --id "$PASSPORT" --source tensile-admin -- set_kyc --account "$(A $k)" --ok true >/dev/null
done
WID=$(inv --id "$PASSPORT" --source tensile-admin -- add_warehouse \
  --operator "$(A operator)" --inspector "$(A inspector)" --max_staleness 172800)
inv --id "$CREDIT" --source tensile-admin -- force_price --material REBAR_B500B --per_tonne 6000000000 >/dev/null  # $600/t

mkdir -p deployments
cat > deployments/testnet.env <<ENV
NETWORK=$NET
USDC=$USDC
ASSET=$ASSET_CODE:$ADMIN
PASSPORT=$PASSPORT
CREDIT=$CREDIT
MARKET=$MARKET
WAREHOUSE_ID=$WID
ADMIN=$ADMIN
OPERATOR=$(A operator)
INSPECTOR=$(A inspector)
OWNER=$(A owner)
LENDER=$(A lender)
BUYER=$(A buyer)
LIQUIDATOR=$(A liquidator)
TREASURY=$(A treasury)
ENV
say "done"; cat deployments/testnet.env
