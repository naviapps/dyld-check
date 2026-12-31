//! Find the images in the checked path, and resolve other paths as macOS does.

use crate::{
    check::Error,
    image::{self, Architecture, Slice},
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// The images in a directory, or a single one. All paths are canonical.
pub(crate) struct Files {
    root: PathBuf,
    /// The directory that reported paths are relative to.
    base: PathBuf,
    pub(crate) images: BTreeMap<PathBuf, Vec<Slice>>,
    /// Damaged images, with the reason.
    pub(crate) invalid: BTreeMap<PathBuf, String>,
}

/// What a path leads to.
pub(crate) enum Target<'a> {
    Image(&'a Path),
    OtherArchitecture(&'a Path),
    /// A file that is not an image for macOS.
    Unusable(PathBuf),
    /// A damaged image.
    Invalid,
    /// Not included, whether it exists on this Mac or not.
    Outside(PathBuf),
    Absent,
}

impl Files {
    pub(crate) fn read(path: &Path) -> Result<Self, Error> {
        let root = path
            .canonicalize()
            .map_err(|error| Error::io(path, error))?;
        let mut files = Self {
            base: root.clone(),
            images: BTreeMap::new(),
            invalid: BTreeMap::new(),
            root,
        };
        if files.root.is_file() {
            files.base.pop();
            files.add(files.root.clone())?;
        } else {
            let mut directories = vec![files.root.clone()];
            while let Some(directory) = directories.pop() {
                let failed = |error| Error::io(&directory, error);
                for entry in fs::read_dir(&directory).map_err(failed)? {
                    let entry = entry.map_err(failed)?;
                    let path = entry.path();
                    let kind = entry.file_type().map_err(|error| Error::io(&path, error))?;
                    if kind.is_dir() {
                        directories.push(path);
                    } else if kind.is_file() {
                        files.add(path)?;
                    }
                }
            }
        }
        if files.images.is_empty() && files.invalid.is_empty() {
            return Err(Error::content(
                path,
                "expected a macOS executable or library",
            ));
        }
        Ok(files)
    }

    fn add(&mut self, path: PathBuf) -> Result<(), Error> {
        match image::read(&path) {
            Ok(slices) if slices.is_empty() => {}
            Ok(slices) => {
                self.images.insert(path, slices);
            }
            Err(error) => match error.downcast::<io::Error>() {
                Ok(error) => return Err(Error::io(&path, *error)),
                Err(error) => {
                    self.invalid.insert(path, error.to_string());
                }
            },
        }
        Ok(())
    }

    /// The code that a process of this architecture uses from an image.
    pub(crate) fn slice(&self, image: &Path, architecture: Architecture) -> Option<&Slice> {
        let slices = self.images.get(image)?;
        let find = |wanted| {
            slices
                .iter()
                .find(move |slice| slice.architecture == wanted)
        };
        // An arm64 process can also load arm64e libraries, but only since macOS 14.4.
        find(architecture).or_else(|| match architecture {
            Architecture::X86_64h => find(Architecture::X86_64),
            _ => None,
        })
    }

    /// Follow a path that a process of this architecture loads.
    pub(crate) fn target(&self, path: &Path, architecture: Architecture) -> Target<'_> {
        let named = normalize(path);
        let (real, exists) = match path.canonicalize() {
            Ok(real) => (real, true),
            Err(_) => (named.clone(), false),
        };
        if !real.starts_with(&self.root) {
            // Name the link itself, unless it is an included one.
            let included = named.starts_with(&self.root);
            Target::Outside(if included { real } else { named })
        } else if !exists || real.is_dir() {
            Target::Absent
        } else if let Some((image, _)) = self.images.get_key_value(&real) {
            match self.slice(image, architecture) {
                Some(_) => Target::Image(image),
                None => Target::OtherArchitecture(image),
            }
        } else if self.invalid.contains_key(&real) {
            Target::Invalid
        } else {
            Target::Unusable(real)
        }
    }

    /// A path as a report shows it.
    pub(crate) fn relative(&self, path: &Path) -> PathBuf {
        let path = normalize(path);
        match path.strip_prefix(&self.base) {
            Ok(inner) => inner.into(),
            Err(_) => path,
        }
    }

    /// The directories within the checked one that contain a file, from the inside out.
    pub(crate) fn directories<'a>(&'a self, file: &'a Path) -> impl Iterator<Item = &'a Path> {
        file.ancestors()
            .skip(1)
            .take_while(|directory| directory.starts_with(&self.root))
    }
}

/// Resolve `.` and `..` by name, for a path that does not exist.
fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            component => normal.push(component),
        }
    }
    normal
}
