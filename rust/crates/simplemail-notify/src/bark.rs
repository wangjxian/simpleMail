use std::fmt;

use aes::{Aes128, Aes256};
use aes_gcm::{
    Aes128Gcm, Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};

use crate::NotificationSettings;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarkAlgorithm {
    #[default]
    Aes256Cbc,
    Aes128Cbc,
    Aes256Gcm,
    Aes128Gcm,
    None,
}

#[derive(Clone)]
pub struct BarkSecrets {
    pub device_key: String,
    pub encryption_key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BarkError {
    Configuration,
    InvalidKey,
    Encryption,
    Network,
    Http(u16),
    Rejected,
}

impl fmt::Display for BarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration => f.write_str("Invalid Bark configuration"),
            Self::InvalidKey => {
                f.write_str("Bark encryption key does not match the selected algorithm")
            }
            Self::Encryption => f.write_str("Could not process Bark encryption"),
            Self::Network => f.write_str("Bark server is unavailable"),
            Self::Http(status) => write!(f, "Bark returned HTTP {status}"),
            Self::Rejected => f.write_str("Bark did not confirm the push"),
        }
    }
}

impl std::error::Error for BarkError {}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct BarkPayload {
    pub title: String,
    pub body: String,
    pub group: String,
}

#[derive(Serialize)]
struct Encrypted {
    ciphertext: String,
    iv: String,
}

#[derive(Clone)]
pub struct BarkClient {
    client: Client,
    base: Url,
    algorithm: BarkAlgorithm,
}

impl BarkClient {
    pub fn new(config: &NotificationSettings) -> Result<Self, BarkError> {
        let base = Url::parse(&config.bark_server_url).map_err(|_| BarkError::Configuration)?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(BarkError::Configuration);
        }
        let client = config
            .bark_proxy
            .http_client()
            .map_err(|_| BarkError::Configuration)?;
        Ok(Self {
            client,
            base,
            algorithm: config.bark_algorithm,
        })
    }

    pub async fn push(
        &self,
        secrets: &BarkSecrets,
        payload: &BarkPayload,
    ) -> Result<(), BarkError> {
        if secrets.device_key.is_empty() || matches!(secrets.device_key.as_str(), "." | "..") {
            return Err(BarkError::Configuration);
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| BarkError::Configuration)?
            .pop_if_empty()
            .push(&secrets.device_key);
        let request = self.client.post(url);
        let request = if self.algorithm == BarkAlgorithm::None {
            request.json(payload)
        } else {
            request.json(&encrypt(
                self.algorithm,
                secrets.encryption_key.as_bytes(),
                payload,
            )?)
        };
        let response = request.send().await.map_err(|error| {
            let error = error.without_url();
            if error.is_builder() {
                BarkError::Configuration
            } else {
                BarkError::Network
            }
        })?;
        if !response.status().is_success() {
            return Err(BarkError::Http(response.status().as_u16()));
        }
        #[derive(Deserialize)]
        struct Receipt {
            code: u16,
        }
        let receipt: Receipt = response.json().await.map_err(|error| {
            let _ = error.without_url();
            BarkError::Rejected
        })?;
        if receipt.code != 200 {
            return Err(BarkError::Rejected);
        }
        Ok(())
    }
}

pub async fn send_test_push(
    config: &NotificationSettings,
    secrets: &BarkSecrets,
) -> Result<(), BarkError> {
    BarkClient::new(config)?
        .push(
            secrets,
            &BarkPayload {
                title: "SimpleMail".into(),
                body: "Test notification".into(),
                group: "SimpleMail".into(),
            },
        )
        .await
}

fn random_iv(len: usize) -> Result<String, BarkError> {
    const ALPHANUMERIC: &[u8; 62] =
        b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = [0u8; 16];
    let mut iv = String::with_capacity(len);
    while iv.len() < len {
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| BarkError::Encryption)?;
        // Reject the incomplete bucket to keep the alphabet uniformly distributed.
        let remaining = len - iv.len();
        iv.extend(
            bytes
                .into_iter()
                .filter(|&byte| byte < 248)
                .take(remaining)
                .map(|byte| char::from(ALPHANUMERIC[usize::from(byte) % ALPHANUMERIC.len()])),
        );
    }
    Ok(iv)
}

fn encrypt(
    algorithm: BarkAlgorithm,
    key: &[u8],
    payload: &BarkPayload,
) -> Result<Encrypted, BarkError> {
    let plain = serde_json::to_vec(payload).map_err(|_| BarkError::Encryption)?;
    let iv = random_iv(iv_len(algorithm)?)?;
    let ciphertext = encrypt_bytes(algorithm, key, &iv, &plain)?;
    Ok(Encrypted { ciphertext, iv })
}

fn encrypt_bytes(
    algorithm: BarkAlgorithm,
    key: &[u8],
    iv: &str,
    plain: &[u8],
) -> Result<String, BarkError> {
    let bytes = match algorithm {
        BarkAlgorithm::Aes256Cbc => cbc::Encryptor::<Aes256>::new_from_slices(key, iv.as_bytes())
            .map_err(|_| BarkError::InvalidKey)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
        BarkAlgorithm::Aes128Cbc => cbc::Encryptor::<Aes128>::new_from_slices(key, iv.as_bytes())
            .map_err(|_| BarkError::InvalidKey)?
            .encrypt_padded_vec_mut::<Pkcs7>(plain),
        BarkAlgorithm::Aes256Gcm => Aes256Gcm::new_from_slice(key)
            .map_err(|_| BarkError::InvalidKey)?
            .encrypt(Nonce::from_slice(iv.as_bytes()), plain)
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::Aes128Gcm => Aes128Gcm::new_from_slice(key)
            .map_err(|_| BarkError::InvalidKey)?
            .encrypt(Nonce::from_slice(iv.as_bytes()), plain)
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::None => return Err(BarkError::Configuration),
    };
    Ok(STANDARD.encode(bytes))
}

fn iv_len(algorithm: BarkAlgorithm) -> Result<usize, BarkError> {
    match algorithm {
        BarkAlgorithm::Aes256Cbc | BarkAlgorithm::Aes128Cbc => Ok(16),
        BarkAlgorithm::Aes256Gcm | BarkAlgorithm::Aes128Gcm => Ok(12),
        BarkAlgorithm::None => Err(BarkError::Configuration),
    }
}

pub fn decrypt_payload(
    algorithm: BarkAlgorithm,
    key: &[u8],
    iv: &str,
    ciphertext: &str,
) -> Result<BarkPayload, BarkError> {
    let ciphertext = STANDARD
        .decode(ciphertext)
        .map_err(|_| BarkError::Encryption)?;
    if iv.len() != iv_len(algorithm)? {
        return Err(BarkError::Encryption);
    }
    let plain = match algorithm {
        BarkAlgorithm::Aes256Cbc => cbc::Decryptor::<Aes256>::new_from_slices(key, iv.as_bytes())
            .map_err(|_| BarkError::InvalidKey)?
            .decrypt_padded_vec_mut::<Pkcs7>(&ciphertext)
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::Aes128Cbc => cbc::Decryptor::<Aes128>::new_from_slices(key, iv.as_bytes())
            .map_err(|_| BarkError::InvalidKey)?
            .decrypt_padded_vec_mut::<Pkcs7>(&ciphertext)
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::Aes256Gcm => Aes256Gcm::new_from_slice(key)
            .map_err(|_| BarkError::InvalidKey)?
            .decrypt(Nonce::from_slice(iv.as_bytes()), ciphertext.as_ref())
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::Aes128Gcm => Aes128Gcm::new_from_slice(key)
            .map_err(|_| BarkError::InvalidKey)?
            .decrypt(Nonce::from_slice(iv.as_bytes()), ciphertext.as_ref())
            .map_err(|_| BarkError::Encryption)?,
        BarkAlgorithm::None => return Err(BarkError::Configuration),
    };
    serde_json::from_slice(&plain).map_err(|_| BarkError::Encryption)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_matches_bark_examples() {
        // AES-128-CBC: https://github.com/Finb/Bark/blob/master/docs/en-us/encryption.md
        // AES-256 vectors were generated using Bark's OpenSSL and Node.js examples:
        // https://github.com/Finb/Bark/blob/master/Controller/CryptoSettingViewModel.swift
        let cbc_plain = br#"{"body": "test", "sound": "birdsong"}"#;
        let gcm_plain = br#"{"body":"test","sound":"birdsong"}"#;
        let key_256 = b"12345678901234567890123456789012";
        for (algorithm, key, iv, plain, expected) in [
            (
                BarkAlgorithm::Aes128Cbc,
                &b"1234567890123456"[..],
                "1111111111111111",
                &cbc_plain[..],
                "d3QhjQjP5majvNt5CjsvFWwqqj2gKl96RFj5OO+u6ynTt7lkyigDYNA3abnnCLpr",
            ),
            (
                BarkAlgorithm::Aes256Cbc,
                &key_256[..],
                "1234567890123456",
                &cbc_plain[..],
                "XiaIlVyeZal7Jdnoey2bj46bTotQfhxdMoBPnw5xHYE/BgtT+lsJqszf/LB9D+W1",
            ),
            (
                BarkAlgorithm::Aes256Gcm,
                &key_256[..],
                "123456789012",
                &gcm_plain[..],
                "+9CfgWY449vHZlr3pTdEfm3RY5ob0IdWa4o6+ZKBytZeznfnk+d2hsWJNaEAX/YEB00=",
            ),
        ] {
            assert_eq!(encrypt_bytes(algorithm, key, iv, plain).unwrap(), expected);
        }
        for len in [12, 16] {
            let iv = random_iv(len).unwrap();
            assert_eq!(iv.len(), len);
            assert!(iv.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        }
    }
}
