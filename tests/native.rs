//! Comparisons with what dyld and Apple's tools do on this Mac.
#![cfg(target_os = "macos")]

mod common;

use common::Files;
use dyld_check::ProblemKind;
use std::process::Command;

const EMPTY: &str = "int main(void) { return 0; }";

fn compile(files: &Files, output: &str, source: &str, arguments: &[&str]) {
    let output = files.path(output);
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    let file = tempfile::Builder::new().suffix(".m").tempfile().unwrap();
    std::fs::write(file.path(), source).unwrap();
    let status = Command::new("xcrun")
        .args(["clang", "-mmacosx-version-min=14.0"])
        .args(["-framework", "Foundation"])
        .args(arguments)
        .arg(file.path())
        .arg("-o")
        .arg(output)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Build a library with this install name. A link to `link` finds the file `path` by that name.
fn library(files: &Files, path: &str, name: &str, arguments: &[&str]) -> String {
    let name = format!("-Wl,-install_name,{name}");
    let source = "int value(void) { return 0; }";
    compile(
        files,
        path,
        source,
        &[&["-dynamiclib", &name], arguments].concat(),
    );
    files.path(path).to_str().unwrap().to_owned()
}

fn launches(files: &Files) -> bool {
    let status = Command::new(files.path("app/tool"))
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(
        status.success(),
        files.check("app").run().unwrap().problems().is_empty()
    );
    status.success()
}

#[test]
fn a_tool_without_problems_launches() {
    let files = Files::new();
    // Libraries to link with. They differ from the shipped ones only in the install name.
    let one = library(&files, "link/one", "@executable_path/one.dylib", &[]);
    let two = library(&files, "link/two", "@executable_path/two.dylib", &[]);
    let one_by_run_path = library(&files, "link/run", "@rpath/one.dylib", &[]);
    let needs = |library: &str| format!("-Wl,-needed_library,{library}");
    let weakly = |library: &str| format!("-Wl,-weak_library,{library}");

    compile(&files, "app/tool", EMPTY, &[&needs(&one), &weakly(&two)]);
    assert!(!launches(&files));
    // A weak library can be absent, but not its library.
    library(&files, "app/one.dylib", "@executable_path/one.dylib", &[]);
    assert!(launches(&files));
    library(
        &files,
        "app/two.dylib",
        "@executable_path/two.dylib",
        &[&needs(&one_by_run_path)],
    );
    assert!(!launches(&files));
    // The library is already loaded under that name.
    library(&files, "app/one.dylib", "@rpath/one.dylib", &[]);
    assert!(launches(&files));
}

#[test]
fn a_plugin_or_an_executable_cannot_be_linked() {
    let files = Files::new();
    let name = "@executable_path/one.dylib";
    let link = library(&files, "link/one", name, &[]);
    compile(&files, "app/one.dylib", EMPTY, &["-bundle"]);
    let needs = format!("-Wl,-needed_library,{link}");
    compile(&files, "app/tool", EMPTY, &[&needs]);
    assert!(!launches(&files));
    compile(&files, "app/one.dylib", EMPTY, &[]);
    assert!(!launches(&files));
    let weakly = format!("-Wl,-weak_library,{link}");
    compile(&files, "app/tool", EMPTY, &[&weakly]);
    assert!(launches(&files));
    library(&files, "app/one.dylib", name, &[]);
    compile(&files, "app/tool", EMPTY, &[&needs]);
    assert!(launches(&files));
}

/// Sign ad hoc, which gives an image no team.
fn sign(files: &Files, path: &str, arguments: &[&str]) {
    let output = Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .args(arguments)
        .arg(files.path(path))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Without System Integrity Protection, as in some virtual machines, macOS does not.
fn enforces_the_hardened_runtime() -> bool {
    let output = Command::new("csrutil").arg("status").output().unwrap();
    let status = String::from_utf8(output.stdout).unwrap();
    status.contains("enabled")
}

#[test]
fn the_hardened_runtime_refuses_other_signatures() {
    if !enforces_the_hardened_runtime() {
        return;
    }
    let files = Files::new();
    let one = library(&files, "app/one.dylib", "@executable_path/one.dylib", &[]);
    compile(
        &files,
        "app/tool",
        EMPTY,
        &[&format!("-Wl,-needed_library,{one}")],
    );
    assert!(launches(&files));
    sign(&files, "app/tool", &["--options", "runtime"]);
    assert!(!launches(&files));

    let exempt = "<key>com.apple.security.cs.disable-library-validation</key><true/>";
    files.info("exempt", exempt);
    let exempt = files.path("exempt/Contents/Info.plist");
    let exempt = ["--entitlements", exempt.to_str().unwrap()];
    sign(
        &files,
        "app/tool",
        &[&["--options", "runtime"], &exempt[..]].concat(),
    );
    assert!(launches(&files));
    sign(
        &files,
        "app/tool",
        &[&["--options", "runtime,library"], &exempt[..]].concat(),
    );
    assert!(!launches(&files));
}

#[test]
fn the_hardened_runtime_compares_install_names() {
    let files = Files::new();
    let link = library(&files, "link/one", "@rpath/one.dylib", &[]);
    let needs = format!("-Wl,-needed_library,{link}");
    let run_path = "-Wl,-rpath,@executable_path";
    compile(&files, "app/tool", EMPTY, &[&needs, run_path]);
    library(&files, "app/one.dylib", "@rpath/two.dylib", &[]);
    assert!(launches(&files));

    // The rule needs macOS 27 and its SDK.
    let version = |tool: &str, argument| {
        let output = Command::new(tool).arg(argument).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.split('.')
            .next()
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap()
    };
    if !enforces_the_hardened_runtime()
        || version("sw_vers", "-productVersion") < 27
        || version("xcrun", "--show-sdk-version") < 27
    {
        return;
    }
    let exempt = "<key>com.apple.security.cs.disable-library-validation</key><true/>";
    files.info("exempt", exempt);
    let exempt = files.path("exempt/Contents/Info.plist");
    let exempt = exempt.to_str().unwrap();
    let arguments = ["--options", "runtime", "--entitlements", exempt];
    sign(&files, "app/tool", &arguments);
    assert!(!launches(&files));
    library(&files, "app/one.dylib", "@rpath/one.dylib", &[]);
    assert!(launches(&files));
}

#[test]
fn an_arm64e_process_needs_arm64e_libraries() {
    if cfg!(not(target_arch = "aarch64")) {
        return;
    }
    let files = Files::new();
    // Older versions of macOS run only Apple's own arm64e executables.
    compile(&files, "app/tool", EMPTY, &["-arch", "arm64e"]);
    let status = Command::new(files.path("app/tool")).status().unwrap();
    if !status.success() {
        return;
    }
    let name = "@executable_path/one.dylib";
    let both = ["-arch", "arm64", "-arch", "arm64e"];
    let one = library(&files, "app/one.dylib", name, &both);
    let needs = format!("-Wl,-needed_library,{one}");
    compile(
        &files,
        "app/tool",
        EMPTY,
        &["-arch", "arm64e", needs.as_str()],
    );
    assert!(launches(&files));
    library(&files, "app/one.dylib", name, &["-arch", "arm64"]);
    assert!(!launches(&files));
}

#[test]
fn a_class_must_not_come_from_two_images_of_one_process() {
    const HEADER: &str = "#import <Foundation/Foundation.h>\n";
    let class = |name| format!("@interface {name} : NSObject @end\n@implementation {name} @end\n");
    // Current and older pointer formats, each for both architectures.
    for format in ["-Wl,-fixup_chains", "-Wl,-no_fixup_chains"] {
        let files = Files::new();
        let flags = ["-arch", "arm64", "-arch", "x86_64", format];
        let name = "-Wl,-install_name,@executable_path/libkit.dylib";
        compile(
            &files,
            "libkit.dylib",
            &[
                HEADER,
                &class("Shared"),
                &class("Another"),
                &class("OnlyKit"),
            ]
            .concat(),
            &[&flags[..], &["-dynamiclib", name]].concat(),
        );
        let main = [HEADER, &class("Shared"), &class("Another"), EMPTY].concat();
        let kit = format!(
            "-Wl,-needed_library,{}",
            files.path("libkit.dylib").display()
        );
        compile(&files, "app", &main, &[&flags[..], &[&kit]].concat());
        // Another process can have its own copy.
        compile(&files, "tool", &main, &flags);

        let report = files.check("").run().unwrap();
        let [problem] = report.problems() else {
            panic!("{format}: {:?}", report.problems());
        };
        assert_eq!(problem.architectures().len(), 2);
        let ProblemKind::DuplicateClasses {
            classes, others, ..
        } = problem.kind()
        else {
            panic!("{format}: {problem}");
        };
        assert_eq!(*classes, ["Another", "Shared"]);
        assert_eq!(*others, [std::path::Path::new("libkit.dylib")]);
    }
}
