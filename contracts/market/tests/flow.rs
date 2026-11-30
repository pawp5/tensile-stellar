//! End-to-end flows across passport, credit and market, plus misuse attempts that must fail
//! for the intended reason.

use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token::{StellarAssetClient, TokenClient},
    Address, BytesN, Env, IntoVal, InvokeError, Symbol,
};
use tensile_credit::{Config, Credit, CreditClient};
use tensile_market::{Market, MarketClient};
use tensile_passport::{LotState, Passport, PassportClient};

const USDC: i128 = 10_000_000; // 7 decimals
const T0: u64 = 1_790_000_000;
const DAY: u64 = 86_400;

fn code<E: Into<soroban_sdk::Error>>(r: Result<E, InvokeError>) -> u32 {
    match r {
        Ok(e) => e.into().get_code(),
        Err(InvokeError::Contract(c)) => c,
        Err(InvokeError::Abort) => u32::MAX,
    }
}

macro_rules! blocked {
    ($call:expr, $code:expr, $label:expr) => {
        match $call {
            Err(e) => assert_eq!(code(e), $code, "{}: wrong error", $label),
            Ok(_) => panic!("{}: should have been blocked", $label),
        }
    };
}

mod pe {
    pub const NOT_KYC: u32 = 2;
    pub const DUP_CERT: u32 = 5;
    pub const NO_AI: u32 = 7;
    pub const NO_CUSTODY: u32 = 9;
    pub const FROZEN: u32 = 10;
    pub const RESERVE_SHORT: u32 = 12;
    pub const LOCKED: u32 = 13;
    pub const BAD_STATE: u32 = 6;
}
mod ce {
    pub const LOAN_EXISTS: u32 = 4;
    pub const PRICE_MOVE: u32 = 8;
    pub const PRICE_SOON: u32 = 9;
    pub const LTV: u32 = 10;
    pub const CASH: u32 = 11;
    pub const HEALTHY: u32 = 13;
}
mod me {
    pub const STALE: u32 = 4;
    pub const BELOW_DEBT: u32 = 6;
}

struct T<'a> {
    env: Env,
    pp: PassportClient<'a>,
    cr: CreditClient<'a>,
    mk: MarketClient<'a>,
    usdc: TokenClient<'a>,
    usdc_admin: StellarAssetClient<'a>,
    admin: Address,
    operator: Address,
    inspector: Address,
    treasury: Address,
    owner: Address,
    lender: Address,
    buyer: Address,
    liquidator: Address,
    wid: u32,
    rebar: Symbol,
}

fn config() -> Config {
    Config {
        ltv_bps: 6_500,
        liq_bps: 8_000,
        apr_bps: 1_200,
        orig_fee_bps: 100,
        haircut_bps: 500,
        max_price_move_bps: 1_000,
        min_price_interval: 600,
        max_price_age: DAY,
    }
}

fn setup<'a>() -> T<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(T0);

    let admin = Address::generate(&env);
    let ai = Address::generate(&env);
    let operator = Address::generate(&env);
    let inspector = Address::generate(&env);
    let treasury = Address::generate(&env);
    let owner = Address::generate(&env);
    let lender = Address::generate(&env);
    let buyer = Address::generate(&env);
    let liquidator = Address::generate(&env);

    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    let usdc = TokenClient::new(&env, &sac.address());
    let usdc_admin = StellarAssetClient::new(&env, &sac.address());

    let pp_id = env.register(Passport, (admin.clone(), ai.clone()));
    let pp = PassportClient::new(&env, &pp_id);
    let cr_id = env.register(
        Credit,
        (
            admin.clone(),
            pp_id.clone(),
            sac.address(),
            treasury.clone(),
            admin.clone(),
            config(),
        ),
    );
    let cr = CreditClient::new(&env, &cr_id);
    let mk_id = env.register(
        Market,
        (
            admin.clone(),
            pp_id.clone(),
            cr_id.clone(),
            sac.address(),
            treasury.clone(),
            25i128,
        ),
    );
    let mk = MarketClient::new(&env, &mk_id);

    pp.set_credit(&cr_id);
    for a in [&owner, &buyer] {
        pp.set_kyc(a, &true);
    }
    let wid = pp.add_warehouse(&operator, &inspector, &(2 * DAY));
    let rebar = Symbol::new(&env, "REBAR_B500B");
    cr.force_price(&rebar, &(600 * USDC)); // $600 / tonne

    for a in [&lender, &buyer, &liquidator, &owner] {
        usdc_admin.mint(a, &(1_000_000 * USDC));
    }
    T {
        env,
        pp,
        cr,
        mk,
        usdc,
        usdc_admin,
        admin,
        operator,
        inspector,
        treasury,
        owner,
        lender,
        buyer,
        liquidator,
        wid,
        rebar,
    }
}

fn cert(t: &T, n: u8) -> BytesN<32> {
    BytesN::from_array(&t.env, &[n; 32])
}

/// Full minting pipeline for a lot of `kg`, with a fresh reserve report covering it.
fn mint(t: &T, kg: i128, n: u8) -> u64 {
    let id =
        t.pp.request_mint(&t.owner, &t.wid, &t.rebar, &kg, &cert(t, n));
    t.pp.ai_review(&id, &true);
    t.pp.attest_inspection(&id, &true);
    t.pp.attest_custody(&id);
    let w = t.pp.warehouse(&t.wid);
    t.pp.submit_reserve(&t.wid, &(w.outstanding_kg + kg));
    t.pp.finalize(&id);
    id
}

fn deposit(t: &T, amount: i128) {
    t.cr.deposit(&t.lender, &amount);
}

fn warp(t: &T, secs: u64) {
    let now = t.env.ledger().timestamp();
    t.env.ledger().set_timestamp(now + secs);
    // Keep reserve and price fresh after a time jump.
    let w = t.pp.warehouse(&t.wid);
    t.pp.submit_reserve(&t.wid, &w.reserve_kg.max(w.outstanding_kg));
    let p = t.cr.price(&t.rebar);
    t.cr.force_price(&t.rebar, &p.per_tonne);
}

/// Vault invariant: money is never stranded. Assets = idle cash + outstanding debt, and with no
/// loans open the vault's whole value is its cash.
fn assert_vault_consistent(t: &T) {
    let cash = t.usdc.balance(&t.cr.address);
    assert_eq!(t.cr.total_assets(), cash + t.cr.total_debt());
}

// ====================================================================== minting

#[test]
fn mint_pipeline_and_its_guards() {
    let t = setup();
    // Non-KYC owner can't even request.
    let stranger = Address::generate(&t.env);
    blocked!(
        t.pp.try_request_mint(&stranger, &t.wid, &t.rebar, &1_000, &cert(&t, 1)),
        pe::NOT_KYC,
        "non-KYC request"
    );

    let id =
        t.pp.request_mint(&t.owner, &t.wid, &t.rebar, &500_000, &cert(&t, 1));
    blocked!(
        t.pp.try_request_mint(&t.owner, &t.wid, &t.rebar, &500_000, &cert(&t, 1)),
        pe::DUP_CERT,
        "duplicate certificate"
    );
    blocked!(
        t.pp.try_finalize(&id),
        pe::NO_AI,
        "finalize before AI review"
    );
    t.pp.ai_review(&id, &true);
    t.pp.attest_inspection(&id, &true);
    blocked!(
        t.pp.try_finalize(&id),
        pe::NO_CUSTODY,
        "finalize before custody"
    );
    t.pp.attest_custody(&id);
    t.pp.submit_reserve(&t.wid, &400_000); // report covers only 400 t
    blocked!(
        t.pp.try_finalize(&id),
        pe::RESERVE_SHORT,
        "finalize without reserve coverage"
    );
    t.pp.submit_reserve(&t.wid, &500_000);
    t.pp.finalize(&id);

    let lot = t.pp.lot(&id);
    assert_eq!(lot.state, LotState::Active);
    assert_eq!(t.pp.warehouse(&t.wid).outstanding_kg, 500_000);
}

#[test]
fn reserve_report_needs_both_operator_and_inspector() {
    let t = setup();
    // Operator alone signs: must fail.
    let r =
        t.pp.mock_auths(&[MockAuth {
            address: &t.operator,
            invoke: &MockAuthInvoke {
                contract: &t.pp.address,
                fn_name: "submit_reserve",
                args: (t.wid, 1_000i128).into_val(&t.env),
                sub_invokes: &[],
            },
        }])
        .try_submit_reserve(&t.wid, &1_000);
    assert!(r.is_err(), "single-signed reserve report accepted");

    // Both sign: succeeds.
    let args = (t.wid, 1_000i128).into_val(&t.env);
    let inv = MockAuthInvoke {
        contract: &t.pp.address,
        fn_name: "submit_reserve",
        args,
        sub_invokes: &[],
    };
    t.pp.mock_auths(&[
        MockAuth {
            address: &t.operator,
            invoke: &inv,
        },
        MockAuth {
            address: &t.inspector,
            invoke: &inv,
        },
    ])
    .submit_reserve(&t.wid, &1_000);
    assert_eq!(t.pp.warehouse(&t.wid).reserve_kg, 1_000);
}

#[test]
fn only_credit_contract_can_place_a_lien() {
    let t = setup();
    let id = mint(&t, 10_000, 1);
    let attacker = Address::generate(&t.env);
    // The attacker can authorize itself, but it isn't the credit contract.
    let r =
        t.pp.mock_auths(&[MockAuth {
            address: &attacker,
            invoke: &MockAuthInvoke {
                contract: &t.pp.address,
                fn_name: "lock",
                args: (id,).into_val(&t.env),
                sub_invokes: &[],
            },
        }])
        .try_lock(&id);
    assert!(r.is_err());
    assert!(t.pp.lot(&id).lien.is_none());
}

// ====================================================================== credit

#[test]
fn borrow_places_lien_and_blocks_double_pledge_sale_and_redemption() {
    let t = setup();
    let id = mint(&t, 500_000, 1); // 500 t × $600 × 95% = $285,000
    deposit(&t, 250_000 * USDC);
    assert_eq!(t.cr.lot_value(&id), 285_000 * USDC);
    assert_eq!(t.cr.max_borrow(&id), 185_250 * USDC);

    blocked!(
        t.cr.try_open_loan(&t.owner, &id, &(190_000 * USDC)),
        ce::LTV,
        "borrow above LTV"
    );
    let before = t.usdc.balance(&t.owner);
    t.cr.open_loan(&t.owner, &id, &(180_000 * USDC));
    assert_eq!(
        t.usdc.balance(&t.owner) - before,
        178_200 * USDC,
        "net of 1% fee"
    );
    assert_eq!(t.usdc.balance(&t.treasury), 1_800 * USDC);
    assert_eq!(t.pp.lot(&id).lien, Some(t.cr.address.clone()));

    blocked!(
        t.pp.try_transfer(&t.owner, &t.buyer, &id),
        pe::LOCKED,
        "transfer pledged lot"
    );
    blocked!(
        t.cr.try_open_loan(&t.owner, &id, &(1 * USDC)),
        ce::LOAN_EXISTS,
        "second loan on same lot"
    );
    blocked!(
        t.pp.try_request_redemption(&id),
        pe::LOCKED,
        "redeem pledged lot"
    );

    // Lenders can only withdraw what is not lent out.
    let all = t.cr.shares_of(&t.lender);
    blocked!(
        t.cr.try_withdraw(&t.lender, &all),
        ce::CASH,
        "withdraw more than idle cash"
    );
    assert_vault_consistent(&t);
}

#[test]
fn interest_accrues_to_lenders_and_repay_lifts_lien() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);
    t.cr.open_loan(&t.owner, &id, &(100_000 * USDC));
    warp(&t, 365 * DAY);
    let debt = t.cr.debt_of(&id);
    assert!(
        debt > 111_900 * USDC && debt < 112_100 * USDC,
        "~12% APR, got {}",
        debt
    );
    assert_vault_consistent(&t);

    // Partial repay keeps the lien.
    t.cr.repay(&t.owner, &id, &(50_000 * USDC));
    assert!(t.pp.lot(&id).lien.is_some());
    // Full repay (overpay is capped at the exact debt) lifts it in the same call.
    let bal = t.usdc.balance(&t.owner);
    let paid = t.cr.repay(&t.owner, &id, &(1_000_000 * USDC));
    assert_eq!(bal - t.usdc.balance(&t.owner), paid);
    assert!(t.pp.lot(&id).lien.is_none());
    assert_eq!(t.cr.total_debt(), 0);

    // Lender gets principal + interest back.
    let shares = t.cr.shares_of(&t.lender);
    let out = t.cr.withdraw(&t.lender, &shares);
    assert!(out > 261_900 * USDC, "lender earned interest, got {}", out);
    assert_vault_consistent(&t);
}

/// The class of bug KupiaSec found in the EVM version: a loan repaid by someone else, then closed,
/// wrote off the lenders' principal while the USDC sat stranded in Morpho. Here every repayment
/// flows through the vault's own ledger, so a third-party repayment is just a repayment.
#[test]
fn test_no_stranded_funds_on_third_party_repay() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);
    t.cr.open_loan(&t.owner, &id, &(100_000 * USDC));
    warp(&t, 30 * DAY);
    let value_before = t.cr.preview_redeem(&t.cr.shares_of(&t.lender));

    let debt = t.cr.debt_of(&id);
    t.cr.repay(&t.buyer, &id, &(debt + 5 * USDC)); // a stranger pays the loan off (overpay refunded)
    assert!(t.pp.lot(&id).lien.is_none());
    assert_eq!(t.cr.total_debt(), 0);
    assert_eq!(
        t.cr.total_assets(),
        t.usdc.balance(&t.cr.address),
        "nothing stranded"
    );
    assert!(
        t.cr.preview_redeem(&t.cr.shares_of(&t.lender)) >= value_before,
        "no loss booked"
    );
}

#[test]
fn price_agent_is_bounded() {
    let t = setup();
    let updater = t.admin.clone(); // admin doubles as updater in this fixture
    let _ = updater;
    blocked!(
        t.cr.try_set_price(&t.rebar, &(610 * USDC)),
        ce::PRICE_SOON,
        "update inside min interval"
    );
    t.env.ledger().set_timestamp(T0 + 601);
    blocked!(
        t.cr.try_set_price(&t.rebar, &(700 * USDC)),
        ce::PRICE_MOVE,
        "move over 10%"
    );
    t.cr.set_price(&t.rebar, &(650 * USDC));
    assert_eq!(t.cr.price(&t.rebar).per_tonne, 650 * USDC);
}

// ====================================================================== market

#[test]
fn sell_pledged_lot_pays_off_loan_atomically() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);
    t.cr.open_loan(&t.owner, &id, &(180_000 * USDC));
    warp(&t, 30 * DAY);

    let price = 305_000 * USDC;
    t.mk.list(&t.owner, &id, &price);
    let debt = t.cr.debt_of(&id);
    let fee = price * 25 / 10_000;
    let seller_before = t.usdc.balance(&t.owner);
    let treasury_before = t.usdc.balance(&t.treasury);

    t.mk.buy(&t.buyer, &id, &price);

    assert_eq!(t.pp.lot(&id).owner, t.buyer);
    assert!(t.pp.lot(&id).lien.is_none());
    assert_eq!(t.cr.debt_of(&id), 0);
    assert_eq!(t.usdc.balance(&t.owner) - seller_before, price - debt - fee);
    assert_eq!(t.usdc.balance(&t.treasury) - treasury_before, fee);
    let ix = t.mk.index(&t.rebar).unwrap();
    assert_eq!(ix.last_per_tonne, 610 * USDC);
    assert_eq!(ix.trades, 1);
    assert_eq!(t.usdc.balance(&t.mk.address), 0, "market escrow ends empty");
    assert_vault_consistent(&t);
    // Lender's position is worth more than they put in.
    assert!(t.cr.preview_redeem(&t.cr.shares_of(&t.lender)) > 250_000 * USDC);
}

#[test]
fn sale_below_debt_and_stale_listings_are_rejected() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);
    t.cr.open_loan(&t.owner, &id, &(180_000 * USDC));
    t.mk.list(&t.owner, &id, &(150_000 * USDC));
    blocked!(
        t.mk.try_buy(&t.buyer, &id, &(150_000 * USDC)),
        me::BELOW_DEBT,
        "sale price below debt"
    );

    // Unpledged lot, listed, then moved off-market: the old listing can't be executed.
    let id2 = mint(&t, 10_000, 2);
    t.mk.list(&t.owner, &id2, &(6_000 * USDC));
    let other = Address::generate(&t.env);
    t.pp.set_kyc(&other, &true);
    t.pp.transfer(&t.owner, &other, &id2);
    blocked!(
        t.mk.try_buy(&t.buyer, &id2, &(6_000 * USDC)),
        me::STALE,
        "stale listing"
    );
}

// ====================================================================== reserve guard

#[test]
fn reserve_breach_freezes_everything_until_covered() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);

    t.pp.submit_reserve(&t.wid, &450_000); // 50 t missing
    assert!(t.pp.warehouse(&t.wid).frozen);
    blocked!(
        t.pp.try_transfer(&t.owner, &t.buyer, &id),
        pe::FROZEN,
        "transfer at frozen warehouse"
    );
    blocked!(
        t.cr.try_open_loan(&t.owner, &id, &(1_000 * USDC)),
        pe::FROZEN,
        "borrow at frozen warehouse"
    );
    blocked!(
        t.pp.try_request_redemption(&id),
        pe::FROZEN,
        "redeem at frozen warehouse"
    );
    assert!(
        t.pp.try_unfreeze(&t.wid).is_err(),
        "can't unfreeze while short"
    );

    t.pp.submit_reserve(&t.wid, &500_000);
    t.pp.unfreeze(&t.wid);
    t.pp.transfer(&t.owner, &t.buyer, &id);
}

#[test]
fn stale_reserve_report_can_be_frozen_by_anyone() {
    let t = setup();
    mint(&t, 10_000, 1);
    t.env.ledger().set_timestamp(T0 + 3 * DAY);
    assert!(t.pp.poke(&t.wid));
    assert!(t.pp.warehouse(&t.wid).frozen);
}

// ====================================================================== liquidation

#[test]
fn liquidation_makes_lenders_whole_and_requires_kyc() {
    let t = setup();
    let id = mint(&t, 500_000, 1);
    deposit(&t, 250_000 * USDC);
    t.cr.open_loan(&t.owner, &id, &(180_000 * USDC));
    blocked!(
        t.cr.try_liquidate(&t.liquidator, &id, &(300_000 * USDC)),
        ce::HEALTHY,
        "liquidate healthy loan"
    );

    t.cr.force_price(&t.rebar, &(420 * USDC)); // value $199,500; debt/value > 80%
    blocked!(
        t.cr.try_liquidate(&t.liquidator, &id, &(300_000 * USDC)),
        pe::NOT_KYC,
        "non-KYC liquidator"
    );

    t.pp.set_kyc(&t.liquidator, &true);
    let assets_before = t.cr.total_assets();
    let liq_before = t.usdc.balance(&t.liquidator);
    let paid = t.cr.liquidate(&t.liquidator, &id, &(300_000 * USDC));
    assert_eq!(
        liq_before - t.usdc.balance(&t.liquidator),
        paid,
        "excess refunded"
    );
    assert_eq!(t.pp.lot(&id).owner, t.liquidator);
    assert!(t.pp.lot(&id).lien.is_none());
    assert_eq!(t.cr.total_debt(), 0);
    assert_eq!(
        t.cr.total_assets(),
        assets_before,
        "debt converted to cash 1:1"
    );
    assert_eq!(t.cr.total_assets(), t.usdc.balance(&t.cr.address));
    assert!(paid >= 180_000 * USDC);
}

// ====================================================================== redemption

#[test]
fn redemption_burns_on_release() {
    let t = setup();
    let id = mint(&t, 20_000, 1);
    t.pp.request_redemption(&id);
    blocked!(
        t.pp.try_transfer(&t.owner, &t.buyer, &id),
        pe::BAD_STATE,
        "transfer while redeeming"
    );
    t.pp.confirm_release(&id);
    assert_eq!(t.pp.lot(&id).state, LotState::Burned);
    assert_eq!(t.pp.warehouse(&t.wid).outstanding_kg, 0);
    let _ = (&t.usdc_admin, &t.inspector);
}
