#![no_std]
//! Tensile passkey smart wallet (Soroban custom account).
//!
//! Warehouse operators, inspectors and distributors aren't crypto-native. This account is
//! controlled by a device passkey (WebAuthn / secp256r1, e.g. Face ID, Touch ID, Windows Hello)
//! instead of a seed phrase. Any Tensile call that needs this account's authorization is approved
//! with a biometric prompt; Soroban calls `__check_auth` below to verify it.
//!
//! WebAuthn signs `authenticatorData || SHA-256(clientDataJSON)`, and clientDataJSON embeds the
//! challenge we asked the browser to sign. We set the challenge to the Soroban signature payload,
//! so verification is:
//!   1. clientDataJSON is a `webauthn.get` and its challenge == base64url(signature_payload)
//!   2. the authenticator reported user presence (flag bit 0)
//!   3. secp256r1 signature over SHA-256(authenticatorData || SHA-256(clientDataJSON)) is valid
//!      (the signature must be low-S normalised by the client before submission)

use soroban_sdk::{
    auth::{Context, CustomAccountInterface},
    contract, contracterror, contractimpl, contracttype,
    crypto::Hash,
    Bytes, BytesN, Env, Vec,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    ClientDataTooLong = 1,
    ChallengeMismatch = 2,
    NotWebauthnGet = 3,
    UserNotPresent = 4,
    BadAuthenticatorData = 5,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebAuthnSignature {
    pub authenticator_data: Bytes,
    pub client_data_json: Bytes,
    pub signature: BytesN<64>,
}

#[contracttype]
#[derive(Clone)]
enum Key {
    PublicKey,
}

const MAX_CLIENT_DATA: usize = 1024;
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[contract]
pub struct PasskeyWallet;

#[contractimpl]
impl PasskeyWallet {
    /// `public_key`: uncompressed SEC-1 secp256r1 key (0x04 || X || Y) from passkey registration.
    pub fn __constructor(env: Env, public_key: BytesN<65>) {
        env.storage().instance().set(&Key::PublicKey, &public_key);
    }

    pub fn public_key(env: Env) -> BytesN<65> {
        env.storage().instance().get(&Key::PublicKey).unwrap()
    }

    /// Rotate to a new passkey (e.g. new device). Must be approved by the current passkey.
    pub fn rotate(env: Env, new_public_key: BytesN<65>) {
        env.current_contract_address().require_auth();
        env.storage()
            .instance()
            .set(&Key::PublicKey, &new_public_key);
    }
}

#[contractimpl]
impl CustomAccountInterface for PasskeyWallet {
    type Signature = WebAuthnSignature;
    type Error = Error;

    #[allow(non_snake_case)]
    fn __check_auth(
        env: Env,
        signature_payload: Hash<32>,
        sig: WebAuthnSignature,
        _auth_contexts: Vec<Context>,
    ) -> Result<(), Error> {
        // --- clientDataJSON checks
        let len = sig.client_data_json.len() as usize;
        if len > MAX_CLIENT_DATA {
            return Err(Error::ClientDataTooLong);
        }
        let mut buf = [0u8; MAX_CLIENT_DATA];
        sig.client_data_json.copy_into_slice(&mut buf[..len]);
        let cd = &buf[..len];

        if find(cd, b"\"type\":\"webauthn.get\"").is_none() {
            return Err(Error::NotWebauthnGet);
        }
        let key = b"\"challenge\":\"";
        let start = match find(cd, key) {
            Some(i) => i + key.len(),
            None => return Err(Error::ChallengeMismatch),
        };
        let expected = b64url_32(&signature_payload.to_array());
        if start + expected.len() >= len
            || &cd[start..start + expected.len()] != &expected[..]
            || cd[start + expected.len()] != b'"'
        {
            return Err(Error::ChallengeMismatch);
        }

        // --- authenticatorData: rpIdHash(32) | flags(1) | signCount(4) | ...
        if sig.authenticator_data.len() < 37 {
            return Err(Error::BadAuthenticatorData);
        }
        if sig.authenticator_data.get(32).unwrap_or(0) & 0x01 == 0 {
            return Err(Error::UserNotPresent);
        }

        // --- signature
        let cd_hash = env.crypto().sha256(&sig.client_data_json);
        let mut msg = sig.authenticator_data.clone();
        msg.append(&Bytes::from_array(&env, &cd_hash.to_array()));
        let digest = env.crypto().sha256(&msg);
        let pk: BytesN<65> = env.storage().instance().get(&Key::PublicKey).unwrap();
        env.crypto().secp256r1_verify(&pk, &digest, &sig.signature); // traps on failure
        Ok(())
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// base64url without padding of 32 bytes = 43 characters.
fn b64url_32(input: &[u8; 32]) -> [u8; 43] {
    let mut out = [0u8; 43];
    let mut o = 0;
    let mut i = 0;
    while i + 3 <= 30 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | input[i + 2] as u32;
        out[o] = B64URL[((n >> 18) & 63) as usize];
        out[o + 1] = B64URL[((n >> 12) & 63) as usize];
        out[o + 2] = B64URL[((n >> 6) & 63) as usize];
        out[o + 3] = B64URL[(n & 63) as usize];
        i += 3;
        o += 4;
    }
    // last 2 bytes -> 3 chars
    let n = ((input[30] as u32) << 16) | ((input[31] as u32) << 8);
    out[o] = B64URL[((n >> 18) & 63) as usize];
    out[o + 1] = B64URL[((n >> 12) & 63) as usize];
    out[o + 2] = B64URL[((n >> 6) & 63) as usize];
    out
}

#[cfg(test)]
mod test;
