use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    io,
};

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;

use super::valid_identifier;
use crate::{
    access::digest,
    settings::{self, AdminOptions, ConfigFile},
};

const PERIOD: u64 = 30;
const SECRET_BYTES: usize = 20;

pub(super) struct Key {
    secret: Vec<u8>,
    pub id: String,
}

pub(super) fn load_keys(
    entries: &BTreeMap<String, String>,
) -> Result<HashMap<String, Key>, &'static str> {
    let mut keys = HashMap::new();
    let mut ids = HashSet::new();
    for (operator, encoded) in entries {
        if !valid_identifier(operator) {
            return Err("invalid administrator name under admin.totp");
        }
        let encoded = encoded.to_ascii_uppercase();
        if encoded.len() > 103 {
            return Err("administrator TOTP key must contain 20 to 64 bytes");
        }
        let secret = BASE32_NOPAD
            .decode(encoded.as_bytes())
            .map_err(|_| "administrator TOTP key must use unpadded Base32")?;
        if !(SECRET_BYTES..=64).contains(&secret.len()) {
            return Err("administrator TOTP key must contain 20 to 64 bytes");
        }
        let id = digest(&encoded);
        if !ids.insert(id.clone())
            || keys
                .insert(operator.to_owned(), Key { secret, id })
                .is_some()
        {
            return Err("administrator TOTP keys must be unique");
        }
    }
    Ok(keys)
}

pub(super) fn enroll(operator: &str) -> Result<(), Box<dyn Error>> {
    let encoded = generate(operator)?;
    println!("TOML under [admin.totp]: {operator} = \"{encoded}\"");
    println!("{}", enrollment_uri(operator, &encoded));
    Ok(())
}

pub(super) fn setup(file: &ConfigFile, operator: &str) -> Result<(), Box<dyn Error>> {
    let generated = generate(operator)?;
    let encoded = file.edit(|document, options| {
        let from_file = options.admin.is_some();
        let mut admin = match options.admin {
            Some(admin) => admin,
            None => AdminOptions::legacy()?,
        };
        if from_file && admin.totp.contains_key(operator) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "administrator name already exists",
            ));
        }
        let encoded = admin
            .totp
            .entry(operator.to_owned())
            .or_insert(generated)
            .clone();
        load_keys(&admin.totp)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        document["admin"] = toml_edit::Item::Table(settings::table(&admin)?);
        Ok(encoded)
    })?;
    println!(
        "Administrator {operator} saved in {}",
        file.path().display()
    );
    println!("Base32: {encoded}");
    println!("{}", enrollment_uri(operator, &encoded));
    Ok(())
}

fn generate(operator: &str) -> Result<String, Box<dyn Error>> {
    if !valid_identifier(operator) {
        return Err(
            "administrator name must contain 1 to 64 ASCII letters, digits, underscores or hyphens"
                .into(),
        );
    }
    let mut secret = [0; SECRET_BYTES];
    getrandom::fill(&mut secret).map_err(|_| "could not generate administrator TOTP key")?;
    Ok(BASE32_NOPAD.encode(&secret))
}

fn enrollment_uri(operator: &str, encoded: &str) -> String {
    format!(
        "otpauth://totp/OBSB:{operator}?secret={encoded}&issuer=OBSB&algorithm=SHA1&digits=6&period={PERIOD}"
    )
}

impl Key {
    pub(super) fn matching_counter(&self, unix_seconds: u64, code: &str) -> Option<u64> {
        if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let counter = unix_seconds / PERIOD;
        let candidates = [counter.checked_sub(1), Some(counter), Some(counter + 1)];
        // Prefer the newest counter if a six-digit value collides across adjacent steps.
        candidates
            .into_iter()
            .flatten()
            .filter(|&step| {
                let expected = format!("{:06}", otp(&self.secret, step, 1_000_000));
                bool::from(expected.as_bytes().ct_eq(code.as_bytes()))
            })
            .max()
    }
}

fn otp(secret: &[u8], counter: u64, modulus: u32) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts arbitrary key sizes");
    mac.update(&counter.to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = usize::from(tag[19] & 0x0f);
    let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().expect("four tag bytes"));
    (value & 0x7fff_ffff) % modulus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vectors() {
        let secret = b"12345678901234567890";
        for (time, expected) in [
            (59, 94_287_082),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(otp(secret, time / PERIOD, 100_000_000), expected);
        }
    }

    #[test]
    fn accepts_only_six_digits_in_the_adjacent_steps() {
        let key = Key {
            secret: b"12345678901234567890".to_vec(),
            id: String::new(),
        };
        for step in [1, 2, 3] {
            let code = format!("{:06}", otp(&key.secret, step, 1_000_000));
            assert_eq!(key.matching_counter(60, &code), Some(step));
        }
        for step in [0, 4] {
            let code = format!("{:06}", otp(&key.secret, step, 1_000_000));
            assert_eq!(key.matching_counter(60, &code), None);
        }
        assert_eq!(key.matching_counter(60, "12345"), None);
        assert_eq!(key.matching_counter(60, "abcdef"), None);
    }
}
