extern crate std;
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use sha2::{Digest, Sha256};
use soroban_sdk::{testutils::BytesN as _, vec, Bytes, BytesN, Env, IntoVal};
use std::{format, vec::Vec as StdVec};

struct Fixture {
    env: Env,
    wallet: soroban_sdk::Address,
    sk: SigningKey,
}

fn setup() -> Fixture {
    let env = Env::default();
    let sk = SigningKey::from_slice(&[7u8; 32]).unwrap();
    let pk = sk.verifying_key().to_encoded_point(false);
    let pk: [u8; 65] = pk.as_bytes().try_into().unwrap();
    let wallet = env.register(PasskeyWallet, (BytesN::from_array(&env, &pk),));
    Fixture { env, wallet, sk }
}

fn auth_data(flags: u8) -> StdVec<u8> {
    let mut a = std::vec![0xAAu8; 32]; // rpIdHash
    a.push(flags);
    a.extend_from_slice(&[0, 0, 0, 1]); // signCount
    a
}

fn sign(f: &Fixture, challenge: &[u8; 32], flags: u8, kind: &str) -> WebAuthnSignature {
    let cd = format!(
        "{{\"type\":\"{}\",\"challenge\":\"{}\",\"origin\":\"https://tensile.app\",\"crossOrigin\":false}}",
        kind,
        URL_SAFE_NO_PAD.encode(challenge)
    );
    let ad = auth_data(flags);
    let mut msg = ad.clone();
    msg.extend_from_slice(&Sha256::digest(cd.as_bytes()));
    let sig: Signature = f.sk.sign(&msg); // ECDSA-P256 with SHA-256 over msg, as WebAuthn does
    let sig = sig.normalize_s().unwrap_or(sig);
    WebAuthnSignature {
        authenticator_data: Bytes::from_slice(&f.env, &ad),
        client_data_json: Bytes::from_slice(&f.env, cd.as_bytes()),
        signature: BytesN::from_array(&f.env, &sig.to_bytes().into()),
    }
}

fn check(f: &Fixture, payload: &BytesN<32>, s: WebAuthnSignature) -> bool {
    f.env
        .try_invoke_contract_check_auth::<Error>(
            &f.wallet,
            payload,
            s.into_val(&f.env),
            &vec![&f.env],
        )
        .is_ok()
}

#[test]
fn b64url_matches_reference() {
    for seed in 0u8..20 {
        let mut a = [0u8; 32];
        for (i, b) in a.iter_mut().enumerate() {
            *b = seed.wrapping_mul(31).wrapping_add(i as u8 * 7);
        }
        assert_eq!(&b64url_32(&a)[..], URL_SAFE_NO_PAD.encode(a).as_bytes());
    }
}

#[test]
fn valid_passkey_signature_is_accepted() {
    let f = setup();
    let payload = BytesN::<32>::random(&f.env);
    let s = sign(&f, &payload.to_array(), 0x05, "webauthn.get");
    assert!(check(&f, &payload, s));
}

#[test]
fn signature_for_another_payload_is_rejected() {
    let f = setup();
    let payload = BytesN::<32>::random(&f.env);
    let other = BytesN::<32>::random(&f.env);
    let s = sign(&f, &other.to_array(), 0x05, "webauthn.get");
    assert!(!check(&f, &payload, s));
}

#[test]
fn tampered_signature_is_rejected() {
    let f = setup();
    let payload = BytesN::<32>::random(&f.env);
    let mut s = sign(&f, &payload.to_array(), 0x05, "webauthn.get");
    let mut raw = s.signature.to_array();
    raw[10] ^= 1;
    s.signature = BytesN::from_array(&f.env, &raw);
    assert!(!check(&f, &payload, s));
}

#[test]
fn wrong_key_is_rejected() {
    let mut f = setup();
    let payload = BytesN::<32>::random(&f.env);
    f.sk = SigningKey::from_slice(&[9u8; 32]).unwrap();
    let s = sign(&f, &payload.to_array(), 0x05, "webauthn.get");
    assert!(!check(&f, &payload, s));
}

#[test]
fn user_presence_required() {
    let f = setup();
    let payload = BytesN::<32>::random(&f.env);
    let s = sign(&f, &payload.to_array(), 0x04, "webauthn.get");
    assert!(!check(&f, &payload, s));
}

#[test]
fn registration_ceremony_cannot_authorize() {
    let f = setup();
    let payload = BytesN::<32>::random(&f.env);
    let s = sign(&f, &payload.to_array(), 0x05, "webauthn.create");
    assert!(!check(&f, &payload, s));
}
