//! Verify compressed TinyASR assets before bounded decompression and atomic activation.
use crate::catalog::{Asset, Pack, valid_filename};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

pub const MAX_UNPACKED_BYTES: u64 = 128 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const VERIFY_CACHE_CAPACITY: usize = 512;

#[derive(Clone, Debug)]
struct VerifyStamp {
    len: u64,
    modified: Option<SystemTime>,
    sha256: String,
}

static VERIFY_CACHE: OnceLock<Mutex<HashMap<PathBuf, VerifyStamp>>> = OnceLock::new();

fn verify_cache() -> &'static Mutex<HashMap<PathBuf, VerifyStamp>> {
    VERIFY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstallReceipt {
    pub schema_version: u32,
    pub id: String,
    pub filename: String,
    pub model_revision: String,
    pub compressed_sha256: String,
    pub unpacked_bytes: u64,
    pub unpacked_sha256: String,
}

#[derive(Debug)]
pub enum InstallError {
    Io(io::Error),
    InvalidName,
    SizeMismatch,
    HashMismatch,
    ExpandedTooLarge,
    AlreadyInstalled,
    MissingReceipt,
    InvalidReceipt,
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "model I/O: {e}"),
            Self::InvalidName => write!(f, "invalid model filename"),
            Self::SizeMismatch => write!(f, "model download size mismatch"),
            Self::HashMismatch => write!(f, "model download SHA-256 mismatch"),
            Self::ExpandedTooLarge => write!(f, "model decompressed size exceeds limit"),
            Self::AlreadyInstalled => write!(f, "model target already exists"),
            Self::MissingReceipt => write!(f, "model install receipt missing"),
            Self::InvalidReceipt => write!(f, "model install receipt does not match catalog"),
        }
    }
}

impl std::error::Error for InstallError {}

impl From<io::Error> for InstallError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub fn verify_compressed(path: &Path, bytes: u64, sha256: &str) -> Result<(), InstallError> {
    verify_file(path, bytes, sha256)
}

pub fn verify_installed(path: &Path, bytes: u64, sha256: &str) -> Result<(), InstallError> {
    verify_file(path, bytes, sha256)
}

pub fn receipt_path(installed_file: &Path) -> PathBuf {
    let mut name = installed_file.file_name().unwrap_or_default().to_os_string();
    name.push(".receipt.json");
    installed_file.with_file_name(name)
}

pub fn read_receipt(installed_file: &Path) -> Result<InstallReceipt, InstallError> {
    let path = receipt_path(installed_file);
    let data = fs::read_to_string(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            InstallError::MissingReceipt
        } else {
            InstallError::Io(error)
        }
    })?;
    serde_json::from_str(&data).map_err(|_| InstallError::InvalidReceipt)
}

pub fn verify_installed_entry(
    path: &Path,
    id: &str,
    filename: &str,
    model_revision: &str,
    compressed_sha256: &str,
    unpacked_bytes: Option<u64>,
    unpacked_sha256: Option<&str>,
) -> Result<(), InstallError> {
    match (unpacked_bytes, unpacked_sha256) {
        (Some(bytes), Some(sha)) => verify_installed(path, bytes, sha),
        (None, None) => {
            let receipt = read_receipt(path)?;
            if receipt.schema_version != 1
                || receipt.id != id
                || receipt.filename != filename
                || receipt.model_revision != model_revision
                || !receipt
                    .compressed_sha256
                    .eq_ignore_ascii_case(compressed_sha256)
                || receipt.unpacked_bytes == 0
                || receipt.unpacked_bytes > MAX_UNPACKED_BYTES
            {
                return Err(InstallError::InvalidReceipt);
            }
            verify_installed(path, receipt.unpacked_bytes, &receipt.unpacked_sha256)
        }
        _ => Err(InstallError::InvalidReceipt),
    }
}

fn verify_file(path: &Path, bytes: u64, sha256: &str) -> Result<(), InstallError> {
    let expected = sha256.to_ascii_lowercase();
    let mut input = File::open(path)?;
    let metadata = input.metadata()?;
    if metadata.len() != bytes {
        return Err(InstallError::SizeMismatch);
    }
    let modified = metadata.modified().ok();
    if let Ok(cache) = verify_cache().lock()
        && let Some(stamp) = cache.get(path)
        && stamp.len == bytes
        && stamp.modified == modified
        && stamp.sha256 == expected
    {
        return Ok(());
    }
    let mut hash = Sha256::new();
    let mut count = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > bytes {
            return Err(InstallError::SizeMismatch);
        }
        hash.update(&buf[..n]);
    }
    if count != bytes {
        return Err(InstallError::SizeMismatch);
    }
    if format!("{:x}", hash.finalize()) != expected {
        return Err(InstallError::HashMismatch);
    }
    if let Ok(mut cache) = verify_cache().lock() {
        if cache.len() >= VERIFY_CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(
            path.to_path_buf(),
            VerifyStamp {
                len: bytes,
                modified,
                sha256: expected,
            },
        );
    }
    Ok(())
}

pub fn install_asset(
    src: &Path,
    dest_dir: &Path,
    asset: &Asset,
    model_revision: &str,
) -> Result<PathBuf, InstallError> {
    install(
        src,
        dest_dir,
        &asset.id,
        &asset.filename,
        model_revision,
        asset.bytes,
        &asset.sha256,
        asset.unpacked_bytes,
        asset.unpacked_sha256.as_deref(),
    )
}

pub fn install_pack(
    src: &Path,
    dest_dir: &Path,
    pack: &Pack,
    model_revision: &str,
) -> Result<PathBuf, InstallError> {
    install(
        src,
        dest_dir,
        &pack.id,
        &pack.filename,
        model_revision,
        pack.bytes,
        &pack.sha256,
        pack.unpacked_bytes,
        pack.unpacked_sha256.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn install(
    src: &Path,
    dest_dir: &Path,
    id: &str,
    filename: &str,
    model_revision: &str,
    bytes: u64,
    sha256: &str,
    expected_unpacked_bytes: Option<u64>,
    expected_unpacked_sha256: Option<&str>,
) -> Result<PathBuf, InstallError> {
    if !valid_filename(filename) {
        return Err(InstallError::InvalidName);
    }
    verify_compressed(src, bytes, sha256)?;
    fs::create_dir_all(dest_dir)?;
    let target = dest_dir.join(
        filename
            .strip_suffix(".gz")
            .ok_or(InstallError::InvalidName)?,
    );
    if target.exists() {
        return Err(InstallError::AlreadyInstalled);
    }
    let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp = dest_dir.join(format!(".tinyvoice-{}-{seq}.part", std::process::id()));
    let receipt_temp = dest_dir.join(format!(
        ".tinyvoice-receipt-{}-{seq}.tmp",
        std::process::id()
    ));
    let result = (|| -> Result<(), InstallError> {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let input = File::open(src)?;
        let mut decoder = GzDecoder::new(input).take(MAX_UNPACKED_BYTES + 1);
        let mut hasher = Sha256::new();
        let mut expanded = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                break;
            }
            expanded += n as u64;
            if expanded > MAX_UNPACKED_BYTES {
                return Err(InstallError::ExpandedTooLarge);
            }
            output.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        output.flush()?;
        output.sync_all()?;
        let actual_sha = format!("{:x}", hasher.finalize());
        if let Some(expected_bytes) = expected_unpacked_bytes
            && expanded != expected_bytes
        {
            return Err(InstallError::SizeMismatch);
        }
        if let Some(expected_sha) = expected_unpacked_sha256
            && actual_sha != expected_sha.to_ascii_lowercase()
        {
            return Err(InstallError::HashMismatch);
        }
        let receipt = InstallReceipt {
            schema_version: 1,
            id: id.to_owned(),
            filename: filename.to_owned(),
            model_revision: model_revision.to_owned(),
            compressed_sha256: sha256.to_ascii_lowercase(),
            unpacked_bytes: expanded,
            unpacked_sha256: actual_sha,
        };
        fs::hard_link(&temp, &target).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                InstallError::AlreadyInstalled
            } else {
                InstallError::Io(error)
            }
        })?;
        let mut rfile = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&receipt_temp)?;
        let json = serde_json::to_vec_pretty(&receipt)
            .map_err(|error| InstallError::Io(io::Error::other(error)))?;
        rfile.write_all(&json)?;
        rfile.flush()?;
        rfile.sync_all()?;
        fs::rename(&receipt_temp, receipt_path(&target))?;
        let _ = fs::remove_file(&temp);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        let _ = fs::remove_file(&receipt_temp);
    }
    result.map(|()| target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn fixture() -> (PathBuf, Vec<u8>, String) {
        let dir = std::env::temp_dir().join(format!(
            "tinyvoice-pack-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"known model bytes").unwrap();
        let compressed = encoder.finish().unwrap();
        let sha = format!("{:x}", Sha256::digest(&compressed));
        fs::write(dir.join("model.tzf.gz"), &compressed).unwrap();
        (dir, compressed, sha)
    }

    #[test]
    fn verifies_then_installs_atomically_without_replacing_previous_file() {
        let (dir, compressed, sha) = fixture();
        let src = dir.join("model.tzf.gz");
        let out = dir.join("installed");
        let unpacked_sha = format!("{:x}", Sha256::digest(b"known model bytes"));
        let target = install(
            &src,
            &out,
            "model",
            "model.tzf.gz",
            "0000000000000000000000000000000000000000",
            compressed.len() as u64,
            &sha,
            Some(17),
            Some(&unpacked_sha),
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"known model bytes");
        assert!(receipt_path(&target).exists());
        assert!(matches!(
            install(
                &src,
                &out,
                "model",
                "model.tzf.gz",
                "0000000000000000000000000000000000000000",
                compressed.len() as u64,
                &sha,
                Some(17),
                Some(&unpacked_sha),
            ),
            Err(InstallError::AlreadyInstalled)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"known model bytes");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn receipt_verifies_pack_without_manifest_unpacked_digest_and_rejects_tampering() {
        let (dir, compressed, sha) = fixture();
        let src = dir.join("model.tzf.gz");
        let out = dir.join("installed");
        let rev = "1111111111111111111111111111111111111111";
        let target = install(
            &src,
            &out,
            "model",
            "model.tzf.gz",
            rev,
            compressed.len() as u64,
            &sha,
            None,
            None,
        )
        .unwrap();
        assert!(verify_installed_entry(&target, "model", "model.tzf.gz", rev, &sha, None, None).is_ok());
        assert!(matches!(
            verify_installed_entry(
                &target,
                "model",
                "model.tzf.gz",
                "2222222222222222222222222222222222222222",
                &sha,
                None,
                None
            ),
            Err(InstallError::InvalidReceipt)
        ));
        fs::write(&target, b"tampered payload!").unwrap();
        assert!(matches!(
            verify_installed_entry(&target, "model", "model.tzf.gz", rev, &sha, None, None),
            Err(InstallError::HashMismatch)
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_tampering_truncation_and_corrupt_gzip() {
        let (dir, mut compressed, sha) = fixture();
        let unpacked_sha = format!("{:x}", Sha256::digest(b"known model bytes"));
        let src = dir.join("model.tzf.gz");
        let out = dir.join("installed");
        let rev = "0000000000000000000000000000000000000000";
        compressed[10] ^= 1;
        fs::write(&src, &compressed).unwrap();
        assert!(matches!(
            install(
                &src,
                &out,
                "model",
                "model.tzf.gz",
                rev,
                compressed.len() as u64,
                &sha,
                Some(17),
                Some(&unpacked_sha),
            ),
            Err(InstallError::HashMismatch)
        ));
        assert!(!out.exists());
        assert!(matches!(
            install(
                &src,
                &out,
                "model",
                "model.tzf.gz",
                rev,
                compressed.len() as u64 + 1,
                &sha,
                Some(17),
                Some(&unpacked_sha),
            ),
            Err(InstallError::SizeMismatch)
        ));
        let corrupted_sha = format!("{:x}", Sha256::digest(&compressed));
        assert!(
            install(
                &src,
                &out,
                "model",
                "model.tzf.gz",
                rev,
                compressed.len() as u64,
                &corrupted_sha,
                Some(17),
                Some(&unpacked_sha),
            )
            .is_err()
        );
        assert!(!out.join("model.tzf").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_compressed_asset_with_wrong_installed_digest() {
        let (dir, compressed, sha) = fixture();
        let out = dir.join("installed");
        assert!(matches!(
            install(
                &dir.join("model.tzf.gz"),
                &out,
                "model",
                "model.tzf.gz",
                "0000000000000000000000000000000000000000",
                compressed.len() as u64,
                &sha,
                Some(17),
                Some(&format!("{:x}", Sha256::digest(b"different content"))),
            ),
            Err(InstallError::HashMismatch)
        ));
        assert!(!out.join("model.tzf").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
