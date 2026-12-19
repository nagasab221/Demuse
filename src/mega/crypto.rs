//! MEGA's client-side encryption. File contents are AES-128-CTR, node keys are
//! AES-ECB wrapped with the folder key, names are AES-CBC, and every file key
//! carries a 64-bit checksum (a CBC-MAC over growing chunks, condensed).

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, StreamCipherSeek};
use aes::Aes128;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

pub fn b64(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

pub fn to_b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

fn xor16(a: &[u8], b: &[u8]) -> [u8; 16] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// A file's 32-byte node key, split into its parts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileKey {
    pub aes: [u8; 16],
    pub nonce: [u8; 8],
    pub mac: [u8; 8],
}

impl FileKey {
    pub fn from_bytes(k: &[u8]) -> Option<FileKey> {
        if k.len() != 32 {
            return None;
        }
        Some(FileKey {
            aes: xor16(&k[..16], &k[16..]),
            nonce: k[16..24].try_into().ok()?,
            mac: k[24..32].try_into().ok()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        let mut out = [0; 32];
        out[16..24].copy_from_slice(&self.nonce);
        out[24..].copy_from_slice(&self.mac);
        let first = xor16(&self.aes, &out[16..]);
        out[..16].copy_from_slice(&first);
        out
    }

    /// Encrypts or decrypts `data`, which sits at byte `offset` of the file.
    pub fn apply(&self, offset: u64, data: &mut [u8]) {
        let mut iv = [0; 16];
        iv[..8].copy_from_slice(&self.nonce);
        let mut c = ctr::Ctr64BE::<Aes128>::new(&self.aes.into(), &iv.into());
        c.seek(offset);
        c.apply_keystream(data);
    }
}

/// Unwraps a node key with the folder's key.
pub fn unwrap_key(data: &[u8], folder_key: &[u8; 16]) -> Vec<u8> {
    let c = Aes128::new(folder_key.into());
    let mut out = data.to_vec();
    for b in out.chunks_exact_mut(16) {
        c.decrypt_block(GenericArray::from_mut_slice(b));
    }
    out
}

/// Wraps a node key (used to build test folders).
pub fn wrap_key(data: &[u8], folder_key: &[u8; 16]) -> Vec<u8> {
    let c = Aes128::new(folder_key.into());
    let mut out = data.to_vec();
    for b in out.chunks_exact_mut(16) {
        c.encrypt_block(GenericArray::from_mut_slice(b));
    }
    out
}

/// How MEGA encrypts names and thumbnails.
pub fn decrypt_cbc(data: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let c = Aes128::new(key.into());
    let mut prev = [0u8; 16];
    let mut out = Vec::with_capacity(data.len());
    for b in data.chunks_exact(16) {
        let mut x = GenericArray::clone_from_slice(b);
        c.decrypt_block(&mut x);
        out.extend_from_slice(&xor16(&x, &prev));
        prev.copy_from_slice(b);
    }
    out
}

/// Reads the name out of a node's encrypted attributes; `None` when the key
/// is wrong (the plaintext must start with `MEGA{`).
pub fn decrypt_name(at: &[u8], key: &[u8; 16]) -> Option<String> {
    Some(decrypt_attrs(at, key)?.name)
}

/// What a node's encrypted attributes say.
pub struct Attrs {
    pub name: String,
    /// Four CRCs that MEGA's apps take over samples of the file before it's
    /// encrypted, so copies uploaded separately still share them. Not every
    /// uploader sets them.
    pub print: Option<[u8; 16]>,
    /// When the file was last changed before its upload, in Unix time.
    pub time: Option<u64>,
}

pub fn decrypt_attrs(at: &[u8], key: &[u8; 16]) -> Option<Attrs> {
    let out = decrypt_cbc(at, key);
    let json = out.strip_prefix(b"MEGA")?;
    let end = json.iter().position(|&b| b == 0).unwrap_or(json.len());
    let v: serde_json::Value = serde_json::from_slice(&json[..end]).ok()?;
    let c = v.get("c").and_then(|c| b64(c.as_str()?)).unwrap_or_default();
    Some(Attrs { name: v.get("n")?.as_str()?.to_string(), print: c.get(..16).and_then(|p| p.try_into().ok()), time: c.get(16..).and_then(date_of) })
}

/// The date after the CRCs: how many bytes it takes, then those, lowest first.
fn date_of(d: &[u8]) -> Option<u64> {
    let (n, rest) = d.split_first()?;
    let t = rest.get(..*n as usize).filter(|b| b.len() <= 8)?.iter().rev().fold(0u64, |t, b| t << 8 | *b as u64);
    (1..4_102_444_800).contains(&t).then_some(t) // up to the year 2100
}

pub fn encrypt_name(name: &str, key: &[u8; 16]) -> Vec<u8> {
    let c = Aes128::new(key.into());
    let mut data = format!("MEGA{}", serde_json::json!({ "n": name })).into_bytes();
    data.resize(data.len().div_ceil(16) * 16, 0);
    let mut prev = [0u8; 16];
    for b in data.chunks_exact_mut(16) {
        let mut x = GenericArray::from(xor16(b, &prev));
        c.encrypt_block(&mut x);
        b.copy_from_slice(&x);
        prev.copy_from_slice(&x);
    }
    data
}

/// MEGA's checksum chunks: 128 KB, 256 KB, … 1 MB, then 1 MB each.
pub fn mac_chunks(size: u64) -> Vec<(u64, usize)> {
    let (mut pos, mut step, mut out) = (0, 0x20000u64, Vec::new());
    while pos < size {
        let n = step.min(size - pos);
        out.push((pos, n as usize));
        pos += n;
        step = (step + 0x20000).min(0x100000);
    }
    out
}

fn chunk_mac(c: &Aes128, nonce: &[u8; 8], plain: &[u8]) -> [u8; 16] {
    let mut m = GenericArray::from([0u8; 16]);
    m[..8].copy_from_slice(nonce);
    m[8..].copy_from_slice(nonce);
    for b in plain.chunks(16) {
        for (x, y) in m.iter_mut().zip(b) {
            *x ^= y;
        }
        c.encrypt_block(&mut m);
    }
    m.into()
}

/// The checksum of a decrypted file, worked out on several threads. Returns
/// `Ok(None)` when `cancel` was set. `progress` counts bytes as they're read.
pub fn file_mac(
    file: &std::fs::File,
    size: u64,
    key: &FileKey,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64) + Sync),
) -> io::Result<Option<[u8; 8]>> {
    let c = Aes128::new(&key.aes.into());
    let chunks = mac_chunks(size);
    let macs = Mutex::new(vec![[0u8; 16]; chunks.len()]);
    let next = AtomicUsize::new(0);
    let failed: Mutex<Option<io::Error>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..4.min(chunks.len()) {
            s.spawn(|| {
                let mut buf = vec![0u8; 0x100000];
                while !cancel.load(Ordering::Relaxed) && failed.lock().unwrap().is_none() {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(pos, n)) = chunks.get(i) else { break };
                    if let Err(e) = file.read_exact_at(&mut buf[..n], pos) {
                        *failed.lock().unwrap() = Some(e);
                        break;
                    }
                    let m = chunk_mac(&c, &key.nonce, &buf[..n]);
                    macs.lock().unwrap()[i] = m;
                    progress(n as u64);
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut m = GenericArray::from([0u8; 16]);
    for x in macs.into_inner().unwrap() {
        m = GenericArray::from(xor16(&m, &x));
        c.encrypt_block(&mut m);
    }
    Ok(Some(std::array::from_fn(|i| if i < 4 { m[i] ^ m[i + 4] } else { m[i + 4] ^ m[i + 8] })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_in_fingerprints() {
        assert_eq!(date_of(&[4, 0x00, 0xe4, 0x0b, 0x54]), Some(1_410_065_408));
        assert_eq!(date_of(&[5, 0x00, 0xe4, 0x0b, 0x54, 0]), Some(1_410_065_408));
        for bad in [&[][..], &[4, 1, 2], &[0], &[4, 255, 255, 255, 255], &[9, 1, 0, 0, 0, 0, 0, 0, 0, 0]] {
            assert_eq!(date_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn key_round_trip_and_ctr_seek() {
        let raw: Vec<u8> = (0..32).map(|i| i * 7 + 3).collect();
        let k = FileKey::from_bytes(&raw).unwrap();
        assert_eq!(k.to_bytes().to_vec(), raw);
        let plain: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let mut whole = plain.clone();
        k.apply(0, &mut whole);
        let mut tail = plain[1234..].to_vec();
        k.apply(1234, &mut tail);
        assert_eq!(whole[1234..], tail[..]);
    }

    #[test]
    fn names() {
        let k = [9u8; 16];
        let at = encrypt_name("héllo \"x\".mp4", &k);
        assert_eq!(decrypt_name(&at, &k).as_deref(), Some("héllo \"x\".mp4"));
        assert_eq!(decrypt_name(&at, &[8u8; 16]), None);
    }

    #[test]
    fn chunk_layout() {
        let c = mac_chunks(5_000_000);
        assert_eq!(c[0], (0, 131072));
        assert_eq!(c[1], (131072, 262144));
        assert_eq!(c[7], (3670016, 1048576));
        assert_eq!(c.iter().map(|x| x.1 as u64).sum::<u64>(), 5_000_000);
    }
}
