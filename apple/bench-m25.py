#!/usr/bin/env python3
"""Measure M2.5 on macOS using signed Debug/Release products in apple/DerivedData.

Run from the checkout with python3 apple/bench-m25.py. The baseline is rebuilt
from Git in a temporary directory. No installed app or existing mailbox is used.
"""

import argparse
from contextlib import contextmanager
import ctypes
from functools import lru_cache
import hashlib
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid


ROOT = Path(__file__).resolve().parents[1]
BASE = "8f1f4b7"
PRODUCTS = Path("apple/DerivedData/Build/Products/Release")
ARCHIVE = Path("apple/Packages/SimpleMailCore/SimpleMailCoreFFI.xcframework/macos-arm64_x86_64")
APP = PRODUCTS / "SimpleMail.app"
EXECUTABLE = Path("Contents/MacOS/SimpleMail")
PREFIX = "dev.wangjx.SimpleMail.m25."
LSREGISTER = ("/System/Library/Frameworks/CoreServices.framework/Frameworks/"
              "LaunchServices.framework/Support/lsregister")
SWITCH_SAMPLES = (1, *range(5, 51, 5))


def run(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, stderr=subprocess.STDOUT, text=True)


def wait_for(check, label, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.05)
    raise RuntimeError(f"timed out waiting for {label}")


def rust_benchmarks():
    cargo = ("cargo", "test", "--manifest-path", "rust/Cargo.toml", "--locked")
    for profile, args in (
        ("Release", ("--release", "-p", "simplemail-core", "store::m25_tests")),
        ("Debug", ("--workspace",)),
    ):
        result = run(*cargo, *args, "--", "--nocapture")
        metrics = [line for line in result.splitlines() if line.startswith(("70k ", "WAL "))]
        print(f"\n{profile} Rust", *metrics, sep="\n", flush=True)
        print("\n".join(line for line in result.splitlines() if line.startswith("test result:")), flush=True)
        if len(metrics) != 20 or not any(line.startswith("WAL clean drop") and "None after" in line
                                        for line in metrics):
            raise SystemExit(f"Incomplete {profile} Rust benchmark or WAL cleanup: {metrics}")
        # This test propagates every SQLite error and asserts it completed 200 reads.
        if not re.search(r"^test store::m25_tests::wal_readers_stay_responsive_during_two_thousand_writes \.\.\. ok$",
                         result, re.M):
            raise SystemExit(f"{profile} concurrent-read test did not pass")
        for line in metrics:
            if "VM steps" in line and any("SCAN " in item and "USING " not in item for item in line.split(" | ")):
                raise SystemExit(f"Unexpected full table scan: {line}")


def export_baseline(tree, scratch, *paths):
    names = run("git", "ls-tree", "-r", "--name-only", BASE, "--", *paths).splitlines()
    if any(Path(name).name == ".env.local" for name in names):
        raise SystemExit("Refusing to export a baseline containing .env.local")
    with (scratch / "baseline.tar").open("wb") as archive:
        subprocess.run(("git", "archive", BASE, *paths), cwd=ROOT, stdout=archive, check=True)
    with tarfile.open(scratch / "baseline.tar") as archive:
        members = archive.getmembers()
        if any(not (entry.isfile() or entry.isdir()) or Path(entry.name).is_absolute()
               or ".." in Path(entry.name).parts for entry in members):
            raise SystemExit("Refusing to extract an unsafe baseline archive")
        if hasattr(tarfile, "data_filter"):
            archive.extractall(tree, members=members, filter="data")
        else:
            # shortcut: Apple Python 3.9 has no data filter, remove this fallback when it ships one.
            archive.extractall(tree, members=members)
    (scratch / "baseline.tar").unlink()


def build_baseline(tree, scratch, team):
    export_baseline(tree, scratch, ".cargo", "rust", "apple")
    print("Building signed baseline", flush=True)
    run("cargo", "xtask", "build-apple", cwd=tree)
    result = run("xcodebuild", "-project", "apple/SimpleMail/SimpleMail.xcodeproj", "-scheme", "SimpleMail",
                 "-configuration", "Release", "-destination", "generic/platform=macOS", "-derivedDataPath",
                 "apple/DerivedData", "ARCHS=arm64 x86_64", "ONLY_ACTIVE_ARCH=NO", f"DEVELOPMENT_TEAM={team}",
                 "build", cwd=tree)
    if "** BUILD SUCCEEDED **" not in result:
        raise SystemExit(f"Baseline Xcode build did not report success: {result}")


def baseline_rust(tree):
    source = tree / "rust/crates/simplemail-core/src"
    shutil.copyfile(ROOT / "apple/tests/M25Baseline.rs", source / "m25_baseline.rs")
    with (source / "store.rs").open("a") as store:
        store.write('\n#[cfg(test)]\n#[path = "m25_baseline.rs"]\nmod m25_baseline;\n')
    for profile, args in (("Release", ("--release",)), ("Debug", ())):
        result = run("cargo", "test", "--manifest-path", "rust/Cargo.toml", "--locked", *args,
                     "-p", "simplemail-core", "store::m25_baseline", "--", "--nocapture", cwd=tree)
        lines = [line for line in result.splitlines() if line.startswith(("Baseline ", "test result:"))]
        print(f"\n{BASE} {profile} Rust", *lines, sep="\n", flush=True)
        if len([line for line in lines if line.startswith("Baseline 70k ")]) != 18:
            raise SystemExit(f"Incomplete {profile} baseline benchmark: {lines}")


def process_rows():
    return [line.strip().split(maxsplit=1) for line in run("ps", "-axo", "pid=,comm=").splitlines()]


@lru_cache(maxsize=1)
def responsible_pid():
    try:
        spi = ctypes.CDLL(None).responsibility_get_pid_responsible_for_pid
    except AttributeError as error:
        raise RuntimeError("macOS process responsibility SPI is unavailable") from error
    spi.argtypes = (ctypes.c_int,)
    spi.restype = ctypes.c_int
    return spi


def webkit_pids(owner, name="com.apple.WebKit."):
    # XPC services are children of launchd. Use macOS responsibility attribution.
    responsible = responsible_pid()
    return sorted(int(pid) for pid, command in process_rows()
                  if Path(command).name.startswith(name) and responsible(int(pid)) == owner)


def footprint(pid, *, dirty_categories=False):
    result = run("footprint", "-f", "bytes", "-p", str(pid))
    physical = re.search(r"phys_footprint:\s+(\d+) B", result)
    totals = re.search(r"^\s*(\d+) B\s+(\d+) B\s+\d+ B\s+\d+\s+TOTAL$", result, re.M)
    if not physical or not totals:
        raise RuntimeError(result)
    details = []
    if dirty_categories:
        rows = re.findall(r"^\s*(\d+) B\s+\d+ B\s+\d+ B\s+\d+\s+(\S[^\n]*?) *$", result, re.M)
        top = sorted(((int(size), name) for size, name in rows if int(size) and name != "TOTAL"),
                     reverse=True)[:10]
        if not top:
            raise SystemExit(f"No Dirty footprint categories found for PID {pid}: {result}")
        details = [f"  PID {pid} Dirty [{name}]: {size} B" for size, name in top]
        remaining = int(totals[1]) - sum(size for size, _ in top)
        if remaining < 0:
            raise SystemExit(f"Dirty footprint categories exceed the total for PID {pid}: {result}")
        details.append(f"  PID {pid} Dirty [Other]: {remaining} B")
    return int(physical[1]), f"phys={physical[1]} B, dirty={totals[1]} B, clean={totals[2]} B", details


def console_lock():
    console = plistlib.loads(subprocess.check_output(("ioreg", "-a", "-n", "Root", "-d1")))
    for session in console.get("IOConsoleUsers", []):
        if session.get("kCGSSessionOnConsoleKey") and session.get("kCGSSessionUserIDKey") == os.getuid():
            return bool(session.get("CGSSessionScreenIsLocked", False))
    return None


def terminate(pid):
    run("osascript", "-l", "JavaScript", "-e", "ObjC.import('AppKit'); "
        f"$.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}).terminate")


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def compile_probe(tree, scratch, bundle, baseline):
    target = tree / "apple/SimpleMail"
    app_source = target / "App/SimpleMailApp.swift"
    text = app_source.read_text()
    init_anchor = "    @FocusedValue(\\.sendCompose) private var sendCompose\n"
    appear_anchor = ".background(WindowActions(store: store))"
    if text.count(init_anchor) != 1 or text.count(appear_anchor) != 1:
        raise SystemExit(f"Cannot locate unique Swift probe anchors in {app_source}")
    probe_main = scratch / "SimpleMailApp.swift"
    probe_main.write_text(text.replace(init_anchor, init_anchor + "\n    init() { M25Probe.seed() }\n")
                         .replace(appear_anchor, appear_anchor + "\n                .onAppear { M25Probe.start(store) }"))
    sources = sorted(
        path for path in target.rglob("*.swift")
        if path != app_source and path.name != "SimpleMailiOSApp.swift"
        and not {"iOS", "Extensions"}.intersection(path.relative_to(target).parts)
    )
    resources = bundle / "Contents/Resources"
    resources.mkdir(exist_ok=True)
    for schema in ("schema.sql", "schema_m23.sql"):
        shutil.copyfile(tree / "rust/crates/simplemail-core/src" / schema, resources / schema)
    products = tree / PRODUCTS
    arch = run("uname", "-m").strip()
    run("xcrun", "swiftc", "-O", "-whole-module-optimization", "-swift-version", "6", "-strict-concurrency=complete",
        "-warnings-as-errors", "-target", f"{arch}-apple-macosx26.0", "-module-name", "SimpleMail", "-I", products,
        "-I", tree / ARCHIVE / "Headers", *(["-D", "M25_BASELINE"] if baseline else []),
        *sources, probe_main, ROOT / "apple/tests/M25Probe.swift", products / "SimpleMailCore.o",
        tree / ARCHIVE / "libSimpleMailCoreFFI.a", "-o", bundle / EXECUTABLE)


@contextmanager
def launch(tree, scratch, identity, *, probe=False, baseline=False):
    with tempfile.TemporaryDirectory(dir=scratch) as folder:
        folder = Path(folder).resolve()
        bundle = folder / "SimpleMail.app"
        shutil.copytree(tree / APP, bundle, symlinks=True)
        info = bundle / "Contents/Info.plist"
        metadata = plistlib.loads(info.read_bytes())
        bundle_id = PREFIX + uuid.uuid4().hex
        metadata["CFBundleIdentifier"] = bundle_id
        info.write_bytes(plistlib.dumps(metadata))
        if probe:
            compile_probe(tree, folder, bundle, baseline)
        run("codesign", "--force", "--sign", identity, "--options", "runtime", "--entitlements",
            tree / "apple/SimpleMail/App/SimpleMail.entitlements", bundle)
        run("codesign", "--verify", "--deep", "--strict", bundle)
        container = Path.home() / "Library/Containers" / bundle_id
        scripts = Path.home() / "Library/Application Scripts" / bundle_id
        cache = Path(run("getconf", "DARWIN_USER_CACHE_DIR").strip()) / bundle_id
        artifacts = (container, scripts, cache)
        for path in artifacts:
            if os.path.lexists(path):
                raise SystemExit(f"Benchmark bundle path already exists: {path}")
        pid = None
        executable = str(bundle / EXECUTABLE)

        def launched_pid():
            return next((int(p) for p, name in process_rows() if name == executable), None)

        try:
            run("open", "-n", bundle, "--args", "-ApplePersistenceIgnoreState", "YES")
            pid = wait_for(launched_pid, "isolated SimpleMail launch")
            support = container / "Data/Library/Application Support/dev.wangjx.SimpleMail"
            yield pid, support
        finally:
            active_error = sys.exc_info()[0] is not None
            cleanup_errors = []
            try:
                pid = pid or launched_pid()
                if pid:
                    stop_app(pid)
            except Exception as error:
                cleanup_errors.append(f"Stopping {bundle_id}: {error}")
            try:
                run(LSREGISTER, "-u", bundle)
            except (OSError, subprocess.CalledProcessError) as error:
                cleanup_errors.append(f"Unregistering {bundle_id}: {error}")
            for path in artifacts:
                try:
                    if os.path.lexists(path):
                        shutil.rmtree(path)
                    if os.path.lexists(path):
                        cleanup_errors.append(f"Artifact remains: {path}")
                except OSError as error:
                    cleanup_errors.append(f"Removing {path}: {error}")
            if cleanup_errors:
                message = "Benchmark cleanup failed:\n" + "\n".join(cleanup_errors)
                if not active_error:
                    raise SystemExit(message)
                print(message, file=sys.stderr, flush=True)
            else:
                print(f"Cleanup: unregistered {bundle_id} and removed its sandbox, scripts and user cache", flush=True)


def stop_app(pid):
    processes = [pid, *webkit_pids(pid)]
    if alive(pid):
        try:
            terminate(pid)
        except subprocess.CalledProcessError as error:
            print(f"AppKit quit unavailable: {error.output.strip()}", flush=True)
    try:
        wait_for(lambda: not any(map(alive, processes)), "app and WebKit exit", 12)
    except RuntimeError:
        for leftover in processes:
            try:
                os.kill(leftover, signal.SIGTERM)
                print(f"Cleanup required SIGTERM for PID {leftover}", flush=True)
            except ProcessLookupError:
                pass
        wait_for(lambda: not any(map(alive, processes)), "forced cleanup", 5)


def real_app(tree, scratch, identity, expected_workers, locked):
    with launch(tree, scratch, identity) as (pid, support):
        wait_for(lambda: (support / "mail.db").exists(), "empty isolated database")
        time.sleep(10)
        _, breakdown, details = footprint(pid, dirty_categories=True)
        print(f"Real app 10 s idle: {breakdown}", *details, sep="\n", flush=True)
        run("sample", str(pid), "1", "-file", scratch / "sample.txt")
        sample = (scratch / "sample.txt").read_text()
        threads = [line for line in sample.splitlines() if re.match(r"^\s*\d+ Thread_", line)]
        runtime = [line for line in threads if "simplemail-runtime" in line]
        print(f"sample: {len(runtime)} idle threads named simplemail-runtime, expected {expected_workers} "
              "(idle blocking threads on M2.5 expire after 15 s)", flush=True)
        if len(runtime) != expected_workers:
            raise SystemExit(f"Expected {expected_workers} threads named simplemail-runtime at 10 s, "
                             f"found {len(runtime)}: {runtime}")
        if locked is not False:
            print("Real window close: foreground console unavailable", flush=True)
            return
        script = ('tell application "System Events" to tell (first application process whose unix id is '
                  f'{pid}) to click (first button of window 1 whose subrole is "AXCloseButton")')
        try:
            run("osascript", "-e", script)
        except subprocess.CalledProcessError as error:
            print(f"Real window close unavailable: {error.output.strip()}", flush=True)
            return
        time.sleep(10)
        _, breakdown, details = footprint(pid, dirty_categories=True)
        pids = webkit_pids(pid, "com.apple.WebKit.WebContent")
        print(f"Real app tray 10 s: {breakdown}, WebContent={pids}", *details, sep="\n", flush=True)


def probe_app(tree, scratch, identity, baseline):
    with launch(tree, scratch, identity, probe=True, baseline=baseline) as (pid, support):
        progress = support / "m25-progress"
        ack = support / "m25-continue"
        counts = []
        history_counts = []
        seen = set()
        switches = set()
        tray_bytes = tray_count = None
        for step in range(1, 53 if baseline else 54):
            def reached():
                value = progress.read_text() if progress.exists() else ""
                if value.startswith("error ") or not alive(pid):
                    raise RuntimeError(f"probe exited at step {step}: {value}")
                return value if value.partition(" ")[0] == str(step) else None

            checkpoint = wait_for(reached, f"probe step {step}", 35)
            pids = webkit_pids(pid, "com.apple.WebKit.WebContent")
            seen.update(pids)
            if step <= 50:
                counts.append(len(pids))
                switches.update(pids)
                history_counts.append(int(checkpoint.partition("back=")[2]))
            if step in (*SWITCH_SAMPLES, 51, 52):
                label = {51: "tray 10 s", 52: "reopen"}.get(step, f"switch #{step}")
                size, breakdown, details = footprint(pid, dirty_categories=(step == 51))
                history = f", WebKit back entries={history_counts[-1]}" if step <= 50 else ""
                print(f"Probe {label}: host {breakdown}, WebContent count={len(pids)} {pids}{history}",
                      *details, sep="\n", flush=True)
                for web_pid in pids:
                    _, breakdown, details = footprint(web_pid, dirty_categories=step in SWITCH_SAMPLES)
                    print(f"  WebContent {web_pid}: {breakdown}", *details, sep="\n", flush=True)
                if step == 51:
                    tray_bytes, tray_count = size, len(pids)
            ack.write_text(str(step))
        wait_for(lambda: not alive(pid), "probe clean shutdown")
        status = progress.read_text()
        if status != "done":
            raise SystemExit(f"Probe shut down without completing: {status}")
        wait_for(lambda: not any(map(alive, seen)), "probe WebContent cleanup")
        restored = "baseline window reopen checked" if baseline else "state restore checked"
        print(f"Probe switches: WebContent min={min(counts)}, max={max(counts)}, distinct PIDs={len(switches)}; "
              f"{restored}", flush=True)
        if not baseline:
            print("Quick Look programmatic check: fixture loaded, panel hidden and ownership cleared on dismiss",
                  flush=True)
            print(f"M2.5 targets: same WebContent PID at all rendered checkpoints="
                  f"{min(counts) == max(counts) == len(switches) == 1}, "
                  f"tray WebContent=0: {tray_count == 0}, tray ≤25 MB: {tray_bytes <= 25_000_000}", flush=True)
        print(f"WebKit back entries across all 50 switches: {min(history_counts)}–{max(history_counts)}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-dir", type=Path, help="reuse a previously built 8f1f4b7 tree")
    parser.add_argument("--runtime-only", action="store_true", help="skip Rust tests during a runtime recheck")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="simplemail-m25-bench-") as folder:
        scratch = Path(folder).resolve()
        signed = ROOT / APP
        run("codesign", "--verify", "--deep", "--strict", signed)
        certificate = scratch / "cert"
        run("codesign", "-d", f"--extract-certificates={certificate}", signed)
        identity = hashlib.sha1((scratch / "cert0").read_bytes()).hexdigest()
        team = re.search(r"^TeamIdentifier=(\w+)$", run("codesign", "-dvv", signed), re.M)[1]
        base = args.baseline_dir.resolve() if args.baseline_dir else scratch / "baseline"
        if not args.baseline_dir:
            build_baseline(base, scratch, team)
        if not args.runtime_only:
            baseline_test_tree = base
            if args.baseline_dir:
                baseline_test_tree = scratch / "baseline-rust"
                export_baseline(baseline_test_tree, scratch, ".cargo", "rust")
            baseline_rust(baseline_test_tree)
            rust_benchmarks()
        locked = console_lock()
        print(f"CGSSessionScreenIsLocked={locked}", flush=True)
        for tree, label, expected_workers in ((base, BASE, 10), (ROOT, "M2.5", 2)):
            archive = tree / ARCHIVE / "libSimpleMailCoreFFI.a"
            binary = tree / APP / EXECUTABLE
            for path in (archive, binary):
                if set(run("lipo", "-archs", path).split()) != {"arm64", "x86_64"}:
                    raise SystemExit(f"Expected a universal arm64/x86_64 artifact: {path}")
            print(f"\n{label}: universal archive={archive.stat().st_size} B, Release app={binary.stat().st_size} B",
                  flush=True)
            real_app(tree, scratch, identity, expected_workers, locked)
            probe_app(tree, scratch, identity, baseline=tree == base)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(f"{error}\n{error.output}") from error
