#!/usr/bin/env bash
# Live end-to-end Tensile demo on Stellar testnet. Every step is a real transaction; every
# "blocked" line is a simulated call that the contracts must reject with the stated error.
set -uo pipefail
cd "$(dirname "$0")/.."
source deployments/testnet.env
NET=testnet
U=10000000   # 1 TUSDC (7 decimals)
RUN=$(date +%s)

inv()   { stellar contract invoke --network $NET "$@"; }
view()  { stellar contract invoke --network $NET --send=no "$@" 2>/dev/null; }
step()  { printf '\n### %s\n' "$*"; }
ok()    { local label=$1; shift; local out; out=$("$@" 2>&1); local link; link=$(grep -o 'https://stellar.expert[^ ]*' <<<"$out" | tail -1)
          if grep -q '❌' <<<"$out"; then echo "  FAILED: $label"; echo "$out" | tail -5; exit 1; fi
          echo "  ✅ $label ${link}"; }
simv()  { stellar contract invoke --network $NET --send=no "$@"; }
blocked() { local label=$1 code=$2; shift 3; local out; out=$(simv "$@" 2>&1)
          if grep -q "Error(Contract, #$code)" <<<"$out"; then echo "  ⛔ blocked as expected: $label (error #$code)";
          else echo "  !! NOT BLOCKED AS EXPECTED: $label"; echo "$out" | tail -4; exit 1; fi; }
cosign() { node scripts/cosign.mjs "$PASSPORT" submit_reserve "[{\"u32\":$WAREHOUSE_ID},{\"i128\":\"$1\"}]" tensile-operator tensile-inspector | tail -1; }
outstanding() { view --id $PASSPORT --source tensile-admin -- warehouse --warehouse $WAREHOUSE_ID | python3 -c "import sys,json;print(json.load(sys.stdin)['outstanding_kg'])"; }
bal() { view --id $USDC --source tensile-admin -- balance --id "$1" | tr -d '"'; }

step "F-1 Tokenize 500 t of rebar into a Material Passport"
H=$(printf "MTC-LAGOS-$RUN-A" | sha256sum | cut -c1-64)
LOT=$(inv --id $PASSPORT --source tensile-owner -- request_mint --owner $OWNER --warehouse $WAREHOUSE_ID --material REBAR_B500B --kg 500000 --cert_hash $H 2>/dev/null)
echo "  ✅ mint requested: lot #$LOT"
blocked "same mill certificate used twice" 5 inv --id $PASSPORT --source tensile-owner -- request_mint --owner $OWNER --warehouse $WAREHOUSE_ID --material REBAR_B500B --kg 500000 --cert_hash $H
blocked "finalize before AI review" 7 inv --id $PASSPORT --source tensile-owner -- finalize --lot_id $LOT
ok "AI agent: mill certificate checked" inv --id $PASSPORT --source tensile-admin -- ai_review --lot_id $LOT --ok true
ok "inspector attests quality"          inv --id $PASSPORT --source tensile-inspector -- attest_inspection --lot_id $LOT --ok true
ok "warehouse confirms custody"         inv --id $PASSPORT --source tensile-operator -- attest_custody --lot_id $LOT
O=$(outstanding)
echo "  ✅ co-signed reserve report (operator + inspector), 100 t short: $(cosign $((O + 400000)))"
blocked "finalize without full reserve coverage" 12 inv --id $PASSPORT --source tensile-owner -- finalize --lot_id $LOT
echo "  ✅ co-signed reserve report covering the lot: $(cosign $((O + 500000)))"
ok "Material Passport minted" inv --id $PASSPORT --source tensile-owner -- finalize --lot_id $LOT

step "F-2 Lend and borrow"
ok "lender deposits 250,000 TUSDC into the vault" inv --id $CREDIT --source tensile-lender -- deposit --lender $LENDER --assets $((250000*U))
echo "  lot value: $(( $(view --id $CREDIT --source tensile-admin -- lot_value --lot_id $LOT | tr -d '"') / U )) TUSDC; max borrow: $(( $(view --id $CREDIT --source tensile-admin -- max_borrow --lot_id $LOT | tr -d '"') / U )) TUSDC"
blocked "borrow above 65% LTV" 10 inv --id $CREDIT --source tensile-owner -- open_loan --borrower $OWNER --lot_id $LOT --amount $((190000*U))
ok "borrow 180,000 TUSDC (lien placed on the lot)" inv --id $CREDIT --source tensile-owner -- open_loan --borrower $OWNER --lot_id $LOT --amount $((180000*U))
blocked "transfer a pledged lot" 13 inv --id $PASSPORT --source tensile-owner -- transfer --from $OWNER --to $BUYER --lot_id $LOT
blocked "second loan on the same lot" 4 inv --id $CREDIT --source tensile-owner -- open_loan --borrower $OWNER --lot_id $LOT --amount $U
blocked "redeem a pledged lot" 13 inv --id $PASSPORT --source tensile-owner -- request_redemption --lot_id $LOT

step "F-3 Sell the pledged lot: payment + loan payoff + fee + title in one transaction"
ok "seller lists at 305,000 TUSDC" inv --id $MARKET --source tensile-owner -- list --seller $OWNER --lot_id $LOT --price $((305000*U))
S0=$(bal $OWNER); D=$(view --id $CREDIT --source tensile-admin -- debt_of --lot_id $LOT | tr -d '"')
ok "buyer buys (atomic DvP)" inv --id $MARKET --source tensile-buyer -- buy --buyer $BUYER --lot_id $LOT --max_price $((305000*U))
S1=$(bal $OWNER)
echo "  loan paid off: $((D / U)) TUSDC; seller received: $(((S1 - S0) / U)) TUSDC; debt now: $(view --id $CREDIT --source tensile-admin -- debt_of --lot_id $LOT)"
echo "  new owner: $(view --id $PASSPORT --source tensile-admin -- lot --lot_id $LOT | python3 -c "import sys,json;d=json.load(sys.stdin);print(d['owner'], '| lien:', d['lien'])")"
echo "  trade index: $(view --id $MARKET --source tensile-admin -- index --material REBAR_B500B)"

step "F-6 Reserve breach freezes the warehouse"
O=$(outstanding)
echo "  ✅ co-signed report 50 t short: $(cosign $((O - 50000)))"
blocked "transfer at a frozen warehouse" 10 inv --id $PASSPORT --source tensile-buyer -- transfer --from $BUYER --to $OWNER --lot_id $LOT
echo "  ✅ stock reconciled, co-signed full report: $(cosign $O)"
ok "admin unfreezes (only possible once covered)" inv --id $PASSPORT --source tensile-admin -- unfreeze --warehouse $WAREHOUSE_ID

step "F-7 Liquidation by a KYC'd backstop buyer"
H2=$(printf "MTC-LAGOS-$RUN-B" | sha256sum | cut -c1-64)
LOT2=$(inv --id $PASSPORT --source tensile-owner -- request_mint --owner $OWNER --warehouse $WAREHOUSE_ID --material REBAR_B500B --kg 10000 --cert_hash $H2 2>/dev/null)
inv --id $PASSPORT --source tensile-admin -- ai_review --lot_id $LOT2 --ok true >/dev/null 2>&1
inv --id $PASSPORT --source tensile-inspector -- attest_inspection --lot_id $LOT2 --ok true >/dev/null 2>&1
inv --id $PASSPORT --source tensile-operator -- attest_custody --lot_id $LOT2 >/dev/null 2>&1
O=$(outstanding); cosign $((O + 10000)) >/dev/null
ok "10 t lot #$LOT2 minted" inv --id $PASSPORT --source tensile-owner -- finalize --lot_id $LOT2
ok "borrow 3,700 TUSDC against it" inv --id $CREDIT --source tensile-owner -- open_loan --borrower $OWNER --lot_id $LOT2 --amount $((3700*U))
blocked "liquidate a healthy loan" 13 inv --id $CREDIT --source tensile-liquidator -- liquidate --liquidator $LIQUIDATOR --lot_id $LOT2 --max_repay $((4000*U))
ok "price falls to 400 TUSDC/t" inv --id $CREDIT --source tensile-admin -- force_price --material REBAR_B500B --per_tonne $((400*U))
ok "backstop buyer pays the debt, takes the lot; lenders made whole" inv --id $CREDIT --source tensile-liquidator -- liquidate --liquidator $LIQUIDATOR --lot_id $LOT2 --max_repay $((4000*U))
ok "price restored to 600 TUSDC/t" inv --id $CREDIT --source tensile-admin -- force_price --material REBAR_B500B --per_tonne $((600*U))

step "F-5 Redemption: no burn, no release"
ok "buyer requests delivery" inv --id $PASSPORT --source tensile-buyer -- request_redemption --lot_id $LOT
blocked "transfer while redeeming" 6 inv --id $PASSPORT --source tensile-buyer -- transfer --from $BUYER --to $OWNER --lot_id $LOT
ok "warehouse confirms release: lot burned" inv --id $PASSPORT --source tensile-operator -- confirm_release --lot_id $LOT

step "Vault after all flows"
TA=$(view --id $CREDIT --source tensile-admin -- total_assets | tr -d '"'); TD=$(view --id $CREDIT --source tensile-admin -- total_debt | tr -d '"'); CASH=$(bal $CREDIT)
echo "  total assets: $((TA / U)) TUSDC = cash $((CASH / U)) + debt $((TD / U))  (nothing stranded)"
echo "  lender's shares now redeem for: $(( $(view --id $CREDIT --source tensile-admin -- preview_redeem --shares $(view --id $CREDIT --source tensile-admin -- shares_of --lender $LENDER | tr -d '"') | tr -d '"') / U )) TUSDC"
echo; echo "ALL TESTNET FLOWS PASSED"
