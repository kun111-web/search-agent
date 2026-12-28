//! A single non-exported wrapping key protects all revisions. Replacing or
//! clearing a provider never mutates the key needed by a previous snapshot.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use security_framework::os::macos::keychain::SecKeychain;
use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound};
use zeroize::Zeroizing;

const SERVICE: &str = "Search Agent";
const ACCOUNT: &str = "settings-aes256-gcm-v1";
const PREFIX: &str = "enc:keychain:v1:";
const NONCE: usize = 12;

#[cfg(not(any(test, feature = "macos-qa")))]
fn keychain() -> Option<SecKeychain> {
    SecKeychain::default().ok()
}

#[cfg(any(test, feature = "macos-qa"))]
use qa::keychain;
#[cfg(any(test, feature = "macos-qa"))]
mod qa;

fn cipher(create: bool) -> Option<Aes256Gcm> {
    let chain = keychain()?;
    let read = || chain.find_generic_password(SERVICE, ACCOUNT);
    let (password, _) = match read() {
        Ok(item) => item,
        Err(e) if create && e.code() == errSecItemNotFound => {
            let mut key = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut *key).ok()?;
            // Never update an existing item, even on a concurrent first save.
            match chain.add_generic_password(SERVICE, ACCOUNT, &*key) {
                Ok(()) => {
                    let item = read().ok()?;
                    if item.0.as_ref() != key.as_slice() {
                        return None;
                    }
                    item
                }
                Err(e) if e.code() == errSecDuplicateItem => read().ok()?,
                Err(_) => return None,
            }
        }
        _ => return None,
    };
    Aes256Gcm::new_from_slice(password.as_ref()).ok()
}

// Domain separation prevents a modified settings file, backup or import from
// sending an existing token to another endpoint or swapping provider slots.
fn context(field: &str, base: &str) -> String {
    format!("{PREFIX}{field}\0{base}")
}

pub(super) fn seal(plain: &[u8], field: &str, base: &str) -> Option<String> {
    let mut nonce = [0; NONCE];
    getrandom::fill(&mut nonce).ok()?;
    let aad = context(field, base);
    let data = cipher(true)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    let mut bytes = nonce.to_vec();
    bytes.extend_from_slice(&data);
    Some(format!("{PREFIX}{}", STANDARD.encode(bytes)))
}

pub(super) fn open(raw: &str, field: &str, base: &str) -> Option<Zeroizing<Vec<u8>>> {
    let data = STANDARD.decode(raw.strip_prefix(PREFIX)?).ok()?;
    if data.len() < NONCE + 16 {
        return None;
    }
    let (nonce, data) = data.split_at(NONCE);
    let aad = context(field, base);
    cipher(false)?
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: data,
                aad: aad.as_bytes(),
            },
        )
        .ok()
        .map(Zeroizing::new)
}
