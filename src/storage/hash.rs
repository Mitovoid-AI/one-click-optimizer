//! SHA-256 of files with Windows CNG (no extra crate), and a plain
//! byte-for-byte comparison used right before a copy is removed.

use super::Progress;
use std::ffi::c_void;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// BCRYPT_SHA256_ALG_HANDLE (Windows 10+ pseudo-handle).
const SHA256: *mut c_void = 0x41 as *mut c_void;
const CHUNK: usize = 1 << 20;
/// How much of each end `edges` reads.
pub const EDGE: u64 = 64 << 10;

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptCreateHash(alg: *mut c_void, hash: *mut *mut c_void, obj: *mut u8, cb_obj: u32, secret: *const u8, cb_secret: u32, flags: u32) -> i32;
    fn BCryptHashData(hash: *mut c_void, input: *const u8, cb: u32, flags: u32) -> i32;
    fn BCryptFinishHash(hash: *mut c_void, out: *mut u8, cb: u32, flags: u32) -> i32;
    fn BCryptDestroyHash(hash: *mut c_void) -> i32;
}

pub type Digest = [u8; 32];

struct Hasher(*mut c_void);

impl Hasher {
    fn new() -> std::io::Result<Hasher> {
        let mut h = std::ptr::null_mut();
        let st = unsafe { BCryptCreateHash(SHA256, &mut h, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0) };
        if st < 0 || h.is_null() {
            return Err(std::io::Error::other(format!("SHA-256 unavailable (0x{st:08x})")));
        }
        Ok(Hasher(h))
    }
    fn update(&mut self, data: &[u8]) {
        unsafe { BCryptHashData(self.0, data.as_ptr(), data.len() as u32, 0) };
    }
    fn finish(self) -> Digest {
        let mut out = [0u8; 32];
        unsafe { BCryptFinishHash(self.0, out.as_mut_ptr(), 32, 0) };
        out
    }
}

impl Drop for Hasher {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}

pub fn digest(data: &[u8]) -> Digest {
    let mut h = Hasher::new().expect("SHA-256");
    h.update(data);
    h.finish()
}

/// SHA-256 of the whole file. Stops early (error) when the scan is cancelled.
pub fn file(path: &Path, progress: Option<&Progress>) -> std::io::Result<Digest> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Hasher::new()?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if progress.is_some_and(|p| p.cancelled()) {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish())
}

/// SHA-256 of the size plus the first and last 64 KB: a quick first sort
/// before whole files are hashed.
pub fn edges(path: &Path, size: u64) -> std::io::Result<Digest> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Hasher::new()?;
    h.update(&size.to_le_bytes());
    let head = EDGE.min(size) as usize;
    let mut buf = vec![0u8; head];
    f.read_exact(&mut buf)?;
    h.update(&buf);
    if size > EDGE {
        let tail = EDGE.min(size - EDGE) as usize;
        f.seek(SeekFrom::Start(size - tail as u64))?;
        let mut buf = vec![0u8; tail];
        f.read_exact(&mut buf)?;
        h.update(&buf);
    }
    Ok(h.finish())
}

/// Are the two files byte-for-byte the same?
pub fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (ma, mb) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            // Both at the end (lengths were equal).
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

pub fn hex(d: &Digest) -> String {
    crate::util::hex_encode(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digest() {
        assert_eq!(hex(&digest(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn files_hash_and_compare() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-hash-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let big: Vec<u8> = (0..(3 * CHUNK + 77)).map(|i| (i * 7 % 251) as u8).collect();
        let (a, b, c) = (base.join("a"), base.join("b"), base.join("c"));
        std::fs::write(&a, &big).unwrap();
        std::fs::write(&b, &big).unwrap();
        let mut other = big.clone();
        other[CHUNK + 5] ^= 1; // same size, same ends, one byte different in the middle
        std::fs::write(&c, &other).unwrap();
        assert_eq!(file(&a, None).unwrap(), digest(&big));
        assert_eq!(edges(&a, big.len() as u64).unwrap(), edges(&c, big.len() as u64).unwrap(), "ends match");
        assert_ne!(file(&a, None).unwrap(), file(&c, None).unwrap());
        assert!(same_bytes(&a, &b).unwrap());
        assert!(!same_bytes(&a, &c).unwrap());
        std::fs::write(base.join("small"), b"hi").unwrap();
        assert!(edges(&base.join("small"), 2).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }
}
