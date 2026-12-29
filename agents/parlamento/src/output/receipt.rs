use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const RECEIPT_KEY_ENV: &str = "PARLAMENTO_RECEIPT_KEY";
pub const RECEIPT_FILE: &str = "decree.receipt.json";
const BLOCK: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptMode {
    Signed,
    Unsigned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecreeReceipt {
    pub session_id: String,
    pub project_path: String,
    pub track: String,
    pub artifact_hash: String,
    pub task_hash: String,
    pub verdicts: BTreeMap<String, String>,
    pub files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_option: Option<String>,
    pub ts: String,
    pub mode: ReceiptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hmac: Option<String>,
}

/// HMAC-SHA256 (RFC 2104) over `sha2`, so the binary needs no extra crate.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|k| k ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn signing_bytes(receipt: &DecreeReceipt) -> Result<Vec<u8>, String> {
    let mut unsigned = receipt.clone();
    unsigned.hmac = None;
    serde_json::to_vec(&unsigned).map_err(|error| error.to_string())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Streams the file through the hasher: memory stays O(buffer), not O(file).
pub fn file_sha256(path: &Path) -> Result<String, String> {
    let fail = |error: std::io::Error| format!("{}: {error}", path.display());
    let mut file = fs::File::open(path).map_err(fail)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(fail)?;
    Ok(hex(&hasher.finalize()))
}

pub fn hash_files(project_root: &Path, relative_paths: &[String]) -> Result<BTreeMap<String, String>, String> {
    relative_paths
        .iter()
        .map(|rel| Ok((rel.clone(), file_sha256(&project_root.join(rel))?)))
        .collect()
}

/// Signs when a non-empty key is given; otherwise marks the receipt `unsigned`.
pub fn seal(mut receipt: DecreeReceipt, key: Option<&[u8]>) -> Result<DecreeReceipt, String> {
    receipt.hmac = None;
    match key.filter(|key| !key.is_empty()) {
        Some(key) => {
            receipt.mode = ReceiptMode::Signed;
            receipt.hmac = Some(hex(&hmac_sha256(key, &signing_bytes(&receipt)?)));
        }
        None => receipt.mode = ReceiptMode::Unsigned,
    }
    Ok(receipt)
}

pub fn write(session_dir: &Path, receipt: &DecreeReceipt) -> Result<PathBuf, String> {
    let path = session_dir.join(RECEIPT_FILE);
    let text = serde_json::to_string_pretty(receipt).map_err(|error| error.to_string())?;
    fs::write(&path, text).map_err(|error| error.to_string())?;
    Ok(path)
}

#[derive(Debug, Serialize)]
pub struct Verification {
    pub mode: ReceiptMode,
    pub files_checked: usize,
}

/// Fails with `E_RECEIPT` when the signature or any promulgated file no longer matches.
pub fn verify(receipt_path: &Path, key: Option<&[u8]>) -> Result<Verification, String> {
    let fail = |detail: String| format!("E_RECEIPT: {detail}");
    let text = fs::read_to_string(receipt_path).map_err(|error| fail(error.to_string()))?;
    let receipt: DecreeReceipt = serde_json::from_str(&text).map_err(|error| fail(error.to_string()))?;
    match (receipt.mode, &receipt.hmac) {
        (ReceiptMode::Signed, Some(mac)) => {
            let Some(key) = key.filter(|key| !key.is_empty()) else {
                return Err(fail(format!("recibo firmado; falta {RECEIPT_KEY_ENV}")));
            };
            let expected = hex(&hmac_sha256(key, &signing_bytes(&receipt)?));
            if !constant_time_eq(expected.as_bytes(), mac.as_bytes()) {
                return Err(fail("la firma HMAC no coincide".into()));
            }
        }
        (ReceiptMode::Unsigned, None) => {}
        _ => return Err(fail("modo y campo hmac incoherentes".into())),
    }
    let root = Path::new(&receipt.project_path);
    for (rel, digest) in &receipt.files {
        let actual = file_sha256(&root.join(rel)).map_err(fail)?;
        if &actual != digest {
            return Err(fail(format!("{rel} cambió desde la promulgación")));
        }
    }
    Ok(Verification {
        mode: receipt.mode,
        files_checked: receipt.files.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231_test_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn hmac_hashes_keys_longer_than_the_block() {
        let key = [0xaau8; 131];
        let mac = hmac_sha256(&key, b"Test Using Larger Than Block-Size Key - Hash Key First");
        assert_eq!(
            hex(&mac),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    fn sample(root: &Path) -> DecreeReceipt {
        fs::create_dir_all(root.join("docs/plans")).unwrap();
        fs::write(root.join("docs/plans/001-demo.md"), "# Demo\n").unwrap();
        DecreeReceipt {
            session_id: "s1".into(),
            project_path: root.to_string_lossy().into(),
            track: "committee".into(),
            artifact_hash: "a".into(),
            task_hash: "t".into(),
            verdicts: BTreeMap::from([("president".into(), "PASS".into())]),
            files: hash_files(root, &["docs/plans/001-demo.md".into()]).unwrap(),
            chosen_option: None,
            ts: "2026-12-14T00:00:00Z".into(),
            mode: ReceiptMode::Unsigned,
            hmac: None,
        }
    }

    #[test]
    fn signed_receipt_detects_tampering_in_receipt_and_files() {
        let root = std::env::temp_dir().join(format!("receipt-{}", uuid::Uuid::new_v4()));
        let receipt = seal(sample(&root), Some(b"secret")).unwrap();
        assert_eq!(receipt.mode, ReceiptMode::Signed);
        let path = write(&root, &receipt).unwrap();
        assert_eq!(verify(&path, Some(b"secret")).unwrap().files_checked, 1);
        assert!(verify(&path, Some(b"other")).unwrap_err().starts_with("E_RECEIPT"));
        assert!(verify(&path, None).unwrap_err().starts_with("E_RECEIPT"));

        let tampered = fs::read_to_string(&path).unwrap().replace("\"PASS\"", "\"BLOCKED\"");
        fs::write(&path, tampered).unwrap();
        assert!(verify(&path, Some(b"secret")).unwrap_err().contains("firma"));

        write(&root, &receipt).unwrap();
        fs::write(root.join("docs/plans/001-demo.md"), "# Demo!\n").unwrap();
        assert!(verify(&path, Some(b"secret")).unwrap_err().contains("001-demo.md"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unsigned_receipt_still_checks_files() {
        let root = std::env::temp_dir().join(format!("receipt-{}", uuid::Uuid::new_v4()));
        let receipt = seal(sample(&root), None).unwrap();
        assert_eq!((receipt.mode, receipt.hmac.clone()), (ReceiptMode::Unsigned, None));
        let path = write(&root, &receipt).unwrap();
        assert_eq!(verify(&path, None).unwrap().files_checked, 1);
        fs::write(root.join("docs/plans/001-demo.md"), "x").unwrap();
        assert!(verify(&path, None).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
