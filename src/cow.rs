use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

/// Pure-Rust SHA-256 (FIPS 180-4) with zero external dependencies.
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = String::with_capacity(64);
        for word in &self.state {
            out.push_str(&format!("{:08x}", word));
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i],
                block[4 * i + 1],
                block[4 * i + 2],
                block[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneStrategy {
    ApfsClonefile,
    LinuxFiclone,
    HardLink,
    ByteCopy,
}

impl CloneStrategy {
    pub fn as_str(&self) -> &'static str {
        match self {
            CloneStrategy::ApfsClonefile => "apfs-clonefile",
            CloneStrategy::LinuxFiclone => "linux-ficlone",
            CloneStrategy::HardLink => "hardlink",
            CloneStrategy::ByteCopy => "byte-copy",
        }
    }
}

#[cfg(target_os = "macos")]
fn try_apfs_clonefile(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn clonefile(src: *const std::ffi::c_char, dst: *const std::ffi::c_char, flags: u32)
            -> i32;
    }
    let Ok(c_src) = CString::new(src.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dst) = CString::new(dst.as_os_str().as_bytes()) else {
        return false;
    };
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn try_apfs_clonefile(_src: &Path, _dst: &Path) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn try_linux_ficlone(src: &Path, dst: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    const FICLONE: u64 = 0x4004_9409;
    extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }
    let Ok(src_file) = File::open(src) else {
        return false;
    };
    let Ok(dst_file) = File::create(dst) else {
        return false;
    };
    let res = unsafe {
        ioctl(
            dst_file.as_raw_fd(),
            FICLONE as std::ffi::c_ulong,
            src_file.as_raw_fd(),
        )
    };
    if res == 0 {
        if let Ok(meta) = src_file.metadata() {
            let _ = dst_file.set_permissions(meta.permissions());
        }
        true
    } else {
        let _ = fs::remove_file(dst);
        false
    }
}

#[cfg(not(target_os = "linux"))]
fn try_linux_ficlone(_src: &Path, _dst: &Path) -> bool {
    false
}

/// Copy a file using native CoW when available, falling back cleanly to a byte copy.
/// Never hardlinks to mutable working files unless `allow_hardlink` is true (e.g. immutable CAS blobs).
pub fn cow_copy_file(src: &Path, dst: &Path, allow_hardlink: bool) -> io::Result<CloneStrategy> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if dst.exists() || dst.symlink_metadata().is_ok() {
        let _ = fs::remove_file(dst);
    }

    if try_apfs_clonefile(src, dst) {
        return Ok(CloneStrategy::ApfsClonefile);
    }
    if try_linux_ficlone(src, dst) {
        return Ok(CloneStrategy::LinuxFiclone);
    }
    if allow_hardlink && fs::hard_link(src, dst).is_ok() {
        return Ok(CloneStrategy::HardLink);
    }
    fs::copy(src, dst)?;
    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    Ok(CloneStrategy::ByteCopy)
}

/// Store a file into the content-addressed object store (`objects/<aa>/<sha256>`).
/// Returns `(sha256, size, reused_existing, strategy)`.
pub fn store_blob(
    src: &Path,
    objects_dir: &Path,
) -> io::Result<(String, u64, bool, CloneStrategy)> {
    let meta = fs::metadata(src)?;
    let size = meta.len();
    let hash = sha256_file(src)?;
    let shard = objects_dir.join(&hash[..2]);
    let obj_path = shard.join(&hash);
    if obj_path.exists() {
        return Ok((hash, size, true, CloneStrategy::HardLink));
    }
    fs::create_dir_all(&shard)?;
    let tmp = shard.join(format!(".tmp-{}-{}", hash, std::process::id()));
    let strat = cow_copy_file(src, &tmp, false)?;
    // Atomic rename into CAS store
    if let Err(err) = fs::rename(&tmp, &obj_path) {
        let _ = fs::remove_file(&tmp);
        if obj_path.exists() {
            return Ok((hash, size, true, strat));
        }
        return Err(err);
    }
    Ok((hash, size, false, strat))
}

/// Restore a file from the CAS object store using native CoW (mutable target, so never hardlink to CAS).
pub fn restore_blob(
    objects_dir: &Path,
    hash: &str,
    dst: &Path,
    mode: u32,
) -> io::Result<CloneStrategy> {
    let obj_path = objects_dir.join(&hash[..2]).join(hash);
    let strat = cow_copy_file(&obj_path, dst, false)?;
    apply_mode(dst, mode);
    Ok(strat)
}

#[cfg(unix)]
pub fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
pub fn file_mode(_meta: &fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
pub fn apply_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if mode != 0 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777));
    }
}

#[cfg(not(unix))]
pub fn apply_mode(_path: &Path, _mode: u32) {}

pub fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
