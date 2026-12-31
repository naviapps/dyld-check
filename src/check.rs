use crate::{
    Architecture, Image, Problem, ProblemKind, Report,
    files::Files,
    image::{Kind, Version},
    process::Process,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs, io,
    path::{Path, PathBuf},
};

/// The first macOS for Apple silicon. Tools raise older targets of arm64 code to it.
const FIRST_ARM64_MACOS: Version = Version([11, 0, 0]);

/// A check of an app, another bundle, a directory or a single file.
///
/// ```no_run
/// use dyld_check::{Architecture, Check};
///
/// let report = Check::new("MyApp.app")
///     .require_architectures([Architecture::Arm64, Architecture::X86_64])
///     .run()?;
/// for problem in report.problems() {
///     println!("{problem}");
/// }
/// # Ok::<(), dyld_check::Error>(())
/// ```
#[derive(Clone, Debug)]
#[must_use = "a check does nothing until it runs"]
pub struct Check {
    path: PathBuf,
    architectures: BTreeSet<Architecture>,
}

impl Check {
    /// Select what you ship: an `.app` or another bundle, a directory with everything that you
    /// install, or a single executable or library.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            architectures: BTreeSet::new(),
        }
    }

    /// Require these architectures in every executable. Libraries always need the architectures of
    /// the executables that load them.
    pub fn require_architectures(
        mut self,
        architectures: impl IntoIterator<Item = Architecture>,
    ) -> Self {
        self.architectures.extend(architectures);
        self
    }

    /// Read the files and report their problems. Nothing is run or changed.
    ///
    /// # Errors
    ///
    /// An error means that the check is not complete, for example because a file or an `Info.plist`
    /// could not be read or because there is no executable or library for macOS.
    pub fn run(&self) -> Result<Report, Error> {
        let files = Files::read(&self.path)?;
        require_main_executable(&files, &self.path)?;
        let mut findings = Findings::new(&files);
        findings.launch(&self.architectures)?;
        findings.open_later();
        Ok(findings.report())
    }
}

/// Why a check could not be completed.
#[derive(Debug)]
pub struct Error {
    path: PathBuf,
    reason: Reason,
}

#[derive(Debug)]
enum Reason {
    Io(io::Error),
    Content(String),
}

impl Error {
    pub(crate) fn io(path: &Path, error: io::Error) -> Self {
        Self {
            path: path.into(),
            reason: Reason::Io(error),
        }
    }

    pub(crate) fn content(path: &Path, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: Reason::Content(reason.into()),
        }
    }

    /// The file or directory that stopped the check.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.path.display())?;
        match &self.reason {
            Reason::Io(error) => error.fmt(f),
            Reason::Content(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.reason {
            Reason::Io(error) => Some(error),
            Reason::Content(_) => None,
        }
    }
}

/// Read the `Info.plist` of a bundle, if the directory is one.
fn read_info(bundle: &Path) -> Result<Option<(PathBuf, plist::Dictionary)>, Error> {
    let path = bundle.join("Contents/Info.plist");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(Error::io(&path, error)),
    };
    let info = plist::Value::from_reader(io::Cursor::new(bytes))
        .map_err(|error| Error::content(&path, error.to_string()))?
        .into_dictionary()
        .ok_or_else(|| Error::content(&path, "expected a dictionary"))?;
    Ok(Some((path, info)))
}

/// Without its main executable, an app has nothing that this check could follow.
fn require_main_executable(files: &Files, bundle: &Path) -> Result<(), Error> {
    let name = read_info(bundle)?.and_then(|(_, mut info)| {
        info.remove("CFBundleExecutable")
            .and_then(plist::Value::into_string)
    });
    let Some(name) = name else { return Ok(()) };
    let path = bundle.join("Contents/MacOS").join(name);
    let real = path
        .canonicalize()
        .map_err(|error| Error::io(&path, error))?;
    if files.images.contains_key(&real) || files.invalid.contains_key(&real) {
        Ok(())
    } else {
        Err(Error::content(&path, "expected a macOS executable"))
    }
}

/// The oldest macOS that a bundle declares.
fn declared_minimum(bundle: &Path, architecture: Architecture) -> Result<Option<Version>, Error> {
    let Some((path, info)) = read_info(bundle)? else {
        return Ok(None);
    };
    let arm = architecture.is_arm();
    let value = info
        .get("LSMinimumSystemVersionByArchitecture")
        .and_then(plist::Value::as_dictionary)
        .and_then(|versions| versions.get(if arm { "arm64" } else { "x86_64" }))
        .or_else(|| info.get("LSMinimumSystemVersion"));
    let Some(value) = value else { return Ok(None) };
    let version = value
        .as_string()
        .and_then(Version::parse)
        .ok_or_else(|| Error::content(&path, "expected a macOS version such as 14.0"))?;
    Ok(Some(if arm {
        version.max(FIRST_ARM64_MACOS)
    } else {
        version
    }))
}

struct Findings<'a> {
    files: &'a Files,
    executables: Vec<(&'a Path, Architecture)>,
    /// The images that load at launch.
    at_launch: BTreeSet<&'a Path>,
    problems: BTreeMap<(PathBuf, ProblemKind), BTreeSet<Architecture>>,
    /// The Objective-C classes that several images define.
    duplicates: BTreeMap<Vec<&'a Path>, (BTreeSet<&'a str>, BTreeSet<Architecture>)>,
}

impl<'a> Findings<'a> {
    fn new(files: &'a Files) -> Self {
        let invalid = files.invalid.iter().map(|(path, reason)| {
            let reason = reason.clone();
            let kind = ProblemKind::InvalidImage { reason };
            ((path.clone(), kind), BTreeSet::new())
        });
        let executables = files.images.iter().flat_map(|(path, slices)| {
            slices
                .iter()
                .filter(|slice| slice.kind == Kind::Executable)
                .map(|slice| (path.as_path(), slice.architecture))
        });
        Self {
            files,
            executables: executables.collect(),
            at_launch: BTreeSet::new(),
            problems: invalid.collect(),
            duplicates: BTreeMap::new(),
        }
    }

    fn add(&mut self, image: &Path, architecture: Architecture, kind: ProblemKind) {
        self.problems
            .entry((image.into(), kind))
            .or_default()
            .insert(architecture);
    }

    /// Follow what each executable loads at launch.
    fn launch(&mut self, required: &BTreeSet<Architecture>) -> Result<(), Error> {
        for (executable, architecture) in self.executables.clone() {
            for &required in required {
                let mut slices = self.files.images[executable].iter();
                if !slices.any(|slice| slice.architecture == required) {
                    self.add(executable, required, ProblemKind::MissingArchitecture);
                }
            }
            let process = Process::launch(self.files, executable, architecture);
            for (image, kind) in process.loaded.iter().flat_map(|loaded| &loaded.problems) {
                self.add(image, architecture, kind.clone());
            }
            let loaded = process.loaded.iter().map(|loaded| loaded.path);
            let loaded: BTreeSet<_> = loaded.collect();
            self.find_duplicates(&loaded, architecture);
            self.compare_versions(executable, &loaded, architecture)?;
            self.at_launch.extend(loaded);
        }
        Ok(())
    }

    /// The Objective-C runtime picks one of several classes with the same name.
    fn find_duplicates(&mut self, loaded: &BTreeSet<&'a Path>, architecture: Architecture) {
        let mut owners: BTreeMap<&str, BTreeSet<&Path>> = BTreeMap::new();
        for path in loaded {
            let slice = self.files.slice(path, architecture);
            for class in slice.into_iter().flat_map(|slice| &slice.classes) {
                owners.entry(class).or_default().insert(path);
            }
        }
        for (class, owners) in owners {
            if owners.len() > 1 {
                let owners = owners.into_iter().collect();
                let (classes, architectures) = self.duplicates.entry(owners).or_default();
                classes.insert(class);
                architectures.insert(architecture);
            }
        }
    }

    /// Compare what loads at launch with the oldest macOS that can launch it.
    fn compare_versions(
        &mut self,
        executable: &Path,
        loaded: &BTreeSet<&'a Path>,
        architecture: Architecture,
    ) -> Result<(), Error> {
        let files = self.files;
        let built_for = |image: &Path| {
            files
                .slice(image, architecture)
                .and_then(|slice| slice.minimum_macos)
        };
        // A nested app needs the versions of the bundles around it, too.
        let mut declared = None;
        for directory in files.directories(executable) {
            declared = declared.max(declared_minimum(directory, architecture)?);
        }
        let Some(declared) = declared.or_else(|| built_for(executable)) else {
            return Ok(());
        };
        for image in loaded {
            if let Some(version) = built_for(image).filter(|version| *version > declared) {
                let kind = ProblemKind::NewerMacos {
                    built_for: version.to_string(),
                    oldest_supported: declared.to_string(),
                };
                self.add(image, architecture, kind);
            }
        }
        Ok(())
    }

    /// Check plug-ins and libraries that no executable links. Any process here can open them,
    /// directly or through another plug-in, so one way that works is enough.
    fn open_later(&mut self) {
        let files = self.files;
        let later: Vec<_> = files
            .images
            .iter()
            .filter(|(path, _)| !self.at_launch.contains(path.as_path()))
            .collect();
        let mut best = Best::new();
        for (executable, architecture) in self.executables.clone() {
            let mut process = None;
            for (image, _) in &later {
                let Some(slice) = files.slice(image, architecture) else {
                    continue;
                };
                let known = best.get(&(image.as_path(), slice.architecture));
                if known.is_none_or(|problems| !problems.is_empty()) {
                    let process = process
                        .get_or_insert_with(|| Process::launch(files, executable, architecture));
                    try_open(process.clone(), image, &mut best);
                }
            }
        }
        for (image, slices) in later {
            for slice in slices {
                if !best.contains_key(&(image.as_path(), slice.architecture)) {
                    let process = Process::unknown(files, slice.architecture);
                    try_open(process, image, &mut best);
                }
            }
        }
        for ((image, architecture), problems) in best {
            if !self.at_launch.contains(image) {
                for (image, kind) in problems {
                    self.add(&image, architecture, kind);
                }
            }
        }
    }

    fn report(self) -> Report {
        let files = self.files;
        let images = files.images.iter().map(|(path, slices)| Image {
            path: files.relative(path),
            architectures: slices.iter().map(|slice| slice.architecture).collect(),
            at_launch: self.at_launch.contains(path.as_path()),
        });
        let duplicates = self
            .duplicates
            .into_iter()
            .map(|(owners, (classes, architectures))| {
                let mut owners = owners.into_iter();
                let first = owners.next().expect("several owners");
                let kind = ProblemKind::DuplicateClasses {
                    classes: classes.into_iter().map(Into::into).collect(),
                    others: owners.map(|path| files.relative(path)).collect(),
                };
                ((first.into(), kind), architectures)
            });
        let mut found = self.problems;
        found.extend(duplicates);
        let problems = found
            .into_iter()
            .map(|((image, kind), architectures)| Problem {
                path: files.relative(&image),
                kind,
                architectures: architectures.into_iter().collect(),
            });
        Report {
            images: images.collect(),
            problems: problems.collect(),
        }
    }
}

/// The fewest problems of each image and architecture in any process.
type Best<'a> = BTreeMap<(&'a Path, Architecture), Vec<(PathBuf, ProblemKind)>>;

fn try_open<'a>(mut process: Process<'a>, image: &'a Path, best: &mut Best<'a>) {
    let start = process.loaded.len();
    process.open(image);
    for loaded in process.loaded.drain(start..) {
        let best = best
            .entry((loaded.path, loaded.architecture))
            .or_insert_with(|| loaded.problems.clone());
        if loaded.problems.len() < best.len() {
            *best = loaded.problems;
        }
    }
}
