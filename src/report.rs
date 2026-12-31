use crate::Architecture;
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// What a check found.
#[derive(Clone, Debug)]
pub struct Report {
    pub(crate) images: Vec<Image>,
    pub(crate) problems: Vec<Problem>,
}

impl Report {
    /// Every executable, library and plug-in for macOS, ordered by path.
    pub fn images(&self) -> &[Image] {
        &self.images
    }

    /// The problems, ordered by path. Empty if the check passed.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }
}

/// An executable, library or plug-in in the checked files.
#[derive(Clone, Debug)]
pub struct Image {
    pub(crate) path: PathBuf,
    pub(crate) architectures: Vec<Architecture>,
    pub(crate) at_launch: bool,
}

impl Image {
    /// The path within the checked directory, without symbolic links.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The architectures that the file contains.
    pub fn architectures(&self) -> &[Architecture] {
        &self.architectures
    }

    /// Whether this is an executable or a library that an executable loads at launch. A process opens
    /// other libraries and plug-ins later.
    pub fn loads_at_launch(&self) -> bool {
        self.at_launch
    }
}

/// A reason why the checked files can fail on another Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub(crate) path: PathBuf,
    pub(crate) kind: ProblemKind,
    pub(crate) architectures: Vec<Architecture>,
}

impl Problem {
    /// The affected file within the checked directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What is wrong.
    pub fn kind(&self) -> &ProblemKind {
        &self.kind
    }

    /// The affected architectures. Empty for a file that cannot be read as an image.
    pub fn architectures(&self) -> &[Architecture] {
        &self.architectures
    }
}

/// The kind of a [`Problem`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum ProblemKind {
    /// A required library is not where dyld looks for it.
    #[non_exhaustive]
    MissingLibrary {
        /// The name in the load command.
        library: String,
        /// The places that dyld searches, in order. Relative to the checked directory if possible.
        searched: Vec<PathBuf>,
    },
    /// A required library is neither included nor part of macOS.
    #[non_exhaustive]
    ExternalLibrary {
        /// The name in the load command.
        library: String,
        /// The place that the name leads to.
        location: PathBuf,
    },
    /// The image lacks an architecture that you require or that a process needs.
    #[non_exhaustive]
    MissingArchitecture,
    /// The process cannot load this library, because another team signed it. The hardened runtime
    /// enforces this, unless the executable has the entitlement
    /// `com.apple.security.cs.disable-library-validation`.
    #[non_exhaustive]
    DifferentTeam {
        /// The team that signed the library. `None` if it is unsigned or signed ad hoc.
        team: Option<String>,
        /// The team that signed the executable. `None` if its signature names none.
        required: Option<String>,
    },
    /// The process loads the library by a file name that differs from the one in its install name.
    /// macOS 27 and later refuse this if the executable has the hardened runtime and the image that
    /// needs the library was built with an SDK of macOS 27 or later.
    #[non_exhaustive]
    DifferentInstallName {
        /// The name in the load command, which starts with `@rpath`.
        library: String,
        /// The install name of the library.
        install_name: String,
    },
    /// An image that loads at launch was built for a newer macOS than the app supports.
    #[non_exhaustive]
    NewerMacos {
        /// The version that the image was built for.
        built_for: String,
        /// The oldest version that the bundles around the executable declare to support. Without a
        /// declaration, the version that the executable was built for.
        oldest_supported: String,
    },
    /// Images of one process define the same Objective-C classes, which includes most Swift classes.
    #[non_exhaustive]
    DuplicateClasses {
        /// The class names.
        classes: Vec<String>,
        /// The other images that define them.
        others: Vec<PathBuf>,
    },
    /// The file is damaged, or dyld refuses to load it. That is the case for arm64 code without a
    /// signature, for code of another platform, for a plug-in or an executable that is linked as a
    /// library and, depending on the SDK, for a duplicate run path, a duplicate dependency or a
    /// missing UUID.
    #[non_exhaustive]
    InvalidImage {
        /// What is wrong with the file.
        reason: String,
    },
}

impl ProblemKind {
    /// Every name that [`name`](Self::name) returns.
    pub const NAMES: &'static [&'static str] = &[
        "missing-library",
        "external-library",
        "missing-architecture",
        "different-team",
        "different-install-name",
        "newer-macos",
        "duplicate-classes",
        "invalid-image",
    ];

    /// A short name for use in configuration, such as `missing-library`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::MissingLibrary { .. } => "missing-library",
            Self::ExternalLibrary { .. } => "external-library",
            Self::MissingArchitecture => "missing-architecture",
            Self::DifferentTeam { .. } => "different-team",
            Self::DifferentInstallName { .. } => "different-install-name",
            Self::NewerMacos { .. } => "newer-macos",
            Self::DuplicateClasses { .. } => "duplicate-classes",
            Self::InvalidImage { .. } => "invalid-image",
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        if !self.architectures.is_empty() {
            f.write_str(" (")?;
            list(f, &self.architectures)?;
            f.write_str(")")?;
        }
        write!(f, ": {}", self.kind)
    }
}

impl fmt::Display for ProblemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLibrary { library, searched } if searched.is_empty() => {
                write!(f, "cannot find {library}, as there is no path to search")
            }
            Self::MissingLibrary { library, searched } => {
                write!(f, "cannot find {library} at ")?;
                list(f, searched.iter().map(|path| path.display()))
            }
            Self::ExternalLibrary { library, location } if location == Path::new(library) => {
                write!(f, "needs {library}, which is not included")
            }
            Self::ExternalLibrary { library, location } => {
                let location = location.display();
                write!(f, "needs {library} at {location}, which is not included")
            }
            Self::MissingArchitecture => f.write_str("the architecture is missing"),
            Self::DifferentTeam { team, required } => {
                match team {
                    Some(team) => write!(f, "signed by team {team}, ")?,
                    None => f.write_str("signed by no team, ")?,
                }
                match required {
                    Some(required) => write!(f, "but its process requires team {required}"),
                    None => {
                        f.write_str("but its process has no team and loads only Apple's libraries")
                    }
                }
            }
            Self::DifferentInstallName {
                library,
                install_name,
            } => write!(
                f,
                "loaded as {library}, but its install name is {install_name}"
            ),
            Self::NewerMacos {
                built_for,
                oldest_supported,
            } => write!(
                f,
                "built for macOS {built_for}, but must run on {oldest_supported}"
            ),
            Self::DuplicateClasses { classes, others } => {
                const SHOWN: usize = 3;
                f.write_str("defines the same classes as ")?;
                list(f, others.iter().map(|path| path.display()))?;
                f.write_str(": ")?;
                list(f, classes.iter().take(SHOWN))?;
                match classes.len().saturating_sub(SHOWN) {
                    0 => Ok(()),
                    more => write!(f, " and {more} more"),
                }
            }
            Self::InvalidImage { reason } => f.write_str(reason),
        }
    }
}

fn list<T: fmt::Display>(
    f: &mut fmt::Formatter<'_>,
    items: impl IntoIterator<Item = T>,
) -> fmt::Result {
    for (index, item) in items.into_iter().enumerate() {
        let before = if index == 0 { "" } else { ", " };
        write!(f, "{before}{item}")?;
    }
    Ok(())
}
