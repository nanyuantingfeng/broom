//! Facts about a volume: how big, how full, which disks are plugged in.

use std::ffi::CStr;

use crate::firmlinks;
use crate::sys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    pub uuid: String,
    pub total: u64,
    /// Free bytes as statfs reports them.
    pub free: u64,
    /// Includes purgeable space macOS can reclaim.
    pub important_free: u64,
    /// Blocks used by this volume itself.
    pub data_used: u64,
}

impl VolumeInfo {
    /// Used space in the whole APFS container (all volumes share it).
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    /// System, VM, Preboot and other volumes in the same container.
    pub fn other_volumes(&self) -> u64 {
        self.used().saturating_sub(self.data_used)
    }

    pub fn purgeable(&self) -> u64 {
        self.important_free.saturating_sub(self.free)
    }

    pub fn of(path: &str) -> VolumeInfo {
        let v = volume_attrs(path);
        VolumeInfo {
            uuid: v
                .as_ref()
                .map(|v| uuid_string(&v.uuid))
                .unwrap_or_else(|| "unknown".into()),
            total: v.as_ref().map_or(0, |v| v.total),
            free: v.as_ref().map_or(0, |v| v.free),
            important_free: v.as_ref().map_or(0, |v| v.free),
            data_used: sys::volume_space_used(path),
        }
    }

    /// Free bytes as statfs reports them; used to measure what an action really freed.
    pub fn free_bytes(path: &str) -> u64 {
        sys::free_bytes(path)
    }
}

struct VolAttrs {
    uuid: [u8; 16],
    total: u64,
    free: u64,
}

/// `getattrlist` with volume attributes only: no folder is read, so this never raises a
/// privacy prompt.
fn volume_attrs(path: &str) -> Option<VolAttrs> {
    let p = sys::cs(path)?;
    // SAFETY: the buffer holds exactly the attributes asked for.
    let buf = unsafe {
        let mut al: libc::attrlist = std::mem::zeroed();
        al.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        al.volattr = libc::ATTR_VOL_INFO
            | libc::ATTR_VOL_SIZE
            | libc::ATTR_VOL_SPACEUSED
            | libc::ATTR_VOL_SPACEAVAIL
            | libc::ATTR_VOL_UUID;
        // u32 length + ATTR_VOL_SIZE + SPACEUSED + AVAILABLESIZE + USED + UUID
        let mut buf = [0u8; 4 + 8 * 4 + 16];
        if libc::getattrlist(
            p.as_ptr(),
            &mut al as *mut _ as *mut _,
            buf.as_mut_ptr() as *mut _,
            buf.len(),
            0,
        ) != 0
        {
            return None;
        }
        buf
    };
    let u64at = |o: usize| u64::from_ne_bytes(buf[o..o + 8].try_into().expect("8 bytes"));
    Some(VolAttrs {
        uuid: buf[36..52].try_into().expect("16 bytes"),
        total: u64at(4),
        free: u64at(20),
    })
}

pub fn uuid_string(b: &[u8; 16]) -> String {
    let h = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02X}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        h(0..4),
        h(4..6),
        h(6..8),
        h(8..10),
        h(10..16)
    )
}

/// A mounted disk other than the startup disk: a USB or Thunderbolt drive, an SD card, a
/// writable disk image.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExternalVolume {
    pub name: String,
    /// Mount point, e.g. `/Volumes/Backup`.
    pub path: String,
    pub uuid: String,
    pub total: u64,
    pub free: u64,
}

impl ExternalVolume {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

/// Local, writable, visible volumes under `/Volumes`. Network shares, read-only disk images and
/// hidden volumes (Time Machine) are left out. Only volume attributes are read, never folder
/// contents, so this never raises a privacy prompt.
pub fn external_volumes() -> Vec<ExternalVolume> {
    let mut out = Vec::new();
    let mounts = mounted();
    for m in &mounts {
        let path = &m.0;
        let Some(name) = path.strip_prefix("/Volumes/") else {
            continue;
        };
        if name.is_empty()
            || !m.1.starts_with("/dev/")
            || m.2 as i32 & (libc::MNT_RDONLY | libc::MNT_DONTBROWSE | libc::MNT_ROOTFS) != 0
        {
            continue;
        }
        let Some(a) = volume_attrs(path) else {
            continue;
        };
        out.push(ExternalVolume {
            name: name.to_string(),
            path: path.clone(),
            uuid: uuid_string(&a.uuid),
            total: a.total,
            free: a.free,
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// (mount point, device, flags) of every mounted volume.
fn mounted() -> Vec<(String, String, u32)> {
    // SAFETY: getfsstat with a buffer it sized itself.
    let buf = unsafe {
        let n = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT);
        if n <= 0 {
            return Vec::new();
        }
        let mut v: Vec<libc::statfs> = Vec::with_capacity(n as usize);
        let got = libc::getfsstat(
            v.as_mut_ptr(),
            (n as usize * std::mem::size_of::<libc::statfs>()) as i32,
            libc::MNT_NOWAIT,
        );
        if got <= 0 {
            return Vec::new();
        }
        v.set_len(got as usize);
        v
    };
    buf.into_iter()
        .map(|s| {
            let cstr = |b: &[std::ffi::c_char]| {
                unsafe { CStr::from_ptr(b.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            };
            (cstr(&s.f_mntonname), cstr(&s.f_mntfromname), s.f_flags)
        })
        .collect()
}

/// Where the volume holding `path` is mounted (`/System/Volumes/Data` for the home folder).
pub fn mount_point_of(path: &str) -> Option<String> {
    sys::mount_point(std::path::Path::new(path)).map(|m| firmlinks::user_path(&m))
}

/// Whether `path` is a volume's own root folder.
pub fn is_volume_root(path: &str) -> bool {
    // statfs reports the mount point with the same spelling the kernel uses.
    let raw = sys::mount_point(std::path::Path::new(path));
    raw.is_some_and(|m| {
        let b = m.as_bytes();
        b == path.as_bytes() || firmlinks::user_path(&m) == path || format!("/private{m}") == path
    })
}
