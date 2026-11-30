#![no_std]
//! Tensile Credit (Soroban).
//!
//! Lenders deposit a Stellar stablecoin (USDC via its Stellar Asset Contract) into one vault and
//! receive shares. Owners of active Material Passports borrow against them; the lot gets a lien in
//! the passport contract, so it can't be sold, pledged again or redeemed until the loan is closed.
//!
//! On EVM, Tensile routed loans through Morpho Blue. Stellar has no Morpho, so the vault and the
//! loans live in this one contract. That also removes a whole class of bug: there is no external
//! market where debt can be repaid behind the vault's back, so every repayment, payoff and
//! liquidation updates the same ledger in the same call (see `test_no_stranded_funds_*`).
//!
//! Interest uses a global borrow index (compound-style). total_assets = cash + Σ debt, so lender
//! shares accrue interest continuously and new depositors can't take interest earned before them.

use soroban_sdk::{
    contract, contractclient, contracterror, contractevent, contractimpl, contracttype,
    panic_with_error, token, Address, BytesN, Env, Symbol,
};

const DAY_LEDGERS: u32 = 17_280;
const BUMP_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const BUMP_TO: u32 = 120 * DAY_LEDGERS;
const WAD: i128 = 1_000_000_000_000_000_000; // 1e18
const BPS: i128 = 10_000;
const YEAR: i128 = 31_536_000;
const VIRTUAL_SHARES: i128 = 1_000;
const VIRTUAL_ASSETS: i128 = 1;

// ------------------------------------------------------------------ passport interface
// Mirror of the passport's types (same names and field order, so they decode identically).

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum LotState {
    Requested = 0,
    Active = 1,
    Redeeming = 2,
    Burned = 3,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lot {
    pub owner: Address,
    pub warehouse: u32,
    pub material: Symbol,
    pub kg: i128,
    pub cert_hash: BytesN<32>,
    pub state: LotState,
    pub ai_ok: bool,
    pub inspected: bool,
    pub custody: bool,
    pub lien: Option<Address>,
    pub approved: Option<Address>,
}

#[contractclient(name = "PassportClient")]
pub trait PassportInterface {
    fn lot(env: Env, lot_id: u64) -> Lot;
    fn lock(env: Env, lot_id: u64);
    fn unlock(env: Env, lot_id: u64);
    fn lien_transfer(env: Env, lot_id: u64, to: Address);
}

// ------------------------------------------------------------------ types

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidAmount = 1,
    NotOwner = 2,
    LotNotActive = 3,
    LoanExists = 4,
    NoLoan = 5,
    NoPrice = 6,
    PriceStale = 7,
    PriceMoveTooLarge = 8,
    PriceTooSoon = 9,
    ExceedsLtv = 10,
    InsufficientCash = 11,
    InsufficientShares = 12,
    Healthy = 13,
    InvalidConfig = 14,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub ltv_bps: i128,            // max borrow vs lot value (6500 = 65%)
    pub liq_bps: i128,            // liquidatable when debt > value * liq_bps (8000 = 80%)
    pub apr_bps: i128,            // borrow APR (1200 = 12%)
    pub orig_fee_bps: i128,       // origination fee, kept by the treasury (100 = 1%)
    pub haircut_bps: i128,        // regional/liquidity haircut applied to the reference price
    pub max_price_move_bps: i128, // per-update bound for the price updater (1000 = 10%)
    pub min_price_interval: u64,  // seconds between bounded updates
    pub max_price_age: u64,       // borrowing needs a price younger than this
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Price {
    pub per_tonne: i128, // stablecoin base units per tonne
    pub ts: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Loan {
    pub borrower: Address,
    pub scaled_debt: i128, // debt / borrow_index, WAD-scaled
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Admin,
    PriceUpdater,
    Treasury,
    Passport,
    Token,
    Config,
    Index,
    IndexTs,
    TotalScaled,
    TotalShares,
    Shares(Address),
    Price(Symbol),
    Loan(u64),
}

// ------------------------------------------------------------------ events

#[contractevent(topics = ["vault", "deposit"])]
pub struct Deposited {
    #[topic]
    pub lender: Address,
    pub assets: i128,
    pub shares: i128,
}

#[contractevent(topics = ["vault", "withdraw"])]
pub struct Withdrawn {
    #[topic]
    pub lender: Address,
    pub assets: i128,
    pub shares: i128,
}

#[contractevent(topics = ["loan", "opened"])]
pub struct LoanOpened {
    #[topic]
    pub lot: u64,
    pub borrower: Address,
    pub amount: i128,
    pub fee: i128,
}

#[contractevent(topics = ["loan", "repaid"])]
pub struct LoanRepaid {
    #[topic]
    pub lot: u64,
    pub payer: Address,
    pub amount: i128,
    pub remaining: i128,
}

#[contractevent(topics = ["loan", "liquidated"])]
pub struct LoanLiquidated {
    #[topic]
    pub lot: u64,
    pub liquidator: Address,
    pub debt_paid: i128,
}

#[contractevent(topics = ["price", "set"])]
pub struct PriceSet {
    #[topic]
    pub material: Symbol,
    pub per_tonne: i128,
}

// ------------------------------------------------------------------ contract

#[contract]
pub struct Credit;

#[contractimpl]
impl Credit {
    pub fn __constructor(
        env: Env,
        admin: Address,
        passport: Address,
        token: Address,
        treasury: Address,
        price_updater: Address,
        config: Config,
    ) {
        Self::check_config(&env, &config);
        let s = env.storage().instance();
        s.set(&Key::Admin, &admin);
        s.set(&Key::Passport, &passport);
        s.set(&Key::Token, &token);
        s.set(&Key::Treasury, &treasury);
        s.set(&Key::PriceUpdater, &price_updater);
        s.set(&Key::Config, &config);
        s.set(&Key::Index, &WAD);
        s.set(&Key::IndexTs, &env.ledger().timestamp());
        s.set(&Key::TotalScaled, &0i128);
        s.set(&Key::TotalShares, &0i128);
    }

    // ---------------------------------------------------------- admin / risk

    pub fn set_config(env: Env, config: Config) {
        Self::admin(&env).require_auth();
        Self::check_config(&env, &config);
        Self::accrue(&env);
        env.storage().instance().set(&Key::Config, &config);
    }

    /// Bounded update by the price agent: at most `max_price_move_bps` per update and at most one
    /// update per `min_price_interval`. The first price for a material must come from the admin.
    pub fn set_price(env: Env, material: Symbol, per_tonne: i128) {
        let updater: Address = env.storage().instance().get(&Key::PriceUpdater).unwrap();
        updater.require_auth();
        if per_tonne <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        let c = Self::cfg(&env);
        let k = Key::Price(material.clone());
        let prev: Price = match env.storage().persistent().get(&k) {
            Some(p) => p,
            None => panic_with_error!(&env, Error::NoPrice),
        };
        if env.ledger().timestamp() < prev.ts + c.min_price_interval {
            panic_with_error!(&env, Error::PriceTooSoon);
        }
        let diff = (per_tonne - prev.per_tonne).abs();
        if diff * BPS > prev.per_tonne * c.max_price_move_bps {
            panic_with_error!(&env, Error::PriceMoveTooLarge);
        }
        Self::write_price(&env, material, per_tonne);
    }

    /// Admin override (initial listing of a material, or an emergency correction).
    pub fn force_price(env: Env, material: Symbol, per_tonne: i128) {
        Self::admin(&env).require_auth();
        if per_tonne <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::write_price(&env, material, per_tonne);
    }

    // ---------------------------------------------------------- lenders

    pub fn deposit(env: Env, lender: Address, assets: i128) -> i128 {
        lender.require_auth();
        if assets <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::accrue(&env);
        let shares = Self::to_shares(&env, assets);
        if shares <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::tok(&env).transfer(&lender, &env.current_contract_address(), &assets);
        Self::add_shares(&env, &lender, shares);
        Deposited {
            lender,
            assets,
            shares,
        }
        .publish(&env);
        shares
    }

    /// Redeem shares for stablecoin. Capped by idle cash: money that is out on loan comes back as
    /// borrowers repay.
    pub fn withdraw(env: Env, lender: Address, shares: i128) -> i128 {
        lender.require_auth();
        if shares <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::accrue(&env);
        let bal = Self::shares_of(env.clone(), lender.clone());
        if shares > bal {
            panic_with_error!(&env, Error::InsufficientShares);
        }
        let assets = Self::to_assets(&env, shares);
        if assets > Self::cash(&env) {
            panic_with_error!(&env, Error::InsufficientCash);
        }
        Self::add_shares(&env, &lender, -shares);
        Self::tok(&env).transfer(&env.current_contract_address(), &lender, &assets);
        Withdrawn {
            lender,
            assets,
            shares,
        }
        .publish(&env);
        assets
    }

    // ---------------------------------------------------------- borrowers

    pub fn open_loan(env: Env, borrower: Address, lot_id: u64, amount: i128) {
        borrower.require_auth();
        if amount <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        if env.storage().persistent().has(&Key::Loan(lot_id)) {
            panic_with_error!(&env, Error::LoanExists);
        }
        Self::accrue(&env);
        let pp = Self::pp(&env);
        let lot = pp.lot(&lot_id);
        if lot.owner != borrower {
            panic_with_error!(&env, Error::NotOwner);
        }
        if lot.state != LotState::Active {
            panic_with_error!(&env, Error::LotNotActive);
        }
        let c = Self::cfg(&env);
        let value = Self::value_fresh(&env, &lot, &c);
        if amount * BPS > value * c.ltv_bps {
            panic_with_error!(&env, Error::ExceedsLtv);
        }
        if amount > Self::cash(&env) {
            panic_with_error!(&env, Error::InsufficientCash);
        }

        // Lien first: if the lot is already pledged, frozen or not ours, this reverts everything.
        pp.lock(&lot_id);

        let idx = Self::index(&env);
        let scaled = Self::div_up(amount * WAD, idx);
        Self::put_loan(
            &env,
            lot_id,
            &Loan {
                borrower: borrower.clone(),
                scaled_debt: scaled,
            },
        );
        Self::add_total_scaled(&env, scaled);

        let fee = amount * c.orig_fee_bps / BPS;
        let t = Self::tok(&env);
        let me = env.current_contract_address();
        if fee > 0 {
            let treasury: Address = env.storage().instance().get(&Key::Treasury).unwrap();
            t.transfer(&me, &treasury, &fee);
        }
        t.transfer(&me, &borrower, &(amount - fee));
        LoanOpened {
            lot: lot_id,
            borrower,
            amount,
            fee,
        }
        .publish(&env);
    }

    /// Anyone may repay any loan (the marketplace uses this to pay off a lot during a sale).
    /// Exactly `amount` is pulled from the payer (so the signed authorization never depends on
    /// interest accrued between simulation and execution); anything above the debt is refunded in
    /// the same call. When the debt hits zero the lien is lifted. Returns the amount applied.
    pub fn repay(env: Env, payer: Address, lot_id: u64, amount: i128) -> i128 {
        payer.require_auth();
        if amount <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::accrue(&env);
        let mut loan = Self::loan(env.clone(), lot_id);
        let idx = Self::index(&env);
        let debt = Self::div_up(loan.scaled_debt * idx, WAD);
        let pay = if amount >= debt { debt } else { amount };

        let t = Self::tok(&env);
        let me = env.current_contract_address();
        t.transfer(&payer, &me, &amount);
        if amount > pay {
            t.transfer(&me, &payer, &(amount - pay));
        }

        let remaining;
        if pay == debt {
            Self::add_total_scaled(&env, -loan.scaled_debt);
            env.storage().persistent().remove(&Key::Loan(lot_id));
            Self::pp(&env).unlock(&lot_id);
            remaining = 0;
        } else {
            let burn = pay * WAD / idx; // round down: the borrower never gets more credit than paid
            loan.scaled_debt -= burn;
            Self::add_total_scaled(&env, -burn);
            remaining = Self::div_up(loan.scaled_debt * idx, WAD);
            Self::put_loan(&env, lot_id, &loan);
        }
        LoanRepaid {
            lot: lot_id,
            payer,
            amount: pay,
            remaining,
        }
        .publish(&env);
        pay
    }

    /// Liquidation as a backstop purchase: when debt exceeds `liq_bps` of the lot's value, a KYC'd
    /// buyer pays the full debt and receives the lot. Lenders are made whole in the same call.
    /// The liquidator sends `max_repay` (fixed, so its signature stays valid while interest
    /// accrues); the excess over the debt is refunded.
    pub fn liquidate(env: Env, liquidator: Address, lot_id: u64, max_repay: i128) -> i128 {
        liquidator.require_auth();
        Self::accrue(&env);
        let loan = Self::loan(env.clone(), lot_id);
        let pp = Self::pp(&env);
        let lot = pp.lot(&lot_id);
        let c = Self::cfg(&env);
        let value = Self::value_any(&env, &lot, &c);
        let debt = Self::div_up(loan.scaled_debt * Self::index(&env), WAD);
        if debt * BPS <= value * c.liq_bps {
            panic_with_error!(&env, Error::Healthy);
        }
        if max_repay < debt {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        let t = Self::tok(&env);
        let me = env.current_contract_address();
        t.transfer(&liquidator, &me, &max_repay);
        if max_repay > debt {
            t.transfer(&me, &liquidator, &(max_repay - debt));
        }
        Self::add_total_scaled(&env, -loan.scaled_debt);
        env.storage().persistent().remove(&Key::Loan(lot_id));
        pp.lien_transfer(&lot_id, &liquidator); // reverts if liquidator isn't KYC'd or warehouse frozen
        LoanLiquidated {
            lot: lot_id,
            liquidator,
            debt_paid: debt,
        }
        .publish(&env);
        debt
    }

    // ---------------------------------------------------------- views

    pub fn debt_of(env: Env, lot_id: u64) -> i128 {
        match env
            .storage()
            .persistent()
            .get::<Key, Loan>(&Key::Loan(lot_id))
        {
            Some(l) => Self::div_up(l.scaled_debt * Self::index_now(&env), WAD),
            None => 0,
        }
    }

    pub fn loan(env: Env, lot_id: u64) -> Loan {
        let k = Key::Loan(lot_id);
        match env.storage().persistent().get(&k) {
            Some(l) => {
                env.storage()
                    .persistent()
                    .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
                l
            }
            None => panic_with_error!(&env, Error::NoLoan),
        }
    }

    /// Value used for borrowing: kg × price/tonne × (1 − haircut).
    pub fn lot_value(env: Env, lot_id: u64) -> i128 {
        let lot = Self::pp(&env).lot(&lot_id);
        let c = Self::cfg(&env);
        Self::value_any(&env, &lot, &c)
    }

    pub fn max_borrow(env: Env, lot_id: u64) -> i128 {
        let c = Self::cfg(&env);
        Self::lot_value(env, lot_id) * c.ltv_bps / BPS
    }

    pub fn price(env: Env, material: Symbol) -> Price {
        match env.storage().persistent().get(&Key::Price(material)) {
            Some(p) => p,
            None => panic_with_error!(&env, Error::NoPrice),
        }
    }

    pub fn total_assets(env: Env) -> i128 {
        Self::cash(&env) + Self::total_debt_inner(&env)
    }

    pub fn total_debt(env: Env) -> i128 {
        Self::total_debt_inner(&env)
    }

    pub fn total_shares(env: Env) -> i128 {
        env.storage().instance().get(&Key::TotalShares).unwrap()
    }

    pub fn shares_of(env: Env, lender: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&Key::Shares(lender))
            .unwrap_or(0)
    }

    pub fn preview_redeem(env: Env, shares: i128) -> i128 {
        let ts = Self::total_shares(env.clone());
        shares * (Self::total_assets(env.clone()) + VIRTUAL_ASSETS) / (ts + VIRTUAL_SHARES)
    }

    pub fn config(env: Env) -> Config {
        Self::cfg(&env)
    }

    // ---------------------------------------------------------- internals

    fn check_config(env: &Env, c: &Config) {
        let ok = c.ltv_bps > 0
            && c.ltv_bps < c.liq_bps
            && c.liq_bps < BPS
            && c.apr_bps >= 0
            && c.apr_bps <= 10_000
            && c.orig_fee_bps >= 0
            && c.orig_fee_bps <= 500
            && c.haircut_bps >= 0
            && c.haircut_bps < BPS
            && c.max_price_move_bps > 0
            && c.max_price_move_bps <= 5_000;
        if !ok {
            panic_with_error!(env, Error::InvalidConfig);
        }
    }

    fn write_price(env: &Env, material: Symbol, per_tonne: i128) {
        let k = Key::Price(material.clone());
        env.storage().persistent().set(
            &k,
            &Price {
                per_tonne,
                ts: env.ledger().timestamp(),
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
        PriceSet {
            material,
            per_tonne,
        }
        .publish(env);
    }

    fn value_any(env: &Env, lot: &Lot, c: &Config) -> i128 {
        let p: Price = match env
            .storage()
            .persistent()
            .get(&Key::Price(lot.material.clone()))
        {
            Some(p) => p,
            None => panic_with_error!(env, Error::NoPrice),
        };
        lot.kg * p.per_tonne / 1_000 * (BPS - c.haircut_bps) / BPS
    }

    fn value_fresh(env: &Env, lot: &Lot, c: &Config) -> i128 {
        let p: Price = match env
            .storage()
            .persistent()
            .get(&Key::Price(lot.material.clone()))
        {
            Some(p) => p,
            None => panic_with_error!(env, Error::NoPrice),
        };
        if env.ledger().timestamp() > p.ts + c.max_price_age {
            panic_with_error!(env, Error::PriceStale);
        }
        Self::value_any(env, lot, c)
    }

    fn accrue(env: &Env) {
        let idx = Self::index_now(env);
        let s = env.storage().instance();
        s.set(&Key::Index, &idx);
        s.set(&Key::IndexTs, &env.ledger().timestamp());
        s.extend_ttl(BUMP_THRESHOLD, BUMP_TO);
    }

    fn index_now(env: &Env) -> i128 {
        let s = env.storage().instance();
        let idx: i128 = s.get(&Key::Index).unwrap();
        let ts: u64 = s.get(&Key::IndexTs).unwrap();
        let now = env.ledger().timestamp();
        if now <= ts {
            return idx;
        }
        let c: Config = s.get(&Key::Config).unwrap();
        let dt = (now - ts) as i128;
        idx + idx * c.apr_bps / BPS * dt / YEAR
    }

    fn index(env: &Env) -> i128 {
        env.storage().instance().get(&Key::Index).unwrap()
    }

    fn total_debt_inner(env: &Env) -> i128 {
        let ts: i128 = env.storage().instance().get(&Key::TotalScaled).unwrap();
        Self::div_up(ts * Self::index_now(env), WAD)
    }

    fn cash(env: &Env) -> i128 {
        Self::tok(env).balance(&env.current_contract_address())
    }

    fn to_shares(env: &Env, assets: i128) -> i128 {
        let ts = Self::total_shares(env.clone());
        assets * (ts + VIRTUAL_SHARES) / (Self::total_assets(env.clone()) + VIRTUAL_ASSETS)
    }

    fn to_assets(env: &Env, shares: i128) -> i128 {
        Self::preview_redeem(env.clone(), shares)
    }

    fn add_shares(env: &Env, who: &Address, delta: i128) {
        let k = Key::Shares(who.clone());
        let bal: i128 = env.storage().persistent().get(&k).unwrap_or(0);
        env.storage().persistent().set(&k, &(bal + delta));
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
        let ts: i128 = env.storage().instance().get(&Key::TotalShares).unwrap();
        env.storage()
            .instance()
            .set(&Key::TotalShares, &(ts + delta));
    }

    fn add_total_scaled(env: &Env, delta: i128) {
        let ts: i128 = env.storage().instance().get(&Key::TotalScaled).unwrap();
        let n = ts + delta;
        env.storage()
            .instance()
            .set(&Key::TotalScaled, &(if n < 0 { 0 } else { n }));
    }

    fn put_loan(env: &Env, id: u64, l: &Loan) {
        let k = Key::Loan(id);
        env.storage().persistent().set(&k, l);
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
    }

    fn div_up(a: i128, b: i128) -> i128 {
        (a + b - 1) / b
    }

    fn admin(env: &Env) -> Address {
        env.storage().instance().get(&Key::Admin).unwrap()
    }

    fn cfg(env: &Env) -> Config {
        env.storage().instance().get(&Key::Config).unwrap()
    }

    fn pp(env: &Env) -> PassportClient<'_> {
        let a: Address = env.storage().instance().get(&Key::Passport).unwrap();
        PassportClient::new(env, &a)
    }

    fn tok(env: &Env) -> token::TokenClient<'_> {
        let a: Address = env.storage().instance().get(&Key::Token).unwrap();
        token::TokenClient::new(env, &a)
    }
}
