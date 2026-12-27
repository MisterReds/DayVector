//! File format DVSAFE01: magic | salt | nonce | AES-256-GCM ciphertext and tag.
//! Only the fixed format version chooses the work factor. Never trust an
//! attacker-controlled KDF parameter or attempt plaintext recovery on failure.
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::num::NonZeroU32;
use zeroize::Zeroizing;

pub const VAULT_LIMIT: usize = 48 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"DVSAFE01";
const SALT: usize = 16;
const HEADER: usize = MAGIC.len() + SALT + aead::NONCE_LEN;
const INVALID: &str = "Неверный пароль или копия повреждена. Данные не изменены.";
const BAD_KEY: &str = "Используй пароль от 12 до 256 символов. Сохрани его отдельно.";
const FAILED: &str = "Не удалось защитить копию.";
pub const OVERSIZE: &str = "Защищённая копия превышает 48 МБ.";

fn key(password: &str, salt: &[u8]) -> Result<aead::LessSafeKey, &'static str> {
    if !(12..=256).contains(&password.trim().chars().count()) || password.len() > 1024 {
        return Err(BAD_KEY);
    }
    let mut bytes = Zeroizing::new([0; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(600_000).unwrap(),
        salt,
        password.as_bytes(),
        bytes.as_mut(),
    );
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, bytes.as_ref()).map_err(|_| FAILED)?;
    Ok(aead::LessSafeKey::new(key))
}
pub(crate) fn seal(
    mut payload: Zeroizing<Vec<u8>>,
    password: &str,
) -> Result<Vec<u8>, &'static str> {
    if payload.len() > VAULT_LIMIT - HEADER - aead::AES_256_GCM.tag_len() {
        return Err(OVERSIZE);
    }
    let mut header = [0; HEADER];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    SystemRandom::new()
        .fill(&mut header[MAGIC.len()..])
        .map_err(|_| FAILED)?;
    let (prefix, nonce) = header.split_at(MAGIC.len() + SALT);
    let key = key(password, &prefix[MAGIC.len()..])?;
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| FAILED)?;
    key.seal_in_place_append_tag(nonce, aead::Aad::from(header), &mut *payload)
        .map_err(|_| FAILED)?;
    payload.splice(0..0, header);
    Ok(std::mem::take(&mut *payload))
}
pub(crate) fn open(data: &mut [u8], password: &str) -> Result<usize, &'static str> {
    if data.len() > VAULT_LIMIT {
        return Err(OVERSIZE);
    }
    if data.len() < HEADER + aead::AES_256_GCM.tag_len() || !data.starts_with(MAGIC) {
        return Err("Нужна защищённая копия DayVector (.dvault).");
    }
    let (header, payload) = data.split_at_mut(HEADER);
    let (prefix, nonce) = header.split_at(MAGIC.len() + SALT);
    let key = key(password, &prefix[MAGIC.len()..])?;
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| INVALID)?;
    let read = key
        .open_in_place(nonce, aead::Aad::from(&*header), payload)
        .map_err(|_| INVALID)?
        .len();
    data.copy_within(HEADER..HEADER + read, 0);
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_payload() {
        let pass = "тестовый пароль от файла";
        let input = Zeroizing::new(b"only in decrypted file".to_vec());
        assert!(seal(input.clone(), "short").is_err());
        let mut data = seal(input.clone(), pass).unwrap();
        assert_ne!(data, seal(input.clone(), pass).unwrap());
        assert!(!data.windows(input.len()).any(|b| b == input.as_slice()));
        assert!(open(&mut data.clone(), "wrong passphrase").is_err());
        for at in [0, 8, 26, 37, data.len() - 1] {
            let mut damaged = data.clone();
            damaged[at] ^= 1;
            assert!(open(&mut damaged, pass).is_err());
        }
        assert!(open(&mut data[..HEADER], pass).is_err());
        let n = open(&mut data, pass).unwrap();
        assert_eq!(&data[..n], input.as_slice());
    }
}
