#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(not(unix))]
compile_error!(
    "dyld-check follows paths and symbolic links as macOS does. Run it on macOS or Linux."
);

mod check;
mod files;
mod image;
mod objc;
mod process;
mod report;
mod signature;

pub use check::{Check, Error};
pub use image::{Architecture, UnknownArchitecture};
pub use report::{Image, Problem, ProblemKind, Report};
