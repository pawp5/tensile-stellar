#![no_std]
//! Tensile Market (Soroban): delivery-versus-payment for Material Passports.
//!
//! A buyer's single `buy` call pays off any loan on the lot, pays the protocol fee, pays the
//! seller the rest and moves title, all atomically. If any leg fails, nothing happens.
//! Every settled trade also updates a trade-based price index per material.

use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contractclient, contracterror, contractevent, contractimpl, contracttype,
    panic_with_error, token, vec, Address, BytesN, Env, IntoVal, Symbol,
};

const DAY_LEDGERS: u32 = 17_280;
const BUMP_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const BUMP_TO: u32 = 120 * DAY_LEDGERS;
const BPS: i128 = 10_000;

// ------------------------------------------------------------------ external interfaces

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
    fn approve(env: Env, owner: Address, spender: Option<Address>, lot_id: u64);
    fn transfer_from(env: Env, spender: Address, from: Address, to: Address, lot_id: u64);
}

#[contractclient(name = "CreditClient")]
pub trait CreditInterface {
    fn debt_of(env: Env, lot_id: u64) -> i128;
    fn repay(env: Env, payer: Address, lot_id: u64, amount: i128) -> i128;
}

// ------------------------------------------------------------------ types

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    InvalidAmount = 1,
    NotOwner = 2,
    NoListing = 3,
    StaleListing = 4,
    PriceAboveMax = 5,
    PriceBelowDebt = 6,
    InvalidFee = 7,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Listing {
    pub seller: Address,
    pub price: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexPoint {
    pub last_per_tonne: i128,
    pub trades: u32,
    pub volume_kg: i128,
    pub notional: i128, // Σ price, for VWAP = notional * 1000 / volume_kg
    pub ts: u64,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    Admin,
    Passport,
    Credit,
    Token,
    Treasury,
    FeeBps,
    Listing(u64),
    Index(Symbol),
}

#[contractevent(topics = ["market", "listed"])]
pub struct Listed {
    #[topic]
    pub lot: u64,
    pub seller: Address,
    pub price: i128,
}

#[contractevent(topics = ["market", "sold"])]
pub struct Sold {
    #[topic]
    pub lot: u64,
    pub seller: Address,
    pub buyer: Address,
    pub price: i128,
    pub loan_paid: i128,
    pub fee: i128,
}

#[contract]
pub struct Market;

#[contractimpl]
impl Market {
    pub fn __constructor(
        env: Env,
        admin: Address,
        passport: Address,
        credit: Address,
        token: Address,
        treasury: Address,
        fee_bps: i128,
    ) {
        if !(0..=200).contains(&fee_bps) {
            panic_with_error!(&env, Error::InvalidFee);
        }
        let s = env.storage().instance();
        s.set(&Key::Admin, &admin);
        s.set(&Key::Passport, &passport);
        s.set(&Key::Credit, &credit);
        s.set(&Key::Token, &token);
        s.set(&Key::Treasury, &treasury);
        s.set(&Key::FeeBps, &fee_bps);
    }

    /// List a lot (it may be pledged; the sale will pay the loan off). Approves the market for
    /// this lot in the same call.
    pub fn list(env: Env, seller: Address, lot_id: u64, price: i128) {
        seller.require_auth();
        if price <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        let pp = Self::pp(&env);
        if pp.lot(&lot_id).owner != seller {
            panic_with_error!(&env, Error::NotOwner);
        }
        pp.approve(&seller, &Some(env.current_contract_address()), &lot_id);
        let k = Key::Listing(lot_id);
        env.storage().persistent().set(
            &k,
            &Listing {
                seller: seller.clone(),
                price,
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
        env.storage().instance().extend_ttl(BUMP_THRESHOLD, BUMP_TO);
        Listed {
            lot: lot_id,
            seller,
            price,
        }
        .publish(&env);
    }

    pub fn cancel(env: Env, seller: Address, lot_id: u64) {
        seller.require_auth();
        let l = Self::listing(env.clone(), lot_id);
        if l.seller != seller {
            panic_with_error!(&env, Error::NotOwner);
        }
        env.storage().persistent().remove(&Key::Listing(lot_id));
    }

    /// Atomic DvP. `max_price` protects the buyer from a listing being repriced underneath them.
    pub fn buy(env: Env, buyer: Address, lot_id: u64, max_price: i128) {
        buyer.require_auth();
        let l = Self::listing(env.clone(), lot_id);
        if l.price > max_price {
            panic_with_error!(&env, Error::PriceAboveMax);
        }
        let pp = Self::pp(&env);
        let lot = pp.lot(&lot_id);
        if lot.owner != l.seller {
            // The lot moved since it was listed (sold elsewhere, liquidated...). Listing is dead.
            panic_with_error!(&env, Error::StaleListing);
        }

        let s = env.storage().instance();
        let fee_bps: i128 = s.get(&Key::FeeBps).unwrap();
        let fee = l.price * fee_bps / BPS;
        let credit = CreditClient::new(&env, &s.get::<Key, Address>(&Key::Credit).unwrap());
        let tok = token::TokenClient::new(&env, &s.get::<Key, Address>(&Key::Token).unwrap());
        let treasury: Address = s.get(&Key::Treasury).unwrap();

        // 1. The buyer pays exactly the listing price into escrow. (A fixed amount, so the
        //    buyer's signature can't be invalidated by interest accruing before execution.)
        let me = env.current_contract_address();
        tok.transfer(&buyer, &me, &l.price);
        // 2. Pay off the loan from escrow; this lifts the lien.
        let debt = credit.debt_of(&lot_id);
        let mut loan_paid = 0;
        if debt > 0 {
            if l.price < debt + fee {
                panic_with_error!(&env, Error::PriceBelowDebt);
            }
            // The credit contract pulls `debt` from the market's escrow; pre-authorize exactly
            // that one token transfer on the market's behalf.
            env.authorize_as_current_contract(vec![
                &env,
                InvokerContractAuthEntry::Contract(SubContractInvocation {
                    context: ContractContext {
                        contract: tok.address.clone(),
                        fn_name: Symbol::new(&env, "transfer"),
                        args: (me.clone(), credit.address.clone(), debt).into_val(&env),
                    },
                    sub_invocations: vec![&env],
                }),
            ]);
            loan_paid = credit.repay(&me, &lot_id, &debt);
        }
        // 3. Fee, 4. seller proceeds. Escrow ends empty.
        if fee > 0 {
            tok.transfer(&me, &treasury, &fee);
        }
        let proceeds = l.price - loan_paid - fee;
        if proceeds > 0 {
            tok.transfer(&me, &l.seller, &proceeds);
        }
        // 5. Title.
        pp.transfer_from(&env.current_contract_address(), &l.seller, &buyer, &lot_id);
        env.storage().persistent().remove(&Key::Listing(lot_id));

        // 6. Trade-based price index.
        let ik = Key::Index(lot.material.clone());
        let mut ix: IndexPoint = env.storage().persistent().get(&ik).unwrap_or(IndexPoint {
            last_per_tonne: 0,
            trades: 0,
            volume_kg: 0,
            notional: 0,
            ts: 0,
        });
        ix.last_per_tonne = l.price * 1_000 / lot.kg;
        ix.trades += 1;
        ix.volume_kg += lot.kg;
        ix.notional += l.price;
        ix.ts = env.ledger().timestamp();
        env.storage().persistent().set(&ik, &ix);
        env.storage()
            .persistent()
            .extend_ttl(&ik, BUMP_THRESHOLD, BUMP_TO);

        Sold {
            lot: lot_id,
            seller: l.seller,
            buyer,
            price: l.price,
            loan_paid,
            fee,
        }
        .publish(&env);
    }

    pub fn listing(env: Env, lot_id: u64) -> Listing {
        match env.storage().persistent().get(&Key::Listing(lot_id)) {
            Some(l) => l,
            None => panic_with_error!(&env, Error::NoListing),
        }
    }

    pub fn index(env: Env, material: Symbol) -> Option<IndexPoint> {
        env.storage().persistent().get(&Key::Index(material))
    }

    fn pp(env: &Env) -> PassportClient<'_> {
        let a: Address = env.storage().instance().get(&Key::Passport).unwrap();
        PassportClient::new(env, &a)
    }
}
