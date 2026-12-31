mod common;

use common::*;
use dyld_check::{Architecture, ProblemKind};

const NONE: [&str; 0] = [];

fn executable() -> Code {
    code(ARM64, EXECUTE)
}

/// An executable with the usual run path of an app.
fn app() -> Code {
    executable().run_path("@executable_path/../Frameworks")
}

fn library() -> Code {
    code(ARM64, DYLIB)
}

#[test]
fn libraries_are_found_through_the_run_paths_of_their_loaders() {
    let files = Files::new();
    files
        .image(
            "MacOS/App",
            app()
                .loads("/usr/lib/libSystem.B.dylib")
                .loads("/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit")
                .loads("@rpath/libfirst.dylib"),
        )
        // Found through the run path of the executable, and with a repeated slash.
        .image(
            "Frameworks/libfirst.dylib",
            library().loads("@rpath//libsecond.dylib"),
        )
        .image(
            "Frameworks/libsecond.dylib",
            library()
                .run_path("@loader_path/Nested/./")
                .loads("@rpath/libthird.dylib")
                .loads("@loader_path/Nested/libthird.dylib")
                .loads("@executable_path/../Frameworks/libfirst.dylib"),
        )
        .image("Frameworks/Nested/libthird.dylib", library())
        .image("Frameworks/libunused.dylib", library())
        // A Java class, a GPU library and a short file.
        .write(
            "Resources/Code.class",
            [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 65, 0, 1, 10],
        )
        .write(
            "Resources/default.metallib",
            universal(&[code([0x0100_0017, 8], DYLIB)]),
        )
        .write("Resources/short", [0xca, 0xfe]);

    let report = files.check("").run().unwrap();

    assert!(report.problems().is_empty(), "{:?}", report.problems());
    let images: Vec<_> = report
        .images()
        .iter()
        .map(|image| (image.path().to_str().unwrap(), image.loads_at_launch()))
        .collect();
    assert_eq!(
        images,
        [
            ("Frameworks/Nested/libthird.dylib", true),
            ("Frameworks/libfirst.dylib", true),
            ("Frameworks/libsecond.dylib", true),
            ("Frameworks/libunused.dylib", false),
            ("MacOS/App", true),
        ]
    );
    assert_eq!(report.images()[0].architectures(), [Architecture::Arm64]);
}

#[test]
fn a_missing_library_is_reported_with_every_searched_place() {
    let files = Files::new();
    // The first run path is the usual one for iOS. On macOS it leads nowhere.
    files
        .image(
            "MacOS/App",
            executable()
                .run_path("@executable_path/Frameworks")
                .run_path("/nonexistent")
                .loads("@rpath/Update.framework/Versions/B/Update")
                .loads("libnameless.dylib"),
        )
        .image("Frameworks/Update.framework/Versions/B/Update", library());

    assert_eq!(
        files.problems(""),
        [
            "MacOS/App (arm64): cannot find @rpath/Update.framework/Versions/B/Update at \
             MacOS/Frameworks/Update.framework/Versions/B/Update, \
             /nonexistent/Update.framework/Versions/B/Update",
            "MacOS/App (arm64): cannot find libnameless.dylib, as there is no path to search",
        ]
    );
}

#[test]
fn a_loaded_library_is_found_again_by_its_install_name() {
    let files = Files::new();
    let first = "@executable_path/../Frameworks/libone.dylib";
    let second = "@executable_path/../Frameworks/libtwo.dylib";
    files
        .image("MacOS/App", executable().loads(first).loads(second))
        .image(
            "Frameworks/libone.dylib",
            library().install_name("@rpath/libone.dylib"),
        )
        // It has no run path.
        .image(
            "Frameworks/libtwo.dylib",
            library().loads("@rpath/libone.dylib"),
        );
    assert_eq!(files.problems(""), NONE);

    files.image("Frameworks/libone.dylib", library().install_name(first));
    assert_eq!(
        files.problems(""),
        [
            "Frameworks/libtwo.dylib (arm64): cannot find @rpath/libone.dylib, \
             as there is no path to search"
        ]
    );

    // A name with a variable is always looked up as a path.
    files
        .image(
            "Frameworks/libone.dylib",
            library().install_name("@loader_path/x/libone.dylib"),
        )
        .image(
            "Frameworks/libtwo.dylib",
            library().loads("@loader_path/x/libone.dylib"),
        );
    assert_eq!(files.problems("").len(), 1);
}

#[test]
fn weak_libraries_and_the_swift_runtime_can_be_absent() {
    let files = Files::new();
    files.image(
        "MacOS/App",
        app()
            .run_path("/usr/lib/swift")
            .loads("@rpath/libswift_Concurrency.dylib")
            .loads_weakly("@rpath/libweak.dylib")
            .uses_weakly("/opt/homebrew/lib/libweak.dylib"),
    );
    assert_eq!(files.problems(""), NONE);

    let other = app()
        .run_path("/usr/lib/swift")
        .loads("@rpath/libother.dylib");
    files.image("MacOS/App", other);
    assert_eq!(files.problems("").len(), 1);

    // dyld gives up if a weak library is there, but lacks a library of its own.
    files
        .image("MacOS/App", app().loads_weakly("@rpath/libweak.dylib"))
        .image(
            "Frameworks/libweak.dylib",
            library().loads("@rpath/libother.dylib"),
        );
    assert_eq!(files.problems("").len(), 1);
}

#[test]
fn libraries_of_the_build_machine_are_reported() {
    let files = Files::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path().canonicalize().unwrap();
    std::fs::write(elsewhere.join("libbuilt.dylib"), library().thin()).unwrap();
    files.image(
        "app/MacOS/App",
        executable()
            .run_path(elsewhere.to_str().unwrap())
            .run_path("/nonexistent")
            .loads("/opt/homebrew/lib/libssl.3.dylib")
            .loads("@rpath/libbuilt.dylib")
            .loads("@executable_path/../../libescaped.dylib"),
    );

    let report = files.check("app").run().unwrap();
    let external: Vec<_> = report
        .problems()
        .iter()
        .map(|problem| match problem.kind() {
            ProblemKind::ExternalLibrary {
                library, location, ..
            } => (library.as_str(), location.to_str().unwrap()),
            kind => panic!("unexpected {kind:?}"),
        })
        .collect();
    let root = files.path("").canonicalize().unwrap();
    assert_eq!(
        external,
        [
            (
                "/opt/homebrew/lib/libssl.3.dylib",
                "/opt/homebrew/lib/libssl.3.dylib"
            ),
            (
                "@executable_path/../../libescaped.dylib",
                root.join("libescaped.dylib").to_str().unwrap()
            ),
            (
                "@rpath/libbuilt.dylib",
                elsewhere.join("libbuilt.dylib").to_str().unwrap()
            ),
        ]
    );
}

#[test]
fn a_single_file_is_checked_on_its_own() {
    let files = Files::new();
    files
        .image(
            "tool",
            executable()
                .loads("/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib")
                .loads("@executable_path/libbeside.dylib"),
        )
        .image("libbeside.dylib", library());
    let beside = files.path("libbeside.dylib").canonicalize().unwrap();
    assert_eq!(
        files.problems("tool"),
        [
            "tool (arm64): needs /opt/homebrew/opt/openssl@3/lib/libssl.3.dylib, \
             which is not included"
                .to_owned(),
            format!(
                "tool (arm64): needs @executable_path/libbeside.dylib at {}, \
                 which is not included",
                beside.display()
            ),
        ]
    );
    assert_eq!(files.problems("").len(), 1);
    assert_eq!(files.problems("libbeside.dylib"), NONE);
}

#[test]
fn a_library_without_an_executable_is_checked_as_far_as_possible() {
    let files = Files::new();
    files.image(
        "Kit.framework/Versions/A/Kit",
        library()
            .loads("@rpath/Host.framework/Host")
            .loads("@executable_path/../Frameworks/libhost.dylib")
            .loads("@loader_path/libabsent.dylib")
            .loads("/usr/local/lib/libexternal.dylib")
            .sdk(14),
    );
    assert_eq!(
        files.problems("Kit.framework"),
        [
            "Versions/A/Kit (arm64): cannot find @loader_path/libabsent.dylib at \
             Versions/A/libabsent.dylib",
            "Versions/A/Kit (arm64): needs /usr/local/lib/libexternal.dylib, \
             which is not included",
        ]
    );
}

#[cfg(unix)]
#[test]
fn framework_links_lead_to_the_real_image() {
    use std::os::unix::fs::symlink;
    let files = Files::new();
    files
        .image("app/MacOS/App", app().loads("@rpath/Kit.framework/Kit"))
        .image(
            "app/Frameworks/Kit.framework/Versions/A/Kit",
            library().loads("@loader_path/libkit.dylib"),
        )
        .image(
            "app/Frameworks/Kit.framework/Versions/A/libkit.dylib",
            library(),
        );
    let link = files.path("app/Frameworks/Kit.framework/Kit");
    symlink("Versions/A/Kit", &link).unwrap();
    assert_eq!(files.problems("app"), NONE);

    // Before the macOS 13 SDK, the directory of the link counted as well.
    let kit = "app/Frameworks/Kit.framework/Versions/A/Kit";
    let beside = library().loads("@loader_path/Libraries/libold.dylib");
    files
        .image(
            "app/Frameworks/Kit.framework/Libraries/libold.dylib",
            library(),
        )
        .image(kit, beside.clone().sdk(13));
    assert_eq!(files.problems("app").len(), 1);
    files.image(kit, beside.sdk(12));
    assert_eq!(files.problems("app"), NONE);

    // A link that leaves the app breaks on another Mac.
    files.image("elsewhere/Kit", library());
    std::fs::remove_file(&link).unwrap();
    symlink(files.path("elsewhere/Kit"), &link).unwrap();
    let report = files.check("app").run().unwrap();
    assert!(matches!(
        report.problems()[0].kind(),
        ProblemKind::ExternalLibrary { .. }
    ));
}

#[test]
fn every_architecture_is_followed_on_its_own() {
    let files = Files::new();
    let main = |architecture| {
        code(architecture, EXECUTE)
            .run_path("@executable_path/../Frameworks")
            .loads("@rpath/libboth.dylib")
    };
    files
        .write(
            "MacOS/App",
            universal(&[main(ARM64), main(X86_64).loads("@rpath/libintel.dylib")]),
        )
        .image("Frameworks/libboth.dylib", library());

    assert_eq!(
        files.problems(""),
        [
            "Frameworks/libboth.dylib (x86_64): the architecture is missing",
            "MacOS/App (x86_64): cannot find @rpath/libintel.dylib at Frameworks/libintel.dylib",
        ]
    );
}

#[test]
fn a_process_can_load_only_simpler_variants_of_its_architecture() {
    let files = Files::new();
    for (executable, library, loads) in [
        (ARM64E, ARM64E, true),
        (ARM64E, ARM64, false),
        (ARM64, ARM64E, false),
        (X86_64H, X86_64, true),
        (X86_64, X86_64H, false),
    ] {
        files
            .image(
                "tool",
                code(executable, EXECUTE).loads("@loader_path/lib.dylib"),
            )
            .image("lib.dylib", code(library, DYLIB));
        assert_eq!(files.problems("").is_empty(), loads, "{executable:?}");
    }
}

#[test]
fn a_file_with_the_wrong_architecture_does_not_hide_the_right_one() {
    let files = Files::new();
    files
        .image(
            "MacOS/App",
            executable()
                .run_path("@executable_path/intel")
                .run_path("@executable_path/arm")
                .loads("@rpath/lib.dylib"),
        )
        .image("MacOS/intel/lib.dylib", code(X86_64, DYLIB))
        .image("MacOS/arm/lib.dylib", library());
    assert_eq!(files.problems(""), NONE);
}

#[test]
fn required_architectures_apply_to_every_executable() {
    let files = Files::new();
    files
        .write("App", universal(&[executable(), code(X86_64, EXECUTE)]))
        .image("tool", executable())
        .image("lib.dylib", library());
    assert_eq!(files.problems(""), NONE);

    let report = files
        .check("")
        .require_architectures([Architecture::Arm64, Architecture::X86_64])
        .run()
        .unwrap();
    let found: Vec<_> = report.problems().iter().map(ToString::to_string).collect();
    assert_eq!(found, ["tool (x86_64): the architecture is missing"]);

    let arm64e = files
        .check("tool")
        .require_architectures([Architecture::Arm64e]);
    assert_eq!(arm64e.run().unwrap().problems().len(), 1);
}

#[test]
fn a_hardened_process_loads_only_libraries_of_its_team() {
    const EXEMPT: &str = "<key>com.apple.security.cs.disable-library-validation</key><true/>";
    const NOT_EXEMPT: &str = "<key>com.apple.security.cs.disable-library-validation</key><false/>";
    let files = Files::new();
    let tool = || executable().loads("@loader_path/lib.dylib");
    let ours = || library().signed(0, "OURS");
    let theirs = || library().signed(0, "THEIRS");
    for (tool, library, expected) in [
        (tool().signed(HARDENED, "OURS"), ours(), None),
        (
            tool().signed(HARDENED, "OURS"),
            theirs(),
            Some("signed by team THEIRS, but its process requires team OURS"),
        ),
        (
            tool().signed(HARDENED, "OURS"),
            library(),
            Some("signed by no team, but its process requires team OURS"),
        ),
        (
            tool().signed(HARDENED | AD_HOC, ""),
            library(),
            Some("signed by no team, but its process has no team and loads only Apple's libraries"),
        ),
        // Apple's own libraries have a certificate, but no team.
        (
            tool().signed(HARDENED, "OURS"),
            library().signed(0, ""),
            None,
        ),
        (tool().signed(0, "OURS"), theirs(), None),
        (tool().entitled(HARDENED, "OURS", EXEMPT), theirs(), None),
        (
            tool().entitled(HARDENED, "OURS", NOT_EXEMPT),
            theirs(),
            Some("requires team OURS"),
        ),
        // The entitlement lifts only what the hardened runtime implies.
        (
            tool().entitled(HARDENED | LIBRARY_VALIDATION, "OURS", EXEMPT),
            theirs(),
            Some("requires team OURS"),
        ),
    ] {
        files.image("tool", tool).image("lib.dylib", library);
        let found = files.problems("");
        assert_eq!(found.len(), usize::from(expected.is_some()), "{found:?}");
        assert!(
            expected.is_none_or(
                |text| found[0].starts_with("lib.dylib (arm64): ") && found[0].ends_with(text)
            ),
            "{found:?}"
        );
    }

    // A plug-in needs one process that accepts it.
    files
        .image("tool", executable().signed(HARDENED, "OURS"))
        .image("lib.dylib", theirs());
    assert_eq!(files.problems("").len(), 1);
    files.image("host", executable().entitled(HARDENED, "OURS", EXEMPT));
    assert_eq!(files.problems(""), NONE);
}

#[test]
fn a_hardened_process_compares_run_path_names_with_install_names() {
    let files = Files::new();
    let tool = |name| {
        executable()
            .run_path("@loader_path/first")
            .run_path("@loader_path/second")
            .loads(name)
    };
    let hardened = |name| tool(name).signed(HARDENED, "OURS").sdk(27);
    let lib = |name| library().install_name(name).signed(0, "OURS");
    files
        .image("tool", hardened("@rpath/lib.dylib"))
        .image("first/lib.dylib", lib("@rpath/lib.1.dylib"));
    assert_eq!(
        files.problems(""),
        ["first/lib.dylib (arm64): loaded as @rpath/lib.dylib, \
          but its install name is @rpath/lib.1.dylib"]
    );
    // Other names and other processes are not affected.
    files.image("tool", hardened("@loader_path/first/lib.dylib"));
    assert_eq!(files.problems(""), NONE);
    for other in [
        tool("@rpath/lib.dylib").sdk(27),
        hardened("@rpath/lib.dylib").sdk(26),
    ] {
        files.image("tool", other);
        assert_eq!(files.problems(""), NONE);
    }
    // The SDK of the image with the load command counts.
    files
        .image(
            "tool",
            hardened("@rpath/lib.dylib")
                .loads("@loader_path/middle.dylib")
                .sdk(26),
        )
        .image(
            "middle.dylib",
            library()
                .loads("@rpath/lib.dylib")
                .sdk(27)
                .signed(0, "OURS"),
        );
    assert_eq!(files.problems(""), NONE);
    files.image("tool", hardened("@loader_path/middle.dylib").sdk(26));
    assert_eq!(files.problems("").len(), 1);
    std::fs::remove_file(files.path("middle.dylib")).unwrap();

    // A library that is already loaded is accepted.
    files.image(
        "tool",
        hardened("@loader_path/first/lib.dylib").loads("@rpath/lib.dylib"),
    );
    assert_eq!(files.problems(""), NONE);
    // dyld goes on to the next run path.
    files
        .image("tool", hardened("@rpath/lib.dylib"))
        .image("second/lib.dylib", lib("/elsewhere/lib.dylib"));
    assert_eq!(files.problems(""), NONE);
}

#[test]
fn plugins_can_use_any_process_that_opens_them() {
    let files = Files::new();
    let plugin = || code(ARM64, PLUGIN);
    files
        .image("MacOS/App", executable())
        .image(
            "Helpers/host",
            app().loads("@executable_path/../Frameworks/libshared.dylib"),
        )
        .image(
            "Frameworks/libshared.dylib",
            library()
                .install_name("@rpath/libshared.dylib")
                .run_path("@loader_path/Extra"),
        )
        .image("Frameworks/Extra/libextra.dylib", library())
        .image(
            "PlugIns/one.so",
            plugin()
                .run_path("@loader_path/lib")
                .loads("@rpath/libprivate.dylib"),
        )
        // Its own dependency is only found through the plug-in that loads it.
        .image(
            "PlugIns/lib/libprivate.dylib",
            library().loads("@rpath/libdeep.dylib"),
        )
        .image("PlugIns/lib/libdeep.dylib", library())
        // A library that is already loaded can lend its run paths.
        .image(
            "PlugIns/two.so",
            plugin()
                .loads("@rpath/libshared.dylib")
                .loads("@rpath/libextra.dylib"),
        )
        .image("PlugIns/three.so", plugin().loads("@rpath/libabsent.dylib"));

    let found = files.problems("");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("PlugIns/three.so (arm64): cannot find @rpath/libabsent"));
}

#[test]
fn images_at_launch_must_support_the_declared_macos() {
    let files = Files::new();
    let main = || app().loads("@rpath/libnew.dylib");
    files
        .info("My.app", &minimum("14.0"))
        .image("My.app/Contents/MacOS/App", main().built_for(MACOS, 14, 0))
        .image(
            "My.app/Contents/Frameworks/libnew.dylib",
            library().built_for(MACOS, 15, 2),
        )
        // The app can check the version before it opens a library.
        .image(
            "My.app/Contents/Frameworks/libopened.dylib",
            library().built_for(MACOS, 26, 0),
        );
    let newer = "Contents/Frameworks/libnew.dylib (arm64): built for macOS 15.2, \
                 but must run on 14.0";
    assert_eq!(files.problems("My.app"), [newer]);

    // Without a declaration, the executable counts.
    files.info("My.app", "");
    assert_eq!(files.problems("My.app"), [newer]);

    // The declaration for the architecture comes first.
    let by_architecture = "<key>LSMinimumSystemVersionByArchitecture</key>\
                           <dict><key>arm64</key><string>15.2</string></dict>";
    files.info("My.app", &(minimum("14.0") + by_architecture));
    assert_eq!(files.problems("My.app"), NONE);
}

#[test]
fn nested_bundles_need_the_versions_of_the_bundles_around_them() {
    let files = Files::new();
    let helper = "My.app/Contents/Library/Helper.app";
    files
        .info("My.app", &minimum("14.0"))
        .image(
            "My.app/Contents/MacOS/App",
            executable().built_for(MACOS, 14, 0),
        )
        .image(
            &format!("{helper}/Contents/MacOS/Helper"),
            executable().built_for(MACOS, 14, 0),
        );
    for (declared, problems) in [("13.0", 0), ("26.0", 0)] {
        files.info(helper, &minimum(declared));
        assert_eq!(files.problems("My.app").len(), problems, "{declared}");
    }
    // On its own, the helper does not run on what it declares.
    files.info(helper, &minimum("13.0"));
    assert_eq!(files.problems(helper).len(), 1);

    // arm64 code never targets a version before 11.0.
    files.info(helper, &minimum("10.15")).image(
        &format!("{helper}/Contents/MacOS/Helper"),
        executable().built_for(MACOS, 11, 0),
    );
    assert_eq!(files.problems(helper), NONE);
}

#[test]
fn images_that_dyld_rejects_are_reported() {
    let files = Files::new();
    let twice = |sdk| {
        executable()
            .run_path("@loader_path")
            .run_path("@loader_path")
            .sdk(sdk)
    };
    let loads_twice = |sdk| {
        executable()
            .loads("/usr/lib/libz.1.dylib")
            .loads("/usr/lib/libz.1.dylib")
            .sdk(sdk)
    };
    for (code, expected) in [
        (twice(15), None),
        (twice(26), Some("duplicate LC_RPATH @loader_path")),
        (loads_twice(15), None),
        (
            loads_twice(26),
            Some("duplicate dependency /usr/lib/libz.1.dylib"),
        ),
        (executable().without_uuid().sdk(15), None),
        (executable().without_uuid().sdk(26), Some("LC_UUID")),
        (library().without_uuid().sdk(11), None),
        (library().without_uuid().sdk(12), Some("LC_UUID")),
        (library().without_uuid().catalyst_sdk(14), None),
        (library().without_uuid().catalyst_sdk(15), Some("LC_UUID")),
        (library().without_uuid().catalyst_sdk(15).sdk(11), None),
        (library().unsigned(), Some("arm64 code without a signature")),
        (code(X86_64, DYLIB).unsigned(), None),
    ] {
        files.image("image", code);
        let found = files.problems("image");
        assert_eq!(found.len(), usize::from(expected.is_some()), "{found:?}");
        assert!(expected.is_none_or(|text| found[0].contains(text)));
    }
}

#[test]
fn damaged_and_foreign_images_are_reported() {
    let files = Files::new();
    let mut truncated = universal(&[library(), code(X86_64, DYLIB)]);
    truncated.truncate(5000);
    files
        .image(
            "MacOS/App",
            app()
                .loads("@rpath/libdamaged.dylib")
                .loads("@rpath/libphone.dylib")
                .loads("@rpath/liboldphone.dylib"),
        )
        .write("Frameworks/libdamaged.dylib", &library().thin()[..40])
        .write("Frameworks/libtruncated.dylib", truncated)
        .image("Frameworks/libphone.dylib", library().built_for(IOS, 17, 0))
        .image(
            "Frameworks/liboldphone.dylib",
            library().built_for_old_ios(),
        );

    let report = files.check("").run().unwrap();
    let invalid: Vec<_> = report
        .problems()
        .iter()
        .filter(|problem| matches!(problem.kind(), ProblemKind::InvalidImage { .. }))
        .map(|problem| problem.path().file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(
        invalid,
        [
            "libdamaged.dylib",
            "liboldphone.dylib",
            "libphone.dylib",
            "libtruncated.dylib"
        ]
    );
    assert_eq!(report.problems().len(), invalid.len());
}

#[test]
fn only_libraries_can_be_linked() {
    let files = Files::new();
    let tool = || executable().loads("@loader_path/image");
    for (kind, expected) in [
        (DYLIB, None),
        (PLUGIN, Some("linked as a library, but is a plug-in")),
        (EXECUTE, Some("linked as a library, but is an executable")),
    ] {
        files
            .image("tool", tool())
            .image("image", code(ARM64, kind));
        let expected = expected.map(|reason| format!("image (arm64): {reason}"));
        assert_eq!(files.problems(""), Vec::from_iter(expected));
        files.image("tool", executable().loads_weakly("@loader_path/image"));
        assert_eq!(files.problems(""), NONE);
    }

    // An image that is already loaded is found again, even if it is the executable.
    files
        .image("tool", executable())
        .image("image", code(ARM64, PLUGIN).loads("@executable_path/tool"));
    assert_eq!(files.problems(""), NONE);
}

#[test]
fn code_for_catalyst_only_does_not_load_into_a_macos_process() {
    let files = Files::new();
    let catalyst = |code: Code| code.built_for(CATALYST, 17, 0);
    let macos = |code: Code| code.built_for(MACOS, 14, 0);
    let tool = || executable().loads("@loader_path/lib.dylib");
    for (tool, library, loads) in [
        (macos(tool()), macos(library()), true),
        (macos(tool()), catalyst(library()), false),
        (macos(tool()), catalyst(macos(library())), true),
        (macos(catalyst(tool())), catalyst(library()), false),
        (catalyst(tool()), catalyst(library()), true),
        (catalyst(tool()), macos(library()), true),
    ] {
        files.image("tool", tool).image("lib.dylib", library);
        assert_eq!(files.problems("").is_empty(), loads);
    }
}

#[test]
fn an_incomplete_check_is_an_error() {
    let files = Files::new();
    let error = |path| files.check(path).run().unwrap_err().to_string();
    assert!(files.check("absent").run().is_err());
    files.write("empty/README", "text");
    assert!(error("empty").ends_with("empty: expected a macOS executable or library"));

    // A script as the main executable leaves the app unchecked.
    let main = "<key>CFBundleExecutable</key><string>App</string>";
    files
        .info("My.app", main)
        .image("My.app/Contents/Helpers/tool", executable());
    assert!(files.check("My.app").run().is_err());
    files.write("My.app/Contents/MacOS/App", "#!/bin/sh\n");
    assert!(error("My.app").ends_with("App: expected a macOS executable"));
    files.image("My.app/Contents/MacOS/App", executable());
    assert_eq!(files.problems("My.app"), NONE);

    files.info("My.app", &(main.to_owned() + &minimum("latest")));
    assert!(error("My.app").ends_with("expected a macOS version such as 14.0"));
    files.write("My.app/Contents/Info.plist", "not a property list");
    assert!(files.check("My.app").run().is_err());
}

#[cfg(feature = "cli")]
#[test]
fn the_command_reports_its_result_in_the_exit_code() {
    let files = Files::new();
    files.image("tool", executable().loads("/opt/lib.dylib"));
    let run = |arguments: &[&str]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_dyld-check"))
            .arg(files.path("tool"))
            .args(arguments)
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code().unwrap(),
            text(output.stdout),
            text(output.stderr),
        )
    };
    let external = "tool (arm64): needs /opt/lib.dylib, which is not included [external-library]\n";
    assert_eq!(
        run(&["--arch", "arm64"]),
        (1, external.into(), "1 problem in 1 image\n".into())
    );
    assert_eq!(
        run(&["--allow", "external-library"]),
        (0, "".into(), "0 problems in 1 image (1 allowed)\n".into())
    );
    let (code, output, _) = run(&["--allow", "external-library", "--arch", "x86_64"]);
    assert_eq!(code, 1);
    assert!(output.ends_with("[missing-architecture]\n"), "{output}");
    assert_eq!(run(&["--arch", "ppc"]).0, 2);
    assert_eq!(run(&["--allow", "everything"]).0, 2);
    files.write("tool", "text");
    assert_eq!(run(&[]).0, 2);
}
