//! Read who signed an image and what its process demands, without verifying the signature.

use std::{ffi::CStr, io::Cursor};

/// What macOS reads from the code signature of an image.
#[derive(Debug, Default)]
pub(crate) struct Signature {
    pub(crate) team: Option<String>,
    /// Whether the signature names nobody. Apple signs its own libraries without a team, but not
    /// ad hoc.
    pub(crate) ad_hoc: bool,
    /// Whether an executable uses the hardened runtime.
    pub(crate) hardened: bool,
    /// Whether the process of an executable refuses the libraries of other teams.
    pub(crate) validates_libraries: bool,
}

impl Signature {
    /// Read `LC_CODE_SIGNATURE`. Damaged content sets no limits, as only `codesign` can tell whether
    /// a signature is valid.
    pub(crate) fn read(data: &[u8]) -> Self {
        Self::parse(data).unwrap_or_default()
    }

    fn parse(data: &[u8]) -> Option<Self> {
        const CODE_DIRECTORY: u32 = 0;
        const ENTITLEMENTS: u32 = 5;
        const AD_HOC: u32 = 0x2;
        const LIBRARY_VALIDATION: u32 = 0x2000;
        const RUNTIME: u32 = 0x1_0000;
        const FIRST_VERSION_WITH_TEAM: u32 = 0x2_0200;

        let directory = blob(data, CODE_DIRECTORY)?;
        let flags = word(directory, 12)?;
        let team = match word(directory, 8)? >= FIRST_VERSION_WITH_TEAM {
            true => word(directory, 48)? as usize,
            false => 0,
        };
        let team = match team {
            0 => None,
            team => Some(CStr::from_bytes_until_nul(directory.get(team..)?).ok()?),
        };
        let hardened = flags & RUNTIME != 0;
        let exempt = || blob(data, ENTITLEMENTS).is_some_and(disables_library_validation);
        Some(Self {
            team: team.map(|name| name.to_string_lossy().into_owned()),
            ad_hoc: flags & AD_HOC != 0,
            hardened,
            validates_libraries: flags & LIBRARY_VALIDATION != 0 || hardened && !exempt(),
        })
    }
}

fn disables_library_validation(entitlements: &[u8]) -> bool {
    let read = || {
        let list = Cursor::new(entitlements.get(8..)?);
        let list = plist::Value::from_reader(list).ok()?.into_dictionary()?;
        list.get("com.apple.security.cs.disable-library-validation")?
            .as_boolean()
    };
    read() == Some(true)
}

/// Find a part of the signature. Each starts with a magic number and its length.
fn blob(data: &[u8], kind: u32) -> Option<&[u8]> {
    let count = word(data, 8)? as usize;
    let index = data.get(12..)?.as_chunks::<8>().0.iter().take(count);
    let mut offsets = index.filter(|entry| word(*entry, 0) == Some(kind));
    let blob = data.get(word(offsets.next()?, 4)? as usize..)?;
    blob.get(..word(blob, 4)? as usize)
}

/// Signatures are big-endian on every Mac.
fn word(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..)?.first_chunk()?;
    Some(u32::from_be_bytes(*bytes))
}
