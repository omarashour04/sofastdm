//! Windows file helpers: positional writes, sparse files, free space, download marking.
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Without this, NTFS writes zeros over everything before a write in the middle of a new
/// file, so the last connection's first write would stall on filling the whole file.
pub fn set_sparse(f: &File, on: bool) -> bool {
    let arg = FILE_SET_SPARSE_BUFFER { SetSparse: on as _ };
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            &arg as *const _ as _,
            std::mem::size_of::<FILE_SET_SPARSE_BUFFER>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
        ) != 0
    }
}

pub fn free_space(dir: &Path) -> Option<u64> {
    let w: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (ok != 0).then_some(free)
}

pub fn open_part(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

pub fn write_at(f: &File, mut data: &[u8], mut off: u64) -> io::Result<()> {
    while !data.is_empty() {
        let n = f.seek_write(data, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        off += n as u64;
    }
    Ok(())
}

/// Same "came from the internet" mark browsers add, so SmartScreen still checks programs.
pub fn mark_of_the_web(path: &Path) {
    let mut p = path.as_os_str().to_owned();
    p.push(":Zone.Identifier");
    let _ = std::fs::write(p, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

/// 128 unguessable bits.
pub fn random() -> Option<[u8; 16]> {
    use windows_sys::Win32::Security::Cryptography::*;
    let mut b = [0u8; 16];
    let r = unsafe { BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), 16, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    (r == 0).then_some(b)
}

/// Encrypts with the Windows account, so saved cookies are useless to anyone else.
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, true)
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, false)
}

fn crypt(data: &[u8], lock: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    unsafe {
        let ok = if lock {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Some(v)
    }
}
