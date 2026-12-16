//! macOS system calls and types the `libc` crate leaves out, plus small wrappers.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub use libc::{
    c_int, c_void, getattrlistbulk, proc_pidinfo, proc_pidpath, renameatx_np, renamex_np, rlimit,
    statfs,
};

pub const VREG: u32 = 1;
pub const VDIR: u32 = 2;
pub const VLNK: u32 = 5;

pub const EF_IS_PURGEABLE: u64 = 0x0000_0008;
pub const EF_IS_SPARSE: u64 = 0x0000_0010;
pub const EF_SHARES_ALL_BLOCKS: u64 = 0x0000_0040;
pub const SF_DATALESS: u32 = 0x4000_0000;
pub const SF_RESTRICTED: u32 = 0x0008_0000;
pub const FSOPT_NOFOLLOW: u32 = 0x0000_0001;
pub const ATTR_CMN_ERROR: u32 = 0x2000_0000;
pub const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
pub const RENAME_NOFOLLOW_ANY: u32 = 0x0000_0010;
pub const QOS_CLASS_UTILITY: u32 = 0x19;
pub const IOPOL_SCOPE_PROCESS: i32 = 0;
pub const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: i32 = 3;
pub const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: i32 = 1;

unsafe extern "C" {
    fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
    fn pthread_set_qos_class_self_np(class: u32, priority: c_int) -> c_int;
    fn removefile(path: *const std::ffi::c_char, state: *mut c_void, flags: u32) -> c_int;
}

/// The Mach task port of this process, for the `proc_pidinfo` family. (`mach_task_self` is a
/// macro in the headers that reads a kernel-shared variable; it is not a function to call.)
pub fn mach_task_self() -> libc::mach_port_t {
    // SAFETY: reading the kernel-shared variable the Mach headers' macro reads.
    #[allow(deprecated)]
    unsafe {
        libc::mach_task_self_
    }
}

/// `path` as a CString; None when it holds a NUL byte (which no real path does).
pub fn cs(path: impl AsRef<OsStr>) -> Option<CString> {
    CString::new(path.as_ref().as_bytes()).ok()
}

pub fn errno() -> io::Error {
    io::Error::last_os_error()
}

/// Deletes a file or an empty directory the way `rm` does (no Trash).
pub fn remove_file(path: &Path) -> io::Result<()> {
    let p = cs(path).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: plain syscall on a valid C string.
    if unsafe { removefile(p.as_ptr(), std::ptr::null_mut(), 0) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// Buffer size for `getattrlistbulk` directory reads.
pub const BULK_BUF: usize = 128 * 1024;

/// The kernel's own listing of one directory level, through `getattrlistbulk`, reusing a
/// caller-owned buffer so hot scans avoid per-directory 128 KiB allocations and zero-fills.
pub fn getattrlistbulk_dir_with_buf(
    fd: c_int,
    attrs: &mut libc::attrlist,
    buf: &mut [u8],
    mut read: impl FnMut(&[u8]),
) -> io::Result<()> {
    let cap = buf.len();
    loop {
        // SAFETY: buffer and attribute list are valid for the call's size.
        let n = unsafe {
            getattrlistbulk(
                fd,
                attrs as *mut libc::attrlist as *mut c_void,
                buf.as_mut_ptr() as *mut c_void,
                cap,
                (libc::FSOPT_ATTR_CMN_EXTENDED | FSOPT_NOFOLLOW) as u64,
            )
        };
        if n < 0 {
            return Err(errno());
        }
        if n == 0 {
            return Ok(());
        }
        let mut e = 0;
        for _ in 0..n {
            let elen = u32::from_ne_bytes(buf[e..e + 4].try_into().expect("4 bytes")) as usize;
            let entry = &buf[e + 4..e + elen];
            e += elen;
            read(entry);
        }
    }
}

/// The kernel's own listing of one directory level, through `getattrlistbulk`.
///
/// `attrs` is the attribute list to ask for; `read` turns one entry buffer into a value.
pub fn getattrlistbulk_dir<T>(
    fd: c_int,
    attrs: &mut libc::attrlist,
    mut read: impl FnMut(&[u8]) -> Option<T>,
) -> io::Result<Vec<T>> {
    let mut buf = vec![0u8; BULK_BUF];
    let mut out = Vec::new();
    getattrlistbulk_dir_with_buf(fd, attrs, &mut buf, |entry| {
        if let Some(v) = read(entry) {
            out.push(v);
        }
    })?;
    Ok(out)
}

/// Puts a worker thread at utility QoS (live updates, so they never get in the way).
pub fn set_utility_qos() {
    // SAFETY: plain pthread call on the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
    }
}

static DATALESS_OFF: std::sync::Once = std::sync::Once::new();

/// iCloud placeholders are recorded, never downloaded. Called once per process.
pub fn disable_dataless_materialization() {
    DATALESS_OFF.call_once(|| {
        // SAFETY: plain syscall.
        unsafe {
            setiopolicy_np(
                IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                IOPOL_SCOPE_PROCESS,
                IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
            );
        }
    });
}

/// An `attrlist` asking for what the scanner reads per entry.
pub fn scanner_attrlist(want_private: bool) -> libc::attrlist {
    // SAFETY: attrlist is plain integers.
    let mut al: libc::attrlist = unsafe { std::mem::zeroed() };
    al.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    al.commonattr = libc::ATTR_CMN_RETURNED_ATTRS
        | libc::ATTR_CMN_NAME
        | ATTR_CMN_ERROR
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_MODTIME
        | libc::ATTR_CMN_FLAGS
        | libc::ATTR_CMN_FILEID;
    al.fileattr =
        libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
    al.forkattr =
        libc::ATTR_CMNEXT_CLONEID | libc::ATTR_CMNEXT_EXT_FLAGS | ATTR_CMNEXT_CLONE_REFCNT;
    if want_private {
        al.forkattr |= libc::ATTR_CMNEXT_PRIVATESIZE;
    }
    al
}

/// Where the volume holding `path` is mounted; None when `path` can't be statfs'ed.
pub fn mount_point(path: &Path) -> Option<String> {
    let p = cs(path)?;
    // SAFETY: valid path and output struct.
    let st = unsafe {
        let mut s: statfs = std::mem::zeroed();
        if libc::statfs(p.as_ptr(), &mut s) != 0 {
            return None;
        }
        s
    };
    let name = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr() as *const std::ffi::c_char) };
    Some(name.to_string_lossy().into_owned())
}

/// Free bytes `statfs` reports for the volume holding `path`.
pub fn free_bytes(path: &str) -> u64 {
    let Some(p) = cs(path) else { return 0 };
    // SAFETY: valid path and output struct.
    unsafe {
        let mut s: statfs = std::mem::zeroed();
        if libc::statfs(p.as_ptr(), &mut s) != 0 {
            return 0;
        }
        (s.f_bavail as u64) * (s.f_bsize as u64)
    }
}

/// The number of cores to scan with: more threads only add lock contention on APFS.
pub fn default_threads() -> usize {
    let mut p: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    // SAFETY: sysctl with matching buffer sizes.
    let ok = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            &mut p as *mut i32 as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) == 0
            && p > 0
    };
    let p = if ok {
        p
    } else {
        len = std::mem::size_of::<i32>();
        if unsafe {
            libc::sysctlbyname(
                c"hw.physicalcpu".as_ptr(),
                &mut p as *mut i32 as *mut c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || p <= 0
        } {
            4
        } else {
            p
        }
    };
    (p as usize).clamp(4, 64)
}

/// Raises the open-file limit, so deep trees don't run out of descriptors.
pub fn raise_open_file_limit() {
    // SAFETY: plain rlimit calls.
    unsafe {
        let mut rl: rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) != 0 || rl.rlim_cur >= 65536 {
            return;
        }
        let want = rl.rlim_max.min(65536);
        rl.rlim_cur = want;
        if libc::setrlimit(libc::RLIMIT_NOFILE, &rl) != 0 {
            rl.rlim_cur = 10240;
            libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
        }
    }
}

/// Blocks of the volume that holds `path` are used by this volume alone (APFS volumes share
/// their container's free space). 0 when it can't be read.
pub fn volume_space_used(path: &str) -> u64 {
    let Some(p) = cs(path) else { return 0 };
    // SAFETY: attribute list and buffer sizes match what is asked for.
    unsafe {
        let mut al: libc::attrlist = std::mem::zeroed();
        al.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        al.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED;
        let mut buf = [0u8; 4 + std::mem::size_of::<i64>()];
        if libc::getattrlist(
            p.as_ptr(),
            &mut al as *mut libc::attrlist as *mut c_void,
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
            0,
        ) != 0
        {
            return 0;
        }
        let used = i64::from_ne_bytes(buf[4..12].try_into().expect("8 bytes"));
        used.max(0) as u64
    }
}
