use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::HubError;
use crate::types::now_ms;

/// Default loopback TCP port for the local Lens Hub daemon.
pub const DEFAULT_HUB_PORT: u16 = 4748;

/// Environment variable overriding the default Hub discovery/state directory.
pub const ENV_HUB_DIR: &str = "LENS_HUB_DIR";

/// File name of the local discovery descriptor inside the Hub directory.
pub const HUB_DESCRIPTOR_FILE: &str = "hub.json";

/// File name of the append-only JSONL event store inside the Hub directory.
pub const STORE_FILE: &str = "store.jsonl";

static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Discovery metadata written by a running `lens-hub` instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubDescriptor {
    pub protocol_version: u32,
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub store_path: String,
    pub started_at_ms: u64,
}

impl HubDescriptor {
    /// Returns the HTTP base URL (`http://<host>:<port>`) for this Hub instance.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }
}

/// Resolves the Hub state/discovery directory, honoring `dir_override` first,
/// then the `LENS_HUB_DIR` environment variable, then `<temp_dir>/lens-hub`.
pub fn resolve_hub_dir(dir_override: Option<&Path>) -> PathBuf {
    if let Some(dir) = dir_override {
        return dir.to_path_buf();
    }
    if let Some(env_dir) = std::env::var_os(ENV_HUB_DIR)
        && !env_dir.is_empty()
    {
        return PathBuf::from(env_dir);
    }
    std::env::temp_dir().join("lens-hub")
}

/// Ensures `dir` exists and sets Unix directory permissions to `0o700`.
pub fn ensure_hub_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Sets Unix file permissions to `0o600` (owner read/write only).
pub fn set_private_file_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Opens (or creates) a file with `0o600` permissions on Unix.
pub fn open_private_file(path: &Path, append: bool, read: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).read(read);
    if append {
        opts.append(true);
    } else {
        opts.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    set_private_file_permissions(path)?;
    Ok(file)
}

/// Writes `hub.json` atomically inside `dir` with `0o600` permissions on Unix.
pub fn write_descriptor(dir: &Path, descriptor: &HubDescriptor) -> Result<PathBuf, HubError> {
    ensure_hub_dir(dir)?;
    let final_path = dir.join(HUB_DESCRIPTOR_FILE);
    let tmp_name = format!(
        ".hub-{}-{}.tmp",
        std::process::id(),
        ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let tmp_path = dir.join(tmp_name);

    let payload = serde_json::to_vec_pretty(descriptor)?;
    {
        let mut file = open_private_file(&tmp_path, false, false)?;
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, &final_path)?;
    set_private_file_permissions(&final_path)?;
    Ok(final_path)
}

/// Removes `hub.json` inside `dir` only if its token matches `expected_token`.
pub fn remove_descriptor_if_matching(dir: &Path, expected_token: &str) {
    let path = dir.join(HUB_DESCRIPTOR_FILE);
    if let Ok(content) = fs::read_to_string(&path)
        && let Ok(desc) = serde_json::from_str::<HubDescriptor>(&content)
        && desc.token == expected_token
    {
        let _ = fs::remove_file(path);
    }
}

/// Reads and parses `hub.json` from the resolved discovery directory.
pub fn discover_hub(dir_override: Option<&Path>) -> Result<HubDescriptor, HubError> {
    let dir = resolve_hub_dir(dir_override);
    let path = dir.join(HUB_DESCRIPTOR_FILE);
    let raw = fs::read_to_string(&path).map_err(|err| {
        HubError::Discovery(format!(
            "unable to read hub descriptor at {}: {err}",
            path.display()
        ))
    })?;
    let descriptor: HubDescriptor = serde_json::from_str(&raw).map_err(|err| {
        HubError::Discovery(format!(
            "invalid hub descriptor at {}: {err}",
            path.display()
        ))
    })?;
    if descriptor.token.is_empty() || descriptor.port == 0 {
        return Err(HubError::Discovery(format!(
            "incomplete hub descriptor at {}",
            path.display()
        )));
    }
    Ok(descriptor)
}

/// Generates an unpredictable 64-hex-character (256-bit) local bearer token.
///
/// Uses OS cryptographic randomness (`/dev/urandom`) when available, falling back
/// to a high-entropy splitmix64 mix of PID, monotonic/wall clocks, address space
/// entropy, and an atomic counter.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    if !fill_os_random(&mut bytes) {
        fill_fallback_entropy(&mut bytes);
    }
    hex_encode(&bytes)
}

/// Generates a unique collision-resistant identifier with the given prefix.
pub fn generate_id(prefix: &str) -> String {
    let seq = ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 4];
    if !fill_os_random(&mut rand_bytes) {
        let mut buf = [0u8; 32];
        fill_fallback_entropy(&mut buf);
        rand_bytes.copy_from_slice(&buf[..4]);
    }
    let rand_u32 = u32::from_be_bytes(rand_bytes);
    format!("{prefix}-{:x}-{seq:04x}-{rand_u32:08x}", now_ms())
}

fn fill_os_random(out: &mut [u8]) -> bool {
    #[cfg(unix)]
    {
        if let Ok(mut file) = File::open("/dev/urandom")
            && file.read_exact(out).is_ok()
        {
            return true;
        }
    }
    let _ = out;
    false
}

fn fill_fallback_entropy(out: &mut [u8]) {
    let stack_anchor: u64 = (&out as *const _ as usize) as u64;
    let t0 = Instant::now();
    let mut state = now_ms()
        ^ (u64::from(std::process::id()).rotate_left(17))
        ^ (ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        ^ stack_anchor.rotate_left(29)
        ^ (t0.elapsed().as_nanos() as u64);

    for chunk in out.chunks_mut(8) {
        state = splitmix64_next(&mut state);
        let bytes = state.to_le_bytes();
        for (dst, src) in chunk.iter_mut().zip(bytes.iter()) {
            *dst = *src;
        }
    }
}

fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
