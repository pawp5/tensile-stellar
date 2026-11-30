#![no_std]
//! Tensile Material Passport (Soroban).
//!
//! One contract holds the whole physical-asset side of Tensile:
//! - KYC allow-list and protocol contract whitelist
//! - warehouses, each with an operator, an inspector and a co-signed proof-of-reserve
//! - lots (Material Passports): request -> AI review -> inspection -> custody -> reserve check -> active
//! - the lien: while a lending contract holds a lock, the lot cannot move or be redeemed
//! - redemption: "no burn, no release" — the operator's release confirmation is what burns the lot
//! - the reserve guard: anyone can freeze a warehouse whose reserve report is short or stale

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error, Address,
    BytesN, Env, Symbol,
};

const DAY_LEDGERS: u32 = 17_280;
const BUMP_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const BUMP_TO: u32 = 120 * DAY_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    AlreadySet = 1,
    NotKyc = 2,
    UnknownWarehouse = 3,
    UnknownLot = 4,
    DuplicateCertificate = 5,
    BadState = 6,
    MissingAiReview = 7,
    MissingInspection = 8,
    MissingCustody = 9,
    WarehouseFrozen = 10,
    ReserveStale = 11,
    ReserveInsufficient = 12,
    Locked = 13,
    NotOwner = 14,
    NotLienHolder = 15,
    NotApproved = 16,
    InvalidAmount = 17,
    NotCovered = 18,
    NotCreditContract = 19,
}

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
pub struct Warehouse {
    pub operator: Address,
    pub inspector: Address,
    pub reserve_kg: i128,
    pub reserve_ts: u64,
    pub outstanding_kg: i128,
    pub max_staleness: u64,
    pub frozen: bool,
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

#[contracttype]
#[derive(Clone)]
enum Key {
    Admin,
    AiAgent,
    Credit,
    NextWarehouse,
    NextLot,
    Kyc(Address),
    Warehouse(u32),
    Lot(u64),
    Cert(BytesN<32>),
}

// ------------------------------------------------------------------ events

#[contractevent(topics = ["lot", "requested"])]
pub struct LotRequested {
    #[topic]
    pub lot: u64,
    pub owner: Address,
    pub warehouse: u32,
    pub kg: i128,
}

#[contractevent(topics = ["lot", "minted"])]
pub struct LotMinted {
    #[topic]
    pub lot: u64,
    pub owner: Address,
    pub kg: i128,
}

#[contractevent(topics = ["lot", "transfer"])]
pub struct LotTransferred {
    #[topic]
    pub lot: u64,
    pub from: Address,
    pub to: Address,
}

#[contractevent(topics = ["lot", "lien"])]
pub struct LienChanged {
    #[topic]
    pub lot: u64,
    pub holder: Option<Address>,
}

#[contractevent(topics = ["lot", "burned"])]
pub struct LotBurned {
    #[topic]
    pub lot: u64,
    pub kg: i128,
}

#[contractevent(topics = ["reserve", "report"])]
pub struct ReserveReported {
    #[topic]
    pub warehouse: u32,
    pub reserve_kg: i128,
    pub outstanding_kg: i128,
}

#[contractevent(topics = ["warehouse", "frozen"])]
pub struct WarehouseFrozenEv {
    #[topic]
    pub warehouse: u32,
    pub frozen: bool,
}

// ------------------------------------------------------------------ contract

#[contract]
pub struct Passport;

#[contractimpl]
impl Passport {
    pub fn __constructor(env: Env, admin: Address, ai_agent: Address) {
        env.storage().instance().set(&Key::Admin, &admin);
        env.storage().instance().set(&Key::AiAgent, &ai_agent);
        env.storage().instance().set(&Key::NextWarehouse, &1u32);
        env.storage().instance().set(&Key::NextLot, &1u64);
    }

    // ---------------------------------------------------------- admin

    /// Wire the lending contract once. Only it can place and lift liens.
    pub fn set_credit(env: Env, credit: Address) {
        Self::admin(&env).require_auth();
        if env.storage().instance().has(&Key::Credit) {
            panic_with_error!(&env, Error::AlreadySet);
        }
        env.storage().instance().set(&Key::Credit, &credit);
    }

    /// KYC allow-list. Protocol contracts (credit, market) are listed here too.
    pub fn set_kyc(env: Env, account: Address, ok: bool) {
        Self::admin(&env).require_auth();
        let k = Key::Kyc(account);
        env.storage().persistent().set(&k, &ok);
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
    }

    pub fn add_warehouse(
        env: Env,
        operator: Address,
        inspector: Address,
        max_staleness: u64,
    ) -> u32 {
        Self::admin(&env).require_auth();
        let id: u32 = env.storage().instance().get(&Key::NextWarehouse).unwrap();
        env.storage().instance().set(&Key::NextWarehouse, &(id + 1));
        let w = Warehouse {
            operator,
            inspector,
            reserve_kg: 0,
            reserve_ts: 0,
            outstanding_kg: 0,
            max_staleness,
            frozen: false,
        };
        Self::put_wh(&env, id, &w);
        id
    }

    /// Admin unfreeze: only once the latest report is fresh and covers every live kilogram.
    pub fn unfreeze(env: Env, warehouse: u32) {
        Self::admin(&env).require_auth();
        let mut w = Self::wh(&env, warehouse);
        if !Self::fresh(&env, &w) || w.reserve_kg < w.outstanding_kg {
            panic_with_error!(&env, Error::NotCovered);
        }
        w.frozen = false;
        Self::put_wh(&env, warehouse, &w);
        WarehouseFrozenEv {
            warehouse,
            frozen: false,
        }
        .publish(&env);
    }

    // ---------------------------------------------------------- proof of reserve

    /// Co-signed reserve report: the warehouse operator AND the inspector must both authorize
    /// the same transaction. A short report freezes the warehouse immediately.
    pub fn submit_reserve(env: Env, warehouse: u32, reserve_kg: i128) {
        let mut w = Self::wh(&env, warehouse);
        w.operator.require_auth();
        w.inspector.require_auth();
        if reserve_kg < 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        w.reserve_kg = reserve_kg;
        w.reserve_ts = env.ledger().timestamp();
        if reserve_kg < w.outstanding_kg && !w.frozen {
            w.frozen = true;
            WarehouseFrozenEv {
                warehouse,
                frozen: true,
            }
            .publish(&env);
        }
        Self::put_wh(&env, warehouse, &w);
        ReserveReported {
            warehouse,
            reserve_kg,
            outstanding_kg: w.outstanding_kg,
        }
        .publish(&env);
    }

    /// Permissionless guard: freezes the warehouse if its reserve is short or stale.
    pub fn poke(env: Env, warehouse: u32) -> bool {
        let mut w = Self::wh(&env, warehouse);
        let breach =
            w.reserve_kg < w.outstanding_kg || (w.outstanding_kg > 0 && !Self::fresh(&env, &w));
        if breach && !w.frozen {
            w.frozen = true;
            Self::put_wh(&env, warehouse, &w);
            WarehouseFrozenEv {
                warehouse,
                frozen: true,
            }
            .publish(&env);
        }
        w.frozen
    }

    // ---------------------------------------------------------- minting pipeline

    pub fn request_mint(
        env: Env,
        owner: Address,
        warehouse: u32,
        material: Symbol,
        kg: i128,
        cert_hash: BytesN<32>,
    ) -> u64 {
        owner.require_auth();
        Self::require_kyc(&env, &owner);
        if kg <= 0 {
            panic_with_error!(&env, Error::InvalidAmount);
        }
        Self::wh(&env, warehouse); // must exist
        let ck = Key::Cert(cert_hash.clone());
        if env.storage().persistent().has(&ck) {
            panic_with_error!(&env, Error::DuplicateCertificate);
        }
        env.storage().persistent().set(&ck, &true);
        env.storage()
            .persistent()
            .extend_ttl(&ck, BUMP_THRESHOLD, BUMP_TO);

        let id: u64 = env.storage().instance().get(&Key::NextLot).unwrap();
        env.storage().instance().set(&Key::NextLot, &(id + 1));
        let lot = Lot {
            owner: owner.clone(),
            warehouse,
            material,
            kg,
            cert_hash,
            state: LotState::Requested,
            ai_ok: false,
            inspected: false,
            custody: false,
            lien: None,
            approved: None,
        };
        Self::put_lot(&env, id, &lot);
        LotRequested {
            lot: id,
            owner,
            warehouse,
            kg,
        }
        .publish(&env);
        id
    }

    /// The AI agent's mill-certificate verdict (extraction + grade check happens off-chain).
    pub fn ai_review(env: Env, lot_id: u64, ok: bool) {
        let agent: Address = env.storage().instance().get(&Key::AiAgent).unwrap();
        agent.require_auth();
        let mut lot = Self::requested(&env, lot_id);
        lot.ai_ok = ok;
        Self::put_lot(&env, lot_id, &lot);
    }

    pub fn attest_inspection(env: Env, lot_id: u64, ok: bool) {
        let mut lot = Self::requested(&env, lot_id);
        Self::wh(&env, lot.warehouse).inspector.require_auth();
        lot.inspected = ok;
        Self::put_lot(&env, lot_id, &lot);
    }

    pub fn attest_custody(env: Env, lot_id: u64) {
        let mut lot = Self::requested(&env, lot_id);
        Self::wh(&env, lot.warehouse).operator.require_auth();
        lot.custody = true;
        Self::put_lot(&env, lot_id, &lot);
    }

    /// Mint: every check must hold, and the warehouse's latest reserve report must already cover
    /// all live kilograms PLUS this lot.
    pub fn finalize(env: Env, lot_id: u64) {
        let mut lot = Self::requested(&env, lot_id);
        lot.owner.require_auth();
        if !lot.ai_ok {
            panic_with_error!(&env, Error::MissingAiReview);
        }
        if !lot.inspected {
            panic_with_error!(&env, Error::MissingInspection);
        }
        if !lot.custody {
            panic_with_error!(&env, Error::MissingCustody);
        }
        let mut w = Self::wh(&env, lot.warehouse);
        if w.frozen {
            panic_with_error!(&env, Error::WarehouseFrozen);
        }
        if !Self::fresh(&env, &w) {
            panic_with_error!(&env, Error::ReserveStale);
        }
        if w.reserve_kg < w.outstanding_kg + lot.kg {
            panic_with_error!(&env, Error::ReserveInsufficient);
        }
        w.outstanding_kg += lot.kg;
        Self::put_wh(&env, lot.warehouse, &w);
        lot.state = LotState::Active;
        Self::put_lot(&env, lot_id, &lot);
        LotMinted {
            lot: lot_id,
            owner: lot.owner,
            kg: lot.kg,
        }
        .publish(&env);
    }

    // ---------------------------------------------------------- transfers

    pub fn transfer(env: Env, from: Address, to: Address, lot_id: u64) {
        from.require_auth();
        let lot = Self::lot(env.clone(), lot_id);
        if lot.owner != from {
            panic_with_error!(&env, Error::NotOwner);
        }
        Self::move_lot(&env, lot_id, lot, to);
    }

    /// Single-lot approval (used by the marketplace). Cleared on every transfer.
    pub fn approve(env: Env, owner: Address, spender: Option<Address>, lot_id: u64) {
        owner.require_auth();
        let mut lot = Self::lot(env.clone(), lot_id);
        if lot.owner != owner {
            panic_with_error!(&env, Error::NotOwner);
        }
        lot.approved = spender;
        Self::put_lot(&env, lot_id, &lot);
    }

    pub fn transfer_from(env: Env, spender: Address, from: Address, to: Address, lot_id: u64) {
        spender.require_auth();
        let lot = Self::lot(env.clone(), lot_id);
        if lot.owner != from {
            panic_with_error!(&env, Error::NotOwner);
        }
        if lot.approved != Some(spender) {
            panic_with_error!(&env, Error::NotApproved);
        }
        Self::move_lot(&env, lot_id, lot, to);
    }

    // ---------------------------------------------------------- lien (credit contract only)

    /// Place a lien. Requires the owner's authorization (given when they open the loan) and can
    /// only be called by the configured credit contract.
    pub fn lock(env: Env, lot_id: u64) {
        let credit = Self::credit(&env);
        credit.require_auth();
        let mut lot = Self::active(&env, lot_id);
        lot.owner.require_auth();
        if lot.lien.is_some() {
            panic_with_error!(&env, Error::Locked);
        }
        if Self::wh(&env, lot.warehouse).frozen {
            panic_with_error!(&env, Error::WarehouseFrozen);
        }
        lot.lien = Some(credit.clone());
        lot.approved = None;
        Self::put_lot(&env, lot_id, &lot);
        LienChanged {
            lot: lot_id,
            holder: Some(credit),
        }
        .publish(&env);
    }

    pub fn unlock(env: Env, lot_id: u64) {
        let mut lot = Self::lot(env.clone(), lot_id);
        let holder = match lot.lien.clone() {
            Some(h) => h,
            None => panic_with_error!(&env, Error::NotLienHolder),
        };
        holder.require_auth();
        lot.lien = None;
        Self::put_lot(&env, lot_id, &lot);
        LienChanged {
            lot: lot_id,
            holder: None,
        }
        .publish(&env);
    }

    /// Liquidation: the lien holder hands the lot to a (KYC'd) buyer and lifts the lien.
    /// Allowed while frozen? No — a frozen warehouse blocks every movement, liquidation included.
    pub fn lien_transfer(env: Env, lot_id: u64, to: Address) {
        let mut lot = Self::lot(env.clone(), lot_id);
        let holder = match lot.lien.clone() {
            Some(h) => h,
            None => panic_with_error!(&env, Error::NotLienHolder),
        };
        holder.require_auth();
        lot.lien = None;
        Self::move_lot(&env, lot_id, lot, to);
        LienChanged {
            lot: lot_id,
            holder: None,
        }
        .publish(&env);
    }

    // ---------------------------------------------------------- redemption

    /// "No burn, no release": the lot becomes non-transferable until the warehouse confirms release.
    pub fn request_redemption(env: Env, lot_id: u64) {
        let mut lot = Self::active(&env, lot_id);
        lot.owner.require_auth();
        if lot.lien.is_some() {
            panic_with_error!(&env, Error::Locked);
        }
        if Self::wh(&env, lot.warehouse).frozen {
            panic_with_error!(&env, Error::WarehouseFrozen);
        }
        lot.state = LotState::Redeeming;
        lot.approved = None;
        Self::put_lot(&env, lot_id, &lot);
    }

    /// The operator confirms the goods left the gate. This is the burn.
    pub fn confirm_release(env: Env, lot_id: u64) {
        let mut lot = Self::lot(env.clone(), lot_id);
        if lot.state != LotState::Redeeming {
            panic_with_error!(&env, Error::BadState);
        }
        let mut w = Self::wh(&env, lot.warehouse);
        w.operator.require_auth();
        w.outstanding_kg -= lot.kg;
        Self::put_wh(&env, lot.warehouse, &w);
        lot.state = LotState::Burned;
        Self::put_lot(&env, lot_id, &lot);
        LotBurned {
            lot: lot_id,
            kg: lot.kg,
        }
        .publish(&env);
    }

    // ---------------------------------------------------------- views

    pub fn lot(env: Env, lot_id: u64) -> Lot {
        let k = Key::Lot(lot_id);
        match env.storage().persistent().get::<Key, Lot>(&k) {
            Some(l) => {
                env.storage()
                    .persistent()
                    .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
                l
            }
            None => panic_with_error!(&env, Error::UnknownLot),
        }
    }

    pub fn warehouse(env: Env, warehouse: u32) -> Warehouse {
        Self::wh(&env, warehouse)
    }

    pub fn is_kyc(env: Env, account: Address) -> bool {
        env.storage()
            .persistent()
            .get(&Key::Kyc(account))
            .unwrap_or(false)
    }

    // ---------------------------------------------------------- internals

    fn move_lot(env: &Env, lot_id: u64, mut lot: Lot, to: Address) {
        if lot.state != LotState::Active {
            panic_with_error!(env, Error::BadState);
        }
        if lot.lien.is_some() {
            panic_with_error!(env, Error::Locked);
        }
        if Self::wh(env, lot.warehouse).frozen {
            panic_with_error!(env, Error::WarehouseFrozen);
        }
        Self::require_kyc(env, &to);
        let from = lot.owner.clone();
        lot.owner = to.clone();
        lot.approved = None;
        Self::put_lot(env, lot_id, &lot);
        LotTransferred {
            lot: lot_id,
            from,
            to,
        }
        .publish(env);
    }

    fn admin(env: &Env) -> Address {
        env.storage().instance().extend_ttl(BUMP_THRESHOLD, BUMP_TO);
        env.storage().instance().get(&Key::Admin).unwrap()
    }

    fn credit(env: &Env) -> Address {
        match env.storage().instance().get(&Key::Credit) {
            Some(c) => c,
            None => panic_with_error!(env, Error::NotCreditContract),
        }
    }

    fn require_kyc(env: &Env, who: &Address) {
        if !env
            .storage()
            .persistent()
            .get(&Key::Kyc(who.clone()))
            .unwrap_or(false)
        {
            panic_with_error!(env, Error::NotKyc);
        }
    }

    fn fresh(env: &Env, w: &Warehouse) -> bool {
        w.reserve_ts != 0 && env.ledger().timestamp() <= w.reserve_ts + w.max_staleness
    }

    fn wh(env: &Env, id: u32) -> Warehouse {
        let k = Key::Warehouse(id);
        match env.storage().persistent().get::<Key, Warehouse>(&k) {
            Some(w) => {
                env.storage()
                    .persistent()
                    .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
                w
            }
            None => panic_with_error!(env, Error::UnknownWarehouse),
        }
    }

    fn put_wh(env: &Env, id: u32, w: &Warehouse) {
        let k = Key::Warehouse(id);
        env.storage().persistent().set(&k, w);
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
    }

    fn put_lot(env: &Env, id: u64, l: &Lot) {
        let k = Key::Lot(id);
        env.storage().persistent().set(&k, l);
        env.storage()
            .persistent()
            .extend_ttl(&k, BUMP_THRESHOLD, BUMP_TO);
    }

    fn requested(env: &Env, id: u64) -> Lot {
        let l = Self::lot(env.clone(), id);
        if l.state != LotState::Requested {
            panic_with_error!(env, Error::BadState);
        }
        l
    }

    fn active(env: &Env, id: u64) -> Lot {
        let l = Self::lot(env.clone(), id);
        if l.state != LotState::Active {
            panic_with_error!(env, Error::BadState);
        }
        l
    }
}
