//! Advisory read ordering and prefetch for metadata on Linux.
use std::{num::NonZeroU64, path::Path};

use rustix::{
    fd::OwnedFd,
    fs::{Advice, Mode, OFlags, fadvise, open},
    ioctl::{self, Updater},
};

fn open_for_hint(path: &Path) -> rustix::io::Result<OwnedFd> {
    open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

// Fixed header and one trailing extent from Linux's <linux/fiemap.h>.
#[repr(C)]
struct FiemapHeader {
    start: u64,
    length: u64,
    flags: u32,
    mapped_extents: u32,
    extent_count: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Default)]
struct FiemapExtent {
    logical: u64,
    physical: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct FirstExtent {
    header: FiemapHeader,
    extent: FiemapExtent,
}

/// Query the location of the first block without reading the file's contents.
pub(super) fn first_block(path: &Path) -> Option<u64> {
    const FIEMAP: ioctl::Opcode = ioctl::opcode::read_write::<FiemapHeader>(b'f', 11);
    const UNKNOWN_OR_PENDING: u32 = 0x2 | 0x4;
    let file = open_for_hint(path).ok()?;
    let mut map = FirstExtent {
        header: FiemapHeader {
            start: 0,
            length: 1,
            flags: 0,
            mapped_extents: 0,
            extent_count: 1,
            reserved: 0,
        },
        extent: FiemapExtent::default(),
    };
    // The kernel receives the fixed header followed by the one writable
    // extent it is permitted to fill, with native C layout and alignment.
    unsafe { ioctl::ioctl(file, Updater::<FIEMAP, _>::new(&mut map)) }.ok()?;
    (map.header.mapped_extents == 1
        && map.extent.logical == 0
        && map.extent.flags & UNKNOWN_OR_PENDING == 0)
        .then_some(map.extent.physical)
}

pub(super) fn prefetch_prefix(path: &Path) {
    if let Ok(file) = open_for_hint(path) {
        let _ = fadvise(file, 0, NonZeroU64::new(128 * 1024), Advice::WillNeed);
    }
}
