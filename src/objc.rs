//! Read the names of the Objective-C classes that an image defines, without loading it.

use crate::image::{Bytes, LE, text};
use object::{
    LittleEndian, U32, U64,
    macho::{DyldChainedFixupsHeader, DyldChainedStartsInSegment, SegmentCommand64},
    read::{ReadRef, macho::Segment},
};

/// How the file stores a pointer that dyld adjusts at launch.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Pointers {
    Plain,
    /// `DYLD_CHAINED_PTR_64`, with addresses or with offsets from the image base.
    Chained {
        offsets: bool,
    },
    /// `DYLD_CHAINED_PTR_ARM64E` and its variants for apps.
    Authenticated {
        offsets: bool,
    },
}

impl Pointers {
    /// Read the format from `LC_DYLD_CHAINED_FIXUPS`. All segments of an image share it.
    /// Returns `None` for a format that is not used in apps.
    pub(crate) fn chained(image: Bytes<'_>, data: u64) -> Option<Self> {
        let header = image.read_at::<DyldChainedFixupsHeader<LittleEndian>>(data);
        let starts = data + u64::from(header.ok()?.starts_offset.get(LE));
        let mut offset = starts;
        let count = image.read::<U32<LittleEndian>>(&mut offset).ok()?;
        for _ in 0..count.get(LE) {
            let segment = image.read::<U32<LittleEndian>>(&mut offset).ok()?;
            if segment.get(LE) != 0 {
                let segment = starts + u64::from(segment.get(LE));
                let segment = image.read_at::<DyldChainedStartsInSegment<LittleEndian>>(segment);
                return match segment.ok()?.pointer_format.get(LE).0 {
                    1 => Some(Self::Authenticated { offsets: false }),
                    2 => Some(Self::Chained { offsets: false }),
                    6 => Some(Self::Chained { offsets: true }),
                    9 | 12 => Some(Self::Authenticated { offsets: true }),
                    _ => None,
                };
            }
        }
        Some(Self::Plain)
    }

    /// Decode a pointer within the image. Returns `None` for a pointer into another image.
    fn target(self, value: u64, base: u64) -> Option<u64> {
        let (target, offsets) = match self {
            Self::Plain => (value, false),
            Self::Chained { .. } if value >> 63 == 1 => return None,
            Self::Authenticated { .. } if value >> 62 & 1 == 1 => return None,
            Self::Chained { offsets } => (value & 0xf_ffff_ffff, offsets),
            Self::Authenticated { .. } if value >> 63 == 1 => (value & 0xffff_ffff, true),
            Self::Authenticated { offsets } => (value & 0x7ff_ffff_ffff, offsets),
        };
        Some(if offsets {
            base.wrapping_add(target)
        } else {
            target
        })
    }
}

/// The image as it is laid out in memory.
#[derive(Default)]
pub(crate) struct Memory {
    base: u64,
    segments: Vec<Mapping>,
}

struct Mapping {
    address: u64,
    size: u64,
    offset: u64,
}

impl Memory {
    pub(crate) fn map(&mut self, segment: &SegmentCommand64<LittleEndian>) {
        let mapping = Mapping {
            address: segment.vmaddr.get(LE),
            size: segment.filesize.get(LE),
            offset: segment.fileoff.get(LE),
        };
        if segment.name() == b"__TEXT" {
            self.base = mapping.address;
        }
        self.segments.push(mapping);
    }

    /// The range in the file from an address to the end of its segment.
    fn range(&self, address: u64) -> Option<std::ops::Range<u64>> {
        self.segments.iter().find_map(|segment| {
            let inner = address.checked_sub(segment.address)?;
            (inner < segment.size).then(|| segment.offset + inner..segment.offset + segment.size)
        })
    }

    /// Read the names from a `__objc_classlist` section. Skips a class of another image, and one
    /// that cannot be read, as dyld does not read them either.
    pub(crate) fn class_names(
        &self,
        image: Bytes<'_>,
        pointers: Pointers,
        (address, size): (u64, u64),
    ) -> impl Iterator<Item = String> {
        let pointer = move |address: u64| {
            let value = image.read_at::<U64<LittleEndian>>(self.range(address)?.start);
            pointers.target(value.ok()?.get(LE), self.base)
        };
        // Damaged files can declare any size.
        let classes = self
            .range(address)
            .map_or(0, |range| range.end - range.start);
        (0..size.min(classes) / 8).filter_map(move |index| {
            // `class_t`, then its read-only data, then the name. The low bits of the data pointer
            // mark Swift classes.
            let class = pointer(address.checked_add(index * 8)?)?;
            let data = pointer(class.checked_add(32)?)? & 0x7fff_ffff_fff8;
            let name = self.range(pointer(data + 24)?)?;
            image.read_bytes_at_until(name, 0).ok().map(text)
        })
    }
}
