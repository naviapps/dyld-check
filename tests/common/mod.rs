//! Minimal Mach-O images, so that most tests also run on Linux.
#![allow(dead_code)]

use dyld_check::Check;
use std::{fs, path::PathBuf};
use tempfile::TempDir;

pub const ARM64: [u32; 2] = [0x0100_000c, 0];
pub const ARM64E: [u32; 2] = [0x0100_000c, 0x8000_0002];
pub const X86_64: [u32; 2] = [0x0100_0007, 3];
pub const X86_64H: [u32; 2] = [0x0100_0007, 8];
pub const EXECUTE: u32 = 2;
pub const DYLIB: u32 = 6;
pub const PLUGIN: u32 = 8;

const LC_LOAD_DYLIB: u32 = 0xc;
const LC_ID_DYLIB: u32 = 0xd;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_RPATH: u32 = 0x8000_001c;
const LC_UUID: u32 = 0x1b;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
const LC_BUILD_VERSION: u32 = 0x32;
pub const MACOS: u32 = 1;
pub const IOS: u32 = 2;
pub const CATALYST: u32 = 6;

/// One architecture of an image.
#[derive(Clone)]
pub struct Code {
    architecture: [u32; 2],
    kind: u32,
    commands: Vec<Vec<u8>>,
    signature: Option<Vec<u8>>,
}

pub const AD_HOC: u32 = 0x2;
pub const LIBRARY_VALIDATION: u32 = 0x2000;
pub const HARDENED: u32 = 0x1_0000;

/// What macOS reads from a code signature.
fn signature(flags: u32, team: &str, entitlements: &str) -> Vec<u8> {
    let big =
        |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|word| word.to_be_bytes()).collect() };
    let named = if team.is_empty() { 0 } else { 52 };
    let length = 52 + team.len() as u32 + 1;
    let mut directory = big(&[0xfade_0c02, length, 0x2_0400, flags]);
    directory.extend(big(&[0, 0, 0, 0, 0, 0, 0, 0, named]));
    directory.extend(team.as_bytes());
    directory.push(0);
    let list = format!("<plist version=\"1.0\"><dict>{entitlements}</dict></plist>");
    let second = 28 + length;
    let end = second + 8 + list.len() as u32;
    let mut bytes = big(&[0xfade_0cc0, end, 2, 0, 28, 5, second]);
    bytes.extend(directory);
    bytes.extend(big(&[0xfade_7171, 8 + list.len() as u32]));
    bytes.extend(list.as_bytes());
    bytes
}

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn named(command: u32, name: &str, fields: &[u32]) -> Vec<u8> {
    let start = 12 + fields.len() * 4;
    let size = (start + name.len() + 1).next_multiple_of(8);
    let mut bytes = words(&[command, size as u32, start as u32]);
    bytes.extend(words(fields));
    bytes.extend(name.as_bytes());
    bytes.resize(size, 0);
    bytes
}

pub fn code(architecture: [u32; 2], kind: u32) -> Code {
    Code {
        architecture,
        kind,
        commands: vec![words(&[LC_UUID, 24, 1, 2, 3, 4])],
        signature: Some(signature(AD_HOC, "", "")),
    }
}

impl Code {
    pub fn loads(mut self, library: &str) -> Self {
        self.commands.push(named(LC_LOAD_DYLIB, library, &[0; 3]));
        self
    }

    pub fn loads_weakly(mut self, library: &str) -> Self {
        self.commands
            .push(named(LC_LOAD_WEAK_DYLIB, library, &[0; 3]));
        self
    }

    /// The load command that newer linkers write, with the flag for weak linking.
    pub fn uses_weakly(mut self, library: &str) -> Self {
        let fields = [0x1a74_1800, 0, 0, 1];
        self.commands.push(named(LC_LOAD_DYLIB, library, &fields));
        self
    }

    pub fn run_path(mut self, path: &str) -> Self {
        self.commands.push(named(LC_RPATH, path, &[]));
        self
    }

    /// The install name of a library.
    pub fn install_name(mut self, name: &str) -> Self {
        self.commands.push(named(LC_ID_DYLIB, name, &[0; 3]));
        self
    }

    /// The code signature. Without a team, `AD_HOC` tells it from one by Apple.
    pub fn signed(mut self, flags: u32, team: &str) -> Self {
        self.signature = Some(signature(flags, team, ""));
        self
    }

    pub fn entitled(mut self, flags: u32, team: &str, entitlement: &str) -> Self {
        self.signature = Some(signature(flags, team, entitlement));
        self
    }

    pub fn unsigned(mut self) -> Self {
        self.signature = None;
        self
    }

    pub fn without_uuid(mut self) -> Self {
        self.commands.retain(|command| command[0] != LC_UUID as u8);
        self
    }

    /// The oldest supported version, with an SDK of macOS 14.
    pub fn built_for(self, platform: u32, major: u32, minor: u32) -> Self {
        self.built_with(platform, major << 16 | minor << 8, 14)
    }

    pub fn sdk(self, major: u32) -> Self {
        self.built_with(MACOS, 11 << 16, major)
    }

    pub fn catalyst_sdk(self, major: u32) -> Self {
        self.built_with(CATALYST, 14 << 16, major)
    }

    /// An iOS image from before `LC_BUILD_VERSION`.
    pub fn built_for_old_ios(mut self) -> Self {
        let version = [LC_VERSION_MIN_IPHONEOS, 16, 9 << 16, 9 << 16];
        self.commands.push(words(&version));
        self
    }

    fn built_with(mut self, platform: u32, version: u32, sdk: u32) -> Self {
        let build = [LC_BUILD_VERSION, 24, platform, version, sdk << 16, 0];
        self.commands.push(words(&build));
        self
    }

    pub fn thin(&self) -> Vec<u8> {
        let [cpu, subtype] = self.architecture;
        let mut commands = self.commands.concat();
        let mut count = self.commands.len() as u32;
        if let Some(signature) = &self.signature {
            let offset = 32 + commands.len() as u32 + 16;
            let size = signature.len() as u32;
            commands.extend(words(&[LC_CODE_SIGNATURE, 16, offset, size]));
            count += 1;
        }
        let counts = [count, commands.len() as u32];
        let mut bytes = words(&[0xfeed_facf, cpu, subtype, self.kind]);
        bytes.extend(words(&counts));
        bytes.extend(words(&[0, 0]));
        bytes.extend(commands);
        bytes.extend(self.signature.iter().flatten());
        bytes
    }
}

pub fn universal(slices: &[Code]) -> Vec<u8> {
    let mut header = vec![0xcafe_babe, slices.len() as u32];
    let mut data = Vec::new();
    for slice in slices {
        let bytes = slice.thin();
        let [cpu, subtype] = slice.architecture;
        let offset = 4096 + data.len() as u32;
        header.extend([cpu, subtype, offset, bytes.len() as u32, 12]);
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(4096), 0);
    }
    let mut image: Vec<_> = header
        .iter()
        .flat_map(|word: &u32| word.to_be_bytes())
        .collect();
    image.resize(4096, 0);
    image.extend(data);
    image
}

/// A temporary directory that holds an app, or anything else.
pub struct Files {
    root: TempDir,
}

/// Declares the macOS versions in an `Info.plist`.
pub fn minimum(version: &str) -> String {
    format!("<key>LSMinimumSystemVersion</key><string>{version}</string>")
}

impl Files {
    pub fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    pub fn write(&self, path: &str, bytes: impl AsRef<[u8]>) -> &Self {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        self
    }

    pub fn image(&self, path: &str, code: Code) -> &Self {
        self.write(path, code.thin())
    }

    /// Write the `Info.plist` of a bundle.
    pub fn info(&self, bundle: &str, content: &str) -> &Self {
        self.write(
            &format!("{bundle}/Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <plist version=\"1.0\"><dict>{content}</dict></plist>"
            ),
        )
    }

    pub fn check(&self, path: &str) -> Check {
        Check::new(self.path(path))
    }

    /// The problems in a file or directory, as text.
    pub fn problems(&self, path: &str) -> Vec<String> {
        let report = self.check(path).run().unwrap();
        report.problems().iter().map(ToString::to_string).collect()
    }
}
