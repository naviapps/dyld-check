# dyld-check

Find out why a macOS app or tool would not launch on another Mac, before you ship it.

Software can run on the Mac that built it and fail everywhere else with
`dyld: Library not loaded: @rpath/…`. Neither `codesign --verify` nor notarization catches this.
`dyld-check` reads the files without running them, follows the libraries the way
dyld, the dynamic loader of macOS, does, and reports:

| Kind                     | Problem                                                                        |
| ------------------------ | ------------------------------------------------------------------------------ |
| `missing-library`        | A library is not where dyld looks for it                                       |
| `external-library`       | A library exists only outside what you ship, as in `/opt/homebrew`             |
| `missing-architecture`   | An executable or library lacks an architecture that it needs                   |
| `different-team`         | A library and the hardened process that loads it are signed by different teams |
| `different-install-name` | A hardened process loads a library by a file name that its install name lacks  |
| `newer-macos`            | An executable or library was built for a newer macOS than you support          |
| `duplicate-classes`      | Two images of one process define the same Objective-C classes                  |
| `invalid-image`          | A Mach-O file is damaged, or dyld refuses to load it                           |

It runs on macOS and Linux and needs no Xcode.

## Usage

```sh
cargo install --locked dyld-check
dyld-check MyApp.app --arch arm64 --arch x86_64
```

```text
Contents/MacOS/MyApp (arm64, x86_64): cannot find @rpath/Sparkle.framework/Versions/B/Sparkle at Contents/MacOS/Frameworks/Sparkle.framework/Versions/B/Sparkle [missing-library]
1 problem in 9 images
```

Pass what you ship, after signing it: an app, another bundle, a directory such as `dist`, or a single
executable. The check covers every image (Mach-O file) in it, including helpers, extensions, frameworks
and plug-ins.

- `--arch` requires an architecture in every executable. Without it, each executable is checked for the
  architectures that it has.
- `--allow` accepts problems of one kind, such as `--allow duplicate-classes`.

The exit code is 0 if there are no problems, 1 if there are, and 2 if the check could not be
completed.

As a library, without the command-line dependencies:

```toml
[dependencies]
dyld-check = { version = "0.1", default-features = false }
```

```rust,no_run
use dyld_check::{Architecture, Check};

fn main() -> Result<(), dyld_check::Error> {
    let report = Check::new("MyApp.app")
        .require_architectures([Architecture::Arm64, Architecture::X86_64])
        .run()?;
    for problem in report.problems() {
        println!("{problem}");
    }
    Ok(())
}
```

## How it decides

- Each executable is followed on its own, with its `@executable_path`, the run paths that its libraries
  inherit, and the libraries that are already loaded under the same install name. Weakly linked
  libraries can be absent.
- A plug-in or library that no executable links passes if any executable in the check can open it.
  Without an executable, as in a framework on its own, `@rpath` and `@executable_path` depend on the
  app that uses it, so only the other paths are checked.
- A process with the hardened runtime, which notarization requires, loads only libraries of its own
  signing team and of Apple. The entitlement `com.apple.security.cs.disable-library-validation` lifts
  this. For code that was built with an SDK of macOS 27 or later, the install name of an
  `@rpath` library must also end in the file name by which the process loads it.
- Paths in `/System` and `/usr/lib` count as part of macOS. Whether a macOS version has the library is
  not checked. For code that was built with an SDK before macOS 13, dyld also tries `/usr/lib` for a
  library that is missing elsewhere. Such a library is still reported.
- The oldest supported macOS is the highest `LSMinimumSystemVersion` of the bundles around an
  executable. Without one, it is the version that the executable was built for. Only images that load
  at launch are compared with it. One for a newer macOS can still start, but may use functions that are
  not there.
- Duplicate Objective-C classes do not stop a launch. macOS picks one of them, which can break the code
  that expects the other. Most Swift classes are Objective-C classes, too.

## Limits

- A library that the code opens by a path or links lazily (`-lazy-l`) is checked if it is included, but
  not whether the code finds it. Missing symbols are not reported either. Test the software on a clean
  Mac as well.
- A library can depend on code that opens its dependencies first. The files do not show this, so such a
  library is reported even if it works.
- Search paths that the linker option `-dyld_env` adds to an executable are ignored. Libraries that are
  found only there are reported.
- Duplicate classes are only found among the images that load at launch.
- On a case-sensitive file system, as on Linux, a library name must match the case of the file.
- To copy libraries into an app and rewrite their paths, use your build system or
  [macdylibbundler](https://github.com/auriamg/macdylibbundler).
- Signatures are read, but not verified. For that, use `codesign --verify` and `spctl`.

## Development

Run `mise run check` with [mise](https://mise.jdx.dev/) and rustup. The tests that compare the results
with dyld need macOS and Apple's command-line tools.

## License

[MIT](https://github.com/naviapps/dyld-check/blob/main/LICENSE)
