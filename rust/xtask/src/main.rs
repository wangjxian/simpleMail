use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let include_ios = match args.as_slice() {
        [command] if command == "build-apple" => false,
        [command, flag] if command == "build-apple" && flag == "--ios" => true,
        _ => return Err("usage: cargo xtask build-apple [--ios]".into()),
    };
    if !cfg!(target_os = "macos") {
        return Err("build-apple requires macOS and Xcode".into());
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    env::set_current_dir(workspace)?;
    let target = workspace.join("target/apple");
    let scratch = target.join("build-apple");
    let package = workspace.join("../apple/Packages/SimpleMailCore");
    let macos = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
    let ios_device = ["aarch64-apple-ios"];
    let ios_simulator = ["aarch64-apple-ios-sim", "x86_64-apple-ios"];
    let mut platforms = vec![("macos", macos.as_slice())];
    if include_ios {
        platforms.extend([
            ("iphoneos", ios_device.as_slice()),
            ("iphonesimulator", ios_simulator.as_slice()),
        ]);
    }
    let targets = platforms
        .iter()
        .flat_map(|(_, targets)| targets.iter().copied());
    run(Command::new("rustup")
        .args(["target", "add"])
        .args(targets.clone()))?;
    for triple in targets {
        let cflags_key = format!("CFLAGS_{}", triple.replace('-', "_"));
        let mut build = Command::new("cargo");
        // Setting MACOSX_DEPLOYMENT_TARGET also affects host proc macros. Recent dyld
        // rejects the old linker layout they can get with a 26.0 minimum.
        build.env_remove("MACOSX_DEPLOYMENT_TARGET");
        // Keep the value stable across targets so Cargo can reuse host dependencies.
        build.env("IPHONEOS_DEPLOYMENT_TARGET", "18.0");
        if macos.contains(&triple) {
            let mut cflags = env::var(&cflags_key)
                .or_else(|_| env::var("CFLAGS"))
                .unwrap_or_default();
            cflags.push_str(" -mmacosx-version-min=26.0");
            build.env(&cflags_key, cflags);
        }
        run(build
            .args([
                "build",
                "--locked",
                "--release",
                "-p",
                "simplemail-ffi",
                "--target",
                triple,
                "--target-dir",
            ])
            .arg(&target))?;
    }
    let library = |triple: &str, extension: &str| {
        target
            .join(triple)
            .join("release")
            .join(format!("libsimplemail_ffi.{extension}"))
    };
    let host = if cfg!(target_arch = "aarch64") {
        macos[0]
    } else {
        macos[1]
    };
    let bindings = scratch.join("bindings");
    uniffi::generate_swift_bindings(uniffi::SwiftBindingsOptions {
        source: utf8(library(host, "dylib"))?.into(),
        out_dir: utf8(bindings.clone())?.into(),
        generate_swift_sources: true,
        generate_headers: true,
        generate_modulemap: true,
        module_name: Some("SimpleMailCoreFFI".into()),
        modulemap_filename: Some("module.modulemap".into()),
        metadata_no_deps: true,
        ..Default::default()
    })?;
    let headers = scratch.join("Headers");
    fs::create_dir_all(&headers)?;
    for name in ["SimpleMailCoreFFI.h", "module.modulemap"] {
        fs::copy(bindings.join(name), headers.join(name))?;
    }
    let bundle = "SimpleMailCoreFFI.xcframework";
    let built = scratch.join(bundle);
    if built.exists() {
        fs::remove_dir_all(&built)?;
    }
    let mut create = Command::new("xcodebuild");
    create.arg("-create-xcframework");
    for (platform, triples) in &platforms {
        let directory = scratch.join(platform);
        fs::create_dir_all(&directory)?;
        let archive = directory.join("libSimpleMailCoreFFI.a");
        run(Command::new("xcrun")
            .args(["lipo", "-create"])
            .args(triples.iter().map(|triple| library(triple, "a")))
            .arg("-output")
            .arg(&archive))?;
        let expected = if triples.len() == 1 {
            &["arm64"][..]
        } else {
            &["arm64", "x86_64"][..]
        };
        let archs = Command::new("xcrun")
            .args(["lipo", "-archs"])
            .arg(&archive)
            .output()?;
        let mut found: Vec<_> = std::str::from_utf8(&archs.stdout)?
            .split_whitespace()
            .collect();
        found.sort_unstable();
        if !archs.status.success() || found != expected {
            return Err(format!("expected {expected:?} for {platform}, found {found:?}").into());
        }
        create
            .arg("-library")
            .arg(archive)
            .arg("-headers")
            .arg(&headers);
    }
    run(create.arg("-output").arg(&built))?;
    let sources = package.join("Sources/SimpleMailCore");
    fs::create_dir_all(&sources)?;
    fs::copy(
        bindings.join("SimpleMailCore.swift"),
        sources.join("SimpleMailCore.swift"),
    )?;
    let previous = scratch.join("Previous.xcframework");
    if previous.exists() {
        fs::remove_dir_all(&previous)?;
    }
    let installed = package.join(bundle);
    if installed.exists() {
        fs::rename(&installed, &previous)?;
    }
    if let Err(error) = fs::rename(&built, &installed) {
        if previous.exists() {
            fs::rename(previous, &installed)?;
        }
        return Err(error.into());
    }
    println!(
        "Built SimpleMailCore for {} in {}",
        platforms
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", "),
        package.display()
    );
    Ok(())
}

fn utf8(path: PathBuf) -> Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| "Apple build paths must use UTF-8".into())
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?} failed with {status}").into())
    }
}
