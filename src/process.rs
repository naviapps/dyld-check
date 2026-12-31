//! Follow what dyld loads into one process.

use crate::{
    Architecture, ProblemKind,
    files::{Files, Target},
    image::{Kind, Slice, Version},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// The images of a process, in the order in which dyld loads them.
#[derive(Clone)]
pub(crate) struct Process<'a> {
    files: &'a Files,
    /// Unknown for a library that no executable here can open.
    executable: Option<&'a Path>,
    architecture: Architecture,
    pub(crate) loaded: Vec<Loaded<'a>>,
    /// The loaded libraries by their install names.
    names: HashMap<&'a str, &'a Path>,
    /// The run paths of all loaded images.
    run_paths: Vec<PathBuf>,
}

#[derive(Clone)]
pub(crate) struct Loaded<'a> {
    pub(crate) path: &'a Path,
    /// The architecture that dyld picks from the file.
    pub(crate) architecture: Architecture,
    /// What goes wrong when it loads its libraries, with the affected file.
    pub(crate) problems: Vec<(PathBuf, ProblemKind)>,
}

/// The result of a search for a library.
enum Found<'a> {
    Image(&'a Path),
    System,
    /// Not decided by the checked files.
    Unknown,
    Problem(PathBuf, ProblemKind),
}

impl<'a> Process<'a> {
    pub(crate) fn launch(
        files: &'a Files,
        executable: &'a Path,
        architecture: Architecture,
    ) -> Self {
        let mut process = Self {
            executable: Some(executable),
            ..Self::unknown(files, architecture)
        };
        process.open(executable);
        process
    }

    /// A process that is not part of the checked files.
    pub(crate) fn unknown(files: &'a Files, architecture: Architecture) -> Self {
        Self {
            files,
            executable: None,
            architecture,
            loaded: Vec::new(),
            names: HashMap::new(),
            run_paths: Vec::new(),
        }
    }

    /// Load an image and its libraries. Any image that is already loaded can open another one,
    /// which then uses the run paths of the first.
    pub(crate) fn open(&mut self, image: &'a Path) {
        let start = self.loaded.len();
        self.load(image);
        if self.executable != Some(image)
            && let Some(kind) = self.refusal(image)
        {
            self.loaded[start].problems.push((image.into(), kind));
        }
        let mut followed = vec![false; self.loaded.len() - start];
        let mut stack = vec![(start, self.run_paths.clone())];
        while let Some((index, inherited)) = stack.pop() {
            if std::mem::replace(&mut followed[index - start], true) {
                continue;
            }
            let image = self.loaded[index].path;
            let Some(slice) = self.files.slice(image, self.architecture) else {
                continue;
            };
            let own = slice.run_paths.iter();
            let own = own.filter_map(|path| self.expand(path, image));
            let mut run_paths = Vec::new();
            merge(&mut run_paths, own.chain(inherited));
            let mut libraries = Vec::new();
            for dependency in &slice.dependencies {
                match self.find(&dependency.library, image, slice, &run_paths) {
                    Found::Image(path) => {
                        let index = self.load(path);
                        followed.resize(self.loaded.len() - start, false);
                        if index >= start {
                            libraries.push(index);
                        }
                    }
                    Found::Problem(image, kind) if !dependency.weak => {
                        self.loaded[index].problems.push((image, kind));
                    }
                    Found::System | Found::Unknown | Found::Problem(..) => {}
                }
            }
            // The first library is followed to its end before the next one.
            for library in libraries.into_iter().rev() {
                stack.push((library, run_paths.clone()));
            }
            merge(&mut self.run_paths, run_paths);
        }
    }

    /// Add an image, unless it is already loaded. Returns its index.
    fn load(&mut self, path: &'a Path) -> usize {
        if let Some(index) = self.index(path) {
            return index;
        }
        let slice = self.files.slice(path, self.architecture);
        if let Some(name) = slice.and_then(|slice| slice.install_name.as_deref()) {
            self.names.entry(name).or_insert(path);
        }
        self.loaded.push(Loaded {
            path,
            architecture: slice.map_or(self.architecture, |slice| slice.architecture),
            problems: Vec::new(),
        });
        self.loaded.len() - 1
    }

    fn index(&self, path: &Path) -> Option<usize> {
        // Every path here borrows from the same map, so the address is enough.
        let mut loaded = self.loaded.iter();
        loaded.position(|loaded| std::ptr::eq(loaded.path, path))
    }

    /// A process can open a plug-in, but no image can link one.
    fn not_a_library(&self, image: &Path) -> Option<ProblemKind> {
        let reason = match self.files.slice(image, self.architecture)?.kind {
            Kind::Library => return None,
            Kind::Plugin => "linked as a library, but is a plug-in".into(),
            Kind::Executable => "linked as a library, but is an executable".into(),
        };
        Some(ProblemKind::InvalidImage { reason })
    }

    /// Why the executable keeps an image out of its process.
    fn refusal(&self, image: &Path) -> Option<ProblemKind> {
        let executable = self.files.slice(self.executable?, self.architecture)?;
        let slice = self.files.slice(image, self.architecture)?;
        if slice.catalyst && !executable.catalyst {
            let reason = "built only for Mac Catalyst, but needed by a macOS process".into();
            return Some(ProblemKind::InvalidImage { reason });
        }
        let process = executable.signature.as_ref()?;
        let signature = slice.signature.as_ref();
        let team = signature.and_then(|signature| signature.team.clone());
        let accepted = match team {
            Some(_) => team == process.team,
            None => signature.is_some_and(|signature| !signature.ad_hoc),
        };
        (process.validates_libraries && !accepted).then(|| ProblemKind::DifferentTeam {
            team,
            required: process.team.clone(),
        })
    }

    /// Since macOS 27, a hardened process compares the file name of an `@rpath` library with its
    /// install name. That depends on the SDK of the image that needs the library.
    fn different_install_name(
        &self,
        library: &str,
        loader: &Slice,
        image: &Path,
    ) -> Option<ProblemKind> {
        let executable = self.files.slice(self.executable?, self.architecture)?;
        let hardened = executable.signature.as_ref()?.hardened;
        let slice = self.files.slice(image, self.architecture)?;
        let install_name = slice.install_name.as_deref()?;
        let compares = hardened && loader.sdk >= Version([27, 0, 0]);
        (compares && file_name(library) != file_name(install_name)).then(|| {
            ProblemKind::DifferentInstallName {
                library: library.into(),
                install_name: install_name.into(),
            }
        })
    }

    fn find(&self, library: &str, image: &Path, slice: &Slice, run_paths: &[PathBuf]) -> Found<'a> {
        let relative = ["@loader_path", "@executable_path"];
        let relative = relative.iter().any(|start| library.starts_with(start));
        // dyld first looks for a loaded library with this name, wherever that one came from.
        if !relative && let Some(loaded) = self.names.get(library) {
            return Found::Image(loaded);
        }
        let run_path = library.strip_prefix("@rpath/");
        let candidates: Vec<_> = match run_path {
            // Install names can repeat the slash. Joining an absolute path would drop the run path.
            Some(name) => {
                let name = name.trim_start_matches('/');
                run_paths.iter().map(|path| path.join(name)).collect()
            }
            None => self
                .expand(library, image)
                .into_iter()
                .chain(beside_versions(library, image, slice))
                .collect(),
        };
        let mut unusable = None;
        let mut outside = None;
        let mut system = false;
        for candidate in &candidates {
            if is_system(candidate) {
                // The usual run path of the Swift runtime holds nothing else.
                let swift = candidate.starts_with("/usr/lib/swift");
                if run_path.is_none() || swift && is_swift(candidate) {
                    return Found::System;
                }
                system |= !swift;
                continue;
            }
            match self.files.target(candidate, self.architecture) {
                Target::Image(path) => {
                    if self.index(path).is_some() {
                        return Found::Image(path);
                    }
                    let refusal = self.not_a_library(path).or_else(|| self.refusal(path));
                    let name = || self.different_install_name(library, slice, path);
                    let Some(kind) = refusal.or_else(|| run_path.and_then(|_| name())) else {
                        return Found::Image(path);
                    };
                    unusable.get_or_insert(Found::Problem(path.into(), kind));
                }
                Target::OtherArchitecture(path) => {
                    let kind = ProblemKind::MissingArchitecture;
                    unusable.get_or_insert(Found::Problem(path.into(), kind));
                }
                Target::Unusable(path) => {
                    let reason = "loaded as a library, but not a macOS library".into();
                    let kind = ProblemKind::InvalidImage { reason };
                    unusable.get_or_insert(Found::Problem(path, kind));
                }
                // The damage is a problem of its own.
                Target::Invalid => {
                    unusable.get_or_insert(Found::Unknown);
                }
                // A leftover run path matters only if the library is there.
                Target::Outside(path) if run_path.is_none() || path.exists() => {
                    outside.get_or_insert(path);
                }
                Target::Outside(_) | Target::Absent => {}
            }
        }
        if let Some(unusable) = unusable {
            return unusable;
        }
        let library = library.to_owned();
        let kind = match outside {
            Some(location) => ProblemKind::ExternalLibrary { library, location },
            // Another run path into the system cannot be confirmed.
            None if system => return Found::System,
            // The process can add run paths, and only it knows `@executable_path`.
            None if self.executable.is_none()
                && (run_path.is_some() || library.starts_with("@executable_path")) =>
            {
                return Found::Unknown;
            }
            None => {
                let mut searched = Vec::new();
                for candidate in &candidates {
                    let candidate = self.files.relative(candidate);
                    if !searched.contains(&candidate) {
                        searched.push(candidate);
                    }
                }
                ProblemKind::MissingLibrary { library, searched }
            }
        };
        Found::Problem(image.into(), kind)
    }

    /// Replace dyld's variables. Returns `None` for a path that depends on the working directory.
    fn expand(&self, path: &str, image: &Path) -> Option<PathBuf> {
        let variables = [
            ("@loader_path", Some(image)),
            ("@executable_path", self.executable),
        ];
        for (variable, file) in variables {
            if let Some(rest) = path.strip_prefix(variable)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return Some(file?.parent()?.join(rest.trim_start_matches('/')));
            }
        }
        path.starts_with('/').then(|| path.into())
    }
}

fn file_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

fn merge(paths: &mut Vec<PathBuf>, more: impl IntoIterator<Item = PathBuf>) {
    for path in more {
        // Comparing the text is much faster than comparing the components.
        if !paths
            .iter()
            .any(|known| known.as_os_str() == path.as_os_str())
        {
            paths.push(path);
        }
    }
}

/// For frameworks from before the macOS 13 SDK, `@loader_path` is also the directory of the
/// framework itself instead of `Versions/A`.
fn beside_versions(library: &str, image: &Path, slice: &Slice) -> Option<PathBuf> {
    let rest = library.strip_prefix("@loader_path/")?;
    let versions = image.parent()?.parent()?;
    let old = slice.kind == Kind::Library && slice.sdk < Version([13, 0, 0]);
    (old && versions.file_name()? == "Versions").then(|| versions.with_file_name(rest))
}

/// System libraries are in dyld's shared cache, not on the disk.
fn is_system(path: &Path) -> bool {
    path.starts_with("/System") || path.starts_with("/usr/lib")
}

fn is_swift(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("libswift"))
}
