use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    if env::args().skip(1).collect::<Vec<_>>() != ["build-apple"] {
        return Err("usage: cargo xtask build-apple".into());
    }
    if !cfg!(target_os = "macos") {
        return Err("build-apple requires macOS and Xcode".into());
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    env::set_current_dir(workspace)?;
    let target = workspace.join("target/apple");
    let scratch = target.join("build-apple");
    let package = workspace.join("../apple/Packages/SimpleMailCore");
    let targets = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
    run(Command::new("rustup").args(["target", "add"]).args(targets))?;
    for triple in targets {
        let cflags_key = format!("CFLAGS_{}", triple.replace('-', "_"));
        let mut cflags = env::var(&cflags_key)
            .or_else(|_| env::var("CFLAGS"))
            .unwrap_or_default();
        cflags.push_str(" -mmacosx-version-min=26.0");
        // Setting MACOSX_DEPLOYMENT_TARGET also affects host proc macros. Recent dyld
        // rejects the old linker layout they can get with a 26.0 minimum.
        run(Command::new("cargo")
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
            .arg(&target)
            .env(&cflags_key, cflags)
            .env_remove("MACOSX_DEPLOYMENT_TARGET"))?;
    }
    let library = |triple: &str, extension: &str| {
        target
            .join(triple)
            .join("release")
            .join(format!("libsimplemail_ffi.{extension}"))
    };
    let host = if cfg!(target_arch = "aarch64") {
        targets[0]
    } else {
        targets[1]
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
    let universal = scratch.join("libSimpleMailCoreFFI.a");
    run(Command::new("xcrun")
        .args(["lipo", "-create"])
        .arg(library(targets[0], "a"))
        .arg(library(targets[1], "a"))
        .arg("-output")
        .arg(&universal))?;
    let archs = Command::new("xcrun")
        .args(["lipo", "-archs"])
        .arg(&universal)
        .output()?;
    let mut archs_found: Vec<_> = std::str::from_utf8(&archs.stdout)?
        .split_whitespace()
        .collect();
    archs_found.sort_unstable();
    if !archs.status.success() || archs_found != ["arm64", "x86_64"] {
        return Err("expected both arm64 and x86_64 in the macOS archive".into());
    }
    let bundle = "SimpleMailCoreFFI.xcframework";
    let built = scratch.join(bundle);
    if built.exists() {
        fs::remove_dir_all(&built)?;
    }
    run(Command::new("xcodebuild")
        .args(["-create-xcframework", "-library"])
        .arg(&universal)
        .arg("-headers")
        .arg(&headers)
        .arg("-output")
        .arg(&built))?;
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
        "Built macOS arm64 + x86_64 SimpleMailCore in {}",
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
