//! Read what dyld uses from a Mach-O file, without loading it.

use crate::{
    objc::{Memory, Pointers},
    signature::Signature,
};
use object::{
    LittleEndian,
    macho::{
        CPU_SUBTYPE_ARM64E, CPU_SUBTYPE_X86_64_H, CPU_TYPE_ARM64, CPU_TYPE_X86_64, CpuType,
        DYLIB_USE_REEXPORT, DYLIB_USE_WEAK_LINK, DylibCommand, FAT_MAGIC, FAT_MAGIC_64, FatArch32,
        FatArch64, LC_BUILD_VERSION, LC_CODE_SIGNATURE, LC_ID_DYLIB, LC_LAZY_LOAD_DYLIB,
        LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB, LC_RPATH, LC_UUID, LC_VERSION_MIN_IPHONEOS,
        LC_VERSION_MIN_MACOSX, LC_VERSION_MIN_TVOS, LC_VERSION_MIN_WATCHOS, LinkeditDataCommand,
        MH_BUNDLE, MH_CIGAM, MH_CIGAM_64, MH_DYLIB, MH_EXECUTE, MH_MAGIC, MH_MAGIC_64,
        MachHeader64, PLATFORM_MACCATALYST, PLATFORM_MACOS, RpathCommand, VersionMinCommand,
    },
    read::{
        ReadCache, ReadCacheRange, ReadRef,
        macho::{FatArch, MachHeader, MachOFatFile, Section, Segment},
    },
};
use std::{
    collections::HashSet,
    error::Error,
    fmt,
    fs::File,
    io::{Read, Seek},
    path::Path,
    str::FromStr,
};

pub(crate) type Result<T> = std::result::Result<T, Box<dyn Error>>;
/// One architecture of a file.
pub(crate) type Bytes<'a> = ReadCacheRange<'a, File>;
pub(crate) const LE: LittleEndian = LittleEndian;

/// A processor architecture that macOS runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Architecture {
    /// Apple silicon.
    Arm64,
    /// Apple silicon with pointer authentication.
    Arm64e,
    /// Intel, 64-bit.
    X86_64,
    /// Intel, 64-bit, Haswell or later.
    X86_64h,
}

impl Architecture {
    /// Returns `None` for any other processor, including the GPUs that Metal libraries are for.
    fn new(cpu: CpuType, subtype: u32) -> Option<Self> {
        Some(match cpu {
            CPU_TYPE_ARM64 if subtype == CPU_SUBTYPE_ARM64E.0 => Self::Arm64e,
            CPU_TYPE_ARM64 => Self::Arm64,
            CPU_TYPE_X86_64 if subtype == CPU_SUBTYPE_X86_64_H.0 => Self::X86_64h,
            CPU_TYPE_X86_64 => Self::X86_64,
            _ => return None,
        })
    }

    pub(crate) fn is_arm(self) -> bool {
        matches!(self, Self::Arm64 | Self::Arm64e)
    }
}

impl fmt::Display for Architecture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Arm64 => "arm64",
            Self::Arm64e => "arm64e",
            Self::X86_64 => "x86_64",
            Self::X86_64h => "x86_64h",
        })
    }
}

/// The error for an architecture name other than `arm64`, `arm64e`, `x86_64` or `x86_64h`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnknownArchitecture;

impl fmt::Display for UnknownArchitecture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected arm64, arm64e, x86_64 or x86_64h")
    }
}

impl Error for UnknownArchitecture {}

impl FromStr for Architecture {
    type Err = UnknownArchitecture;

    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        match name {
            "arm64" => Ok(Self::Arm64),
            "arm64e" => Ok(Self::Arm64e),
            "x86_64" => Ok(Self::X86_64),
            "x86_64h" => Ok(Self::X86_64h),
            _ => Err(UnknownArchitecture),
        }
    }
}

/// A macOS version, as major, minor and patch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version(pub(crate) [u32; 3]);

impl Version {
    fn from_packed(value: u32) -> Self {
        Self([value >> 16, value >> 8 & 0xff, value & 0xff])
    }

    /// The macOS version from the same year as an iOS version.
    fn from_ios(value: u32) -> Self {
        let Self([major, ..]) = Self::from_packed(value);
        // Both have the same number since version 26.
        let major = if major < 26 {
            major.saturating_sub(3)
        } else {
            major
        };
        Self([major, 0, 0])
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut version = [0; 3];
        for (index, part) in text.split('.').enumerate() {
            *version.get_mut(index)? = part.parse().ok()?;
        }
        Some(Self(version))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}")?;
        if patch != 0 {
            write!(f, ".{patch}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Executable,
    Library,
    Plugin,
}

#[derive(Debug)]
pub(crate) struct Dependency {
    pub(crate) library: String,
    /// Whether dyld goes on without the library.
    pub(crate) weak: bool,
}

/// What dyld reads from one architecture of an image.
#[derive(Debug)]
pub(crate) struct Slice {
    pub(crate) architecture: Architecture,
    pub(crate) kind: Kind,
    /// The name of a library, by which dyld finds it again after loading it.
    pub(crate) install_name: Option<String>,
    pub(crate) dependencies: Vec<Dependency>,
    pub(crate) run_paths: Vec<String>,
    /// Whether this is code for Mac Catalyst only.
    pub(crate) catalyst: bool,
    pub(crate) minimum_macos: Option<Version>,
    /// The version of the SDK, which selects the rules that dyld enforces.
    pub(crate) sdk: Version,
    pub(crate) signature: Option<Signature>,
    pub(crate) classes: Vec<String>,
}

impl Slice {
    /// Why dyld refuses to load a well-formed image.
    pub(crate) fn rejection(&self, has_uuid: bool) -> Option<String> {
        let recent = self.sdk >= Version([26, 0, 0]);
        if recent && let Some(path) = duplicate(&self.run_paths) {
            return Some(format!("dyld rejects the duplicate LC_RPATH {path}"));
        }
        let libraries = self.dependencies.iter().map(|other| &other.library);
        if recent && let Some(library) = duplicate(libraries) {
            return Some(format!("dyld rejects the duplicate dependency {library}"));
        }
        let needs_uuid = recent || self.kind != Kind::Executable && self.sdk >= Version([12, 0, 0]);
        if needs_uuid && !has_uuid {
            return Some("dyld rejects the image without LC_UUID".into());
        }
        (self.architecture.is_arm() && self.signature.is_none())
            .then(|| "macOS rejects arm64 code without a signature".into())
    }
}

/// Read every slice that a Mac can load. Returns an empty list for any other file, such as a
/// resource, an object file or debug symbols.
pub(crate) fn read(path: &Path) -> Result<Vec<Slice>> {
    let mut file = File::open(path)?;
    let mut start = Vec::new();
    file.by_ref().take(8).read_to_end(&mut start)?;
    file.rewind()?;
    let Some((magic, rest)) = start.split_first_chunk() else {
        return Ok(Vec::new());
    };
    let magic = u32::from_be_bytes(*magic);
    let data = ReadCache::new(file);
    let slices = match magic {
        MH_MAGIC_64 | MH_CIGAM_64 | MH_MAGIC | MH_CIGAM => {
            let length = data.len().map_err(|()| "cannot read the file length")?;
            vec![(None, data.range(0, length))]
        }
        // Java class files share this magic. Where they hold a version of at least 45, a
        // universal image holds a small number of slices.
        FAT_MAGIC if rest.first_chunk().map(|n| u32::from_be_bytes(*n)) >= Some(45) => Vec::new(),
        FAT_MAGIC => fat_slices::<FatArch32>(&data)?,
        FAT_MAGIC_64 => fat_slices::<FatArch64>(&data)?,
        _ => Vec::new(),
    };
    let mut found = Vec::new();
    for (declared, bytes) in slices {
        found.extend(read_slice(bytes, declared).map_err(|error| match declared {
            Some(architecture) => format!("{architecture}: {error}"),
            None => error.to_string(),
        })?);
    }
    Ok(found)
}

fn fat_slices<Fat: FatArch>(
    data: &ReadCache<File>,
) -> Result<Vec<(Option<Architecture>, Bytes<'_>)>> {
    let length = data.len().map_err(|()| "cannot read the file length")?;
    MachOFatFile::<Fat>::parse(data)?
        .arches()
        .iter()
        .filter_map(|slice| {
            let architecture = Architecture::new(slice.cputype(), slice.cpusubtype().id().0)?;
            let (offset, size) = slice.file_range();
            let inside = offset.checked_add(size).is_some_and(|end| end <= length);
            Some(if inside {
                Ok((Some(architecture), data.range(offset, size)))
            } else {
                Err(format!("{architecture}: the file is truncated").into())
            })
        })
        .collect()
}

fn read_slice(bytes: Bytes<'_>, declared: Option<Architecture>) -> Result<Option<Slice>> {
    let magic = bytes
        .read_bytes_at(0, 4)
        .ok()
        .and_then(|bytes| bytes.first_chunk())
        .map(|bytes| u32::from_be_bytes(*bytes));
    match magic {
        Some(MH_CIGAM_64) => {}
        // 32-bit and big-endian code cannot run on a supported macOS.
        Some(MH_MAGIC | MH_CIGAM | MH_MAGIC_64) => return Ok(None),
        _ if bytes.read_bytes_at(0, 8) == Ok(b"!<arch>\n") => return Ok(None),
        _ => return Err("not a Mach-O image".into()),
    }
    let header = MachHeader64::<LittleEndian>::parse(bytes, 0)?;
    let kind = match header.filetype(LE) {
        MH_EXECUTE => Kind::Executable,
        MH_DYLIB => Kind::Library,
        MH_BUNDLE => Kind::Plugin,
        _ => return Ok(None),
    };
    let subtype = header.cpusubtype(LE).id().0;
    let Some(architecture) = Architecture::new(header.cputype(LE), subtype) else {
        return Ok(None);
    };
    if declared.is_some_and(|declared| declared != architecture) {
        return Err(format!("contains {architecture} code").into());
    }
    let mut slice = Slice {
        architecture,
        kind,
        install_name: None,
        dependencies: Vec::new(),
        run_paths: Vec::new(),
        catalyst: false,
        minimum_macos: None,
        sdk: Version::default(),
        signature: None,
        classes: Vec::new(),
    };
    let length = bytes.len().map_err(|()| "cannot read the file length")?;
    let mut has_uuid = false;
    let mut memory = Memory::default();
    let mut class_lists = Vec::new();
    // Without chained fixups, arm64e code still has its own pointer format.
    let mut pointers = Some(match architecture {
        Architecture::Arm64e => Pointers::Authenticated { offsets: false },
        _ => Pointers::Plain,
    });
    let mut commands = header.load_commands(LE, bytes, 0)?;
    while let Some(command) = commands.next()? {
        match command.cmd() {
            // dyld does not load these at launch.
            LC_LAZY_LOAD_DYLIB => {}
            LC_ID_DYLIB => {
                let name = command.data::<DylibCommand<LittleEndian>>()?.dylib.name;
                slice.install_name = Some(text(command.string(LE, name)?));
            }
            LC_RPATH => {
                let path = command.data::<RpathCommand<LittleEndian>>()?.path;
                slice.run_paths.push(text(command.string(LE, path)?));
            }
            LC_UUID => has_uuid = true,
            LC_BUILD_VERSION => {
                if let Some((build, _)) = command.build_version(LE)? {
                    match build.platform.get(LE) {
                        PLATFORM_MACOS => {
                            slice.minimum_macos = Some(Version::from_packed(build.minos.get(LE).0));
                            slice.sdk = Version::from_packed(build.sdk.get(LE).0);
                            slice.catalyst = false;
                        }
                        // Code for both platforms follows the rules of macOS.
                        PLATFORM_MACCATALYST if slice.minimum_macos.is_none() => {
                            slice.sdk = Version::from_ios(build.sdk.get(LE).0);
                            slice.catalyst = true;
                        }
                        PLATFORM_MACCATALYST => {}
                        _ => return Ok(None),
                    }
                }
            }
            LC_VERSION_MIN_MACOSX => {
                let command = command.data::<VersionMinCommand<LittleEndian>>()?;
                slice.minimum_macos = Some(Version::from_packed(command.version.get(LE).0));
                slice.sdk = Version::from_packed(command.sdk.get(LE).0);
            }
            LC_VERSION_MIN_IPHONEOS | LC_VERSION_MIN_TVOS | LC_VERSION_MIN_WATCHOS => {
                return Ok(None);
            }
            LC_CODE_SIGNATURE => {
                let command = command.data::<LinkeditDataCommand<LittleEndian>>()?;
                let (offset, size) = (command.dataoff.get(LE), command.datasize.get(LE));
                let data = bytes
                    .read_bytes_at(offset.into(), size.into())
                    .map_err(|()| "the file is truncated")?;
                slice.signature = Some(Signature::read(data));
            }
            kind => {
                if let Some(dylib) = command.dylib()? {
                    let library = text(command.string(LE, dylib.dylib.name)?);
                    if library.is_empty() {
                        return Err("a load command names no library".into());
                    }
                    let uses = command.dylib_use_flags(LE, dylib)?;
                    let uses = |flag| uses.is_some_and(|flags| flags.contains(flag));
                    // dyld needs what it exports again, even if the link is weak.
                    let weak = (kind == LC_LOAD_WEAK_DYLIB || uses(DYLIB_USE_WEAK_LINK))
                        && !(kind == LC_REEXPORT_DYLIB || uses(DYLIB_USE_REEXPORT));
                    slice.dependencies.push(Dependency { library, weak });
                } else if let Some((segment, data)) = command.segment_64()? {
                    let (offset, size) = segment.file_range(LE);
                    if offset.checked_add(size).is_none_or(|end| end > length) {
                        return Err("the file is truncated".into());
                    }
                    memory.map(segment);
                    for section in segment.sections(LE, data)? {
                        if section.name() == b"__objc_classlist" {
                            class_lists.push((section.addr.get(LE), section.size.get(LE)));
                        }
                    }
                } else if let Some(fixups) = command.dyld_chained_fixups()? {
                    pointers = Pointers::chained(bytes, fixups.dataoff.get(LE).into());
                }
            }
        }
    }
    if let Some(reason) = slice.rejection(has_uuid) {
        return Err(reason.into());
    }
    if let Some(pointers) = pointers {
        for list in class_lists {
            let names = memory.class_names(bytes, pointers, list);
            slice.classes.extend(names);
        }
    }
    Ok(Some(slice))
}

fn duplicate<'a>(values: impl IntoIterator<Item = &'a String>) -> Option<&'a String> {
    let mut seen = HashSet::new();
    values.into_iter().find(|value| !seen.insert(*value))
}

pub(crate) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
