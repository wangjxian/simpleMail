"""Manual signing and delivery with preconfigured identities and profiles."""

import argparse
import datetime
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent / "SimpleMail"
VERSION = ROOT / "App/Version.xcconfig"
MAC = "dev.wangjx.SimpleMail"
IOS = MAC + ".ios"


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def setting(name, pattern=r"[^\r\n]+"):
    value = os.environ.get(name, "").strip()
    require(re.fullmatch(pattern, value) and not value.startswith("-"), f"Missing or invalid {name}")
    return value


def version():
    values = dict(line.split(" = ", 1) for line in VERSION.read_text().splitlines() if " = " in line)
    marketing, build = values.get("MARKETING_VERSION", ""), values.get("CURRENT_PROJECT_VERSION", "")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", marketing), "Invalid MARKETING_VERSION")
    require(re.fullmatch(r"[1-9][0-9]*", build), "Invalid CURRENT_PROJECT_VERSION")
    return marketing, build


def run(*args):
    # Keep signing identities, profile details and upload diagnostics out of CI logs.
    result = subprocess.run(args, capture_output=True)
    task = " ".join(args[:3]) if args[0] == "xcrun" else args[0]
    require(result.returncode == 0, f"{task} failed (exit {result.returncode})")
    return result.stdout


def signature(app, team, identity, *arch):
    details = subprocess.run(["codesign", "-dv", "--verbose=4", *arch, app], capture_output=True)
    lines = details.stderr.decode().splitlines()
    authority = next((line[10:] for line in lines if line.startswith("Authority=")), "")
    require(details.returncode == 0 and f"TeamIdentifier={team}" in lines and
            authority.startswith(identity + ":"), "Wrong signing team or certificate type")
    signed = plistlib.loads(run("codesign", "-d", "--entitlements", "-", "--xml", *arch, app))
    return authority, lines, signed


def cloud_enabled():
    value = os.environ.get("SIMPLEMAIL_CLOUD", "NO")
    require(value in ("YES", "NO"), "Invalid SIMPLEMAIL_CLOUD")
    return value == "YES"


def push_enabled():
    value = os.environ.get("SIMPLEMAIL_PUSH", "NO")
    require(value in ("YES", "NO"), "Invalid SIMPLEMAIL_PUSH")
    return value == "YES"


def cloud_entitlements(bundle, team, environment):
    prefix = setting("IOS_APP_ID_PREFIX", "[A-Z0-9]{10}")
    app_id = prefix + "." + bundle
    return {
        ("com.apple.application-identifier" if bundle == MAC else "application-identifier"): app_id,
        "com.apple.developer.team-identifier": team,
        "com.apple.developer.icloud-container-identifiers": ["iCloud." + MAC],
        "com.apple.developer.icloud-services": ["CloudKit"],
        "com.apple.developer.icloud-container-environment": environment,
        "keychain-access-groups": [app_id, prefix + "." + MAC + ".shared"],
    }


def verify_mac_target(package, bundle, team, identity, versions, expected, integrated):
    root = package / "Contents"
    info = plistlib.loads((root / "Info.plist").read_bytes())
    require(info["CFBundleIdentifier"] == bundle and
            (info["CFBundleShortVersionString"], info["CFBundleVersion"]) == versions, "Unexpected Mac target")
    if integrated:
        profile = plistlib.loads(run("security", "cms", "-D", "-i", root / "embedded.provisionprofile"))
        grants = profile["Entitlements"]
        groups = "com.apple.security.application-groups"
        require(profile.get("ProvisionsAllDevices") and profile["TeamIdentifier"] == [team] and
                profile["ExpirationDate"] > datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None) and
                grants["com.apple.application-identifier"] == expected["com.apple.application-identifier"] and
                set(expected[groups]) <= set(grants[groups]), "Invalid Developer ID profile")
        if bundle == MAC:
            require("iCloud." + MAC in grants["com.apple.developer.icloud-container-identifiers"] and
                    "Production" in grants["com.apple.developer.icloud-container-environment"], "Invalid CloudKit profile")
    archs = run("lipo", "-archs", root / "MacOS" / info["CFBundleExecutable"]).split()
    require(set(archs) == {b"arm64", b"x86_64"}, "Expected a universal Mac executable")
    authorities = set()
    for arch in ("arm64", "x86_64"):
        authority, lines, signed = signature(package, team, identity, "--architecture", arch)
        authorities.add(authority)
        require(signed == expected, "Unexpected Mac Release entitlements")
        require(any("flags=" in line and "(runtime)" in line for line in lines), "Missing hardened runtime")
        if identity == "Developer ID Application":
            require(any(line.startswith("Timestamp=") and line[10:].strip() for line in lines),
                    "Missing secure timestamp")
    require(len(authorities) == 1, "Inconsistent Mac signing authorities")
    return authority


def verify(app, bundle, team, identity, versions, extensions=False):
    info = plistlib.loads((app / ("Contents/Info.plist" if bundle == MAC else "Info.plist")).read_bytes())
    require(info["CFBundleIdentifier"] == bundle and
            (info["CFBundleShortVersionString"], info["CFBundleVersion"]) == versions,
            "Unexpected bundle ID or version")
    cloud = cloud_entitlements(bundle, team, "Development" if identity == "Apple Development" else "Production") if cloud_enabled() else {}
    require((not cloud or info.get("SMCloudSigning") == "YES") and
            info.get("SMCloudContainer", "") == ("iCloud." + MAC if cloud else "") and
            info.get("SMCloudKeychainGroup", "") == (cloud["keychain-access-groups"][1] if cloud else ""),
            "Unexpected CloudKit configuration")
    plugins = app / "Contents/PlugIns"
    kinds = ("Share", "Unread") if extensions else ()
    require(set(app.rglob("*.appex")) == {plugins / f"SimpleMail{k}.appex" for k in kinds},
            "Unexpected app extensions")
    run("codesign", "--verify", "--deep", "--strict", "--all-architectures", app)
    if bundle == MAC:
        expected = plistlib.loads((ROOT / "App/SimpleMail.entitlements").read_bytes())
        expected.update(cloud)
        groups = "com.apple.security.application-groups"
        if extensions:
            expected[groups] = [f"group.{MAC}.{k.lower()}" for k in kinds]
        authority = verify_mac_target(app, bundle, team, identity, versions, expected, extensions)
        for kind in kinds:
            ext = plugins / f"SimpleMail{kind}.appex"
            extra = {"com.apple.security.app-sandbox": True, groups: [f"group.{MAC}.{kind.lower()}"],
                     "com.apple.application-identifier": cloud["com.apple.application-identifier"] + "." + kind,
                     "com.apple.developer.team-identifier": team}
            if kind == "Share":
                extra["com.apple.security.files.user-selected.read-only"] = True
            require(verify_mac_target(ext, MAC + "." + kind, team, identity, versions, extra, True) == authority,
                    "Extension signing identity differs")
        return authority
    else:
        manifest = app / "PrivacyInfo.xcprivacy"
        require(manifest.is_file() and plistlib.loads(manifest.read_bytes()) ==
                plistlib.loads((ROOT / "App/PrivacyInfo.xcprivacy").read_bytes()), "Invalid iOS privacy manifest")
        imports = run("nm", "-u", app / info["CFBundleExecutable"]).split()
        require(not set(imports).intersection({b"_statfs", b"_fstatfs", b"_statvfs", b"_fstatvfs"}),
                "Unexpected disk-space API. Rebuild iOS bindings and review privacy reasons")
        _, _, signed = signature(app, team, identity)
        require("com.apple.security.application-groups" not in signed and "com.apple.developer.mail-client" not in signed,
                "Unexpected integration entitlement in standard release")
        environment = "development" if identity == "Apple Development" else "production"
        expected = environment if push_enabled() else ""
        require(info.get("SMPushEnvironment", "") == expected and
                (signed.get("aps-environment") == expected if expected else "aps-environment" not in signed) and
                "com.apple.developer.aps-environment" not in signed, "Unexpected APNs configuration")
        app_id = setting("IOS_APP_ID_PREFIX", "[A-Z0-9]{10}") + "." + IOS
        require(signed.get("application-identifier") == app_id and
                signed.get("com.apple.developer.team-identifier") == team and
                signed.get("keychain-access-groups", [app_id]) == cloud.get("keychain-access-groups", [app_id]),
                "iOS identity mismatch")
        require(all(signed.get(key) == value for key, value in cloud.items()) and
                all(key in cloud for key in signed if key.startswith(("com.apple.developer.icloud-", "com.apple.developer.ubiquity-"))),
                "Unexpected iOS cloud entitlements")
        if identity == "Apple Distribution":
            require(not signed.get("get-task-allow") and signed.get("beta-reports-active") is True,
                    "Expected App Store distribution entitlements")


def notarize(package, target, profile, kind):
    keychain = os.environ.get("NOTARY_KEYCHAIN")
    options = ["--keychain", keychain] if keychain else []
    print(f"Submitting {package.name} for notarization", flush=True)
    result = json.loads(run("xcrun", "notarytool", "submit", package, "--keychain-profile", profile,
                            *options, "--wait", "--output-format", "json"))
    print("Notary status:", result.get("status"), "submission:", result.get("id"), flush=True)
    require(result.get("status") == "Accepted", "Notarization not accepted")
    run("xcrun", "stapler", "staple", target)
    run("xcrun", "stapler", "validate", target)
    options = ["--context", "context:primary-signature"] if kind == "open" else []
    run("spctl", "--assess", "--type", kind, *options, target)


def mac_label(label, marketing, distribute):
    label = label or marketing
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", label), "Invalid artifact label")
    if distribute or re.match(r"[vV]?[0-9]", label):
        require(label in (marketing, "v" + marketing), "Release tag must match Version.xcconfig")
    if distribute:
        return label
    return f"dev-{marketing}" if label in (marketing, "v" + marketing) else f"dev-{marketing}-{label}"


def mac(args, work, build, team, versions):
    distribute = args.mode == "mac-notarize"
    identity = "Developer ID Application" if distribute else "Apple Development"
    profile = setting("APPLE_NOTARY_PROFILE") if distribute else None
    label = mac_label(args.label, versions[0], distribute)
    flags = ["--timestamp"] if distribute else []
    keychain = os.environ.get("KEYCHAIN_PATH")
    if keychain:
        flags.extend(["--keychain", keychain])
    if args.extensions:
        for key in ("MAC_CLOUD_PROFILE", "MAC_SHARE_PROFILE", "MAC_UNREAD_PROFILE"):
            build.append(f"{key}={setting(key)}")
        build.extend(["CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO", "REGISTER_APP_GROUPS=YES"])
    else:
        profile_name = setting("MAC_CLOUD_PROFILE") if cloud_enabled() else ""
        build.append(f"PROVISIONING_PROFILE_SPECIFIER={profile_name}")
    run(*build, "-destination", "generic/platform=macOS", "ARCHS=arm64 x86_64", "ONLY_ACTIVE_ARCH=NO",
        f"CODE_SIGN_IDENTITY={identity}", "ENABLE_HARDENED_RUNTIME=YES",
        "OTHER_CODE_SIGN_FLAGS=" + shlex.join(flags), "build")
    app = work / "Build/Products/Release/SimpleMail.app"
    authority = verify(app, MAC, team, identity, versions, args.extensions)
    output = work / "packages"
    output.mkdir()
    stem = f"SimpleMail-{label}-macos-universal"
    dmg, archive = output / (stem + ".dmg"), output / (stem + ".zip")
    compress = ["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", app]
    if distribute:
        submission = work / "submit.zip"
        run(*compress, submission)
        notarize(submission, app, profile, "execute")
        run("codesign", "--verify", "--deep", "--strict", app)
    run(*compress, archive)
    staging = work / "staging"
    run("ditto", app, staging / "SimpleMail.app")
    (staging / "Applications").symlink_to("/Applications")
    run("hdiutil", "create", "-volname", "SimpleMail", "-srcfolder", staging, "-format", "UDZO", dmg)
    if distribute:
        run("codesign", "--sign", authority, *flags, dmg)
        run("codesign", "--verify", "--strict", dmg)
        notarize(dmg, dmg, profile, "open")
        run("codesign", "--verify", "--strict", dmg)
    sums = subprocess.check_output(["shasum", "-a", "256", dmg.name, archive.name], cwd=output)
    (output / "SHA256SUMS.txt").write_bytes(sums)
    output.rename(args.output)


def ios(args, work, build, team, versions):
    development = args.mode == "ios-development"
    identity = "Apple Development" if development else "Apple Distribution"
    profile = setting("IOS_DEVELOPMENT_PROFILE" if development else "IOS_DISTRIBUTION_PROFILE")
    setting("IOS_APP_ID_PREFIX", "[A-Z0-9]{10}")
    if args.mode == "testflight":
        key = setting("ASC_KEY_ID", "[A-Z0-9]{10}")
        issuer = setting("ASC_ISSUER_ID", r"(?i)[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
        directory = Path(setting("API_PRIVATE_KEYS_DIR")).resolve()
        key_file = directory / f"AuthKey_{key}.p8"
        require(key_file.is_file() and key_file.stat().st_size > 0, "Missing App Store Connect API key")
    build.extend(["-destination", "generic/platform=iOS", f"CODE_SIGN_IDENTITY={identity}",
                  f"PROVISIONING_PROFILE_SPECIFIER={profile}"])
    if development:
        run(*build, "build")
        app = work / "Build/Products/Release-iphoneos/SimpleMail-iOS.app"
        verify(app, IOS, team, identity, versions)
        run("ditto", app, args.output / app.name)
        return
    delivery = work / "delivery"
    delivery.mkdir()
    archive = delivery / "SimpleMail.xcarchive"
    run(*build, "-archivePath", archive, "archive")
    verify(archive / "Products/Applications/SimpleMail-iOS.app", IOS, team, identity, versions)
    options = work / "ExportOptions.plist"
    options.write_bytes(plistlib.dumps(dict(
        **({"iCloudContainerEnvironment": "Production"} if cloud_enabled() else {}),
        method="app-store-connect", destination="export", teamID=team, signingStyle="manual",
        signingCertificate=identity, provisioningProfiles={IOS: profile}, manageAppVersionAndBuildNumber=False,
    )))
    export = delivery / "export"
    run("xcodebuild", "-exportArchive", "-archivePath", archive, "-exportPath", export,
        "-exportOptionsPlist", options)
    packages = list(export.glob("*.ipa"))
    require(len(packages) == 1, "Expected one exported IPA")
    ipa = packages[0]
    require(ipa.is_file() and not ipa.is_symlink() and ipa.stat().st_size > 0, "Empty or invalid IPA")
    run("ditto", "-x", "-k", ipa, work / "check")
    verify(work / "check/Payload/SimpleMail-iOS.app", IOS, team, identity, versions)
    delivery.rename(args.output)
    if args.mode == "testflight":
        run("xcrun", "altool", "--upload-package", args.output / "export" / ipa.name,
            "--api-key", key, "--api-issuer", issuer, "--p8-file-path", key_file, "--wait")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["mac-build", "mac-notarize", "ios-development", "ios-export",
                                         "testflight", "next-build"])
    parser.add_argument("--output", type=Path, default=Path("dist"))
    parser.add_argument("--extensions", action="store_true", help="Include Mac Share and Unread with CloudKit")
    parser.add_argument("--label", help="Mac artifact label")
    args = parser.parse_args()
    versions = version()
    require(not args.extensions or (args.mode == "mac-notarize" and cloud_enabled()),
            "Extensions require mac-notarize and SIMPLEMAIL_CLOUD=YES")
    if args.mode == "next-build":
        number = int(versions[1]) + 1
        VERSION.write_text(VERSION.read_text().replace(f"CURRENT_PROJECT_VERSION = {versions[1]}",
                                                      f"CURRENT_PROJECT_VERSION = {number}"))
        print(number)
        return
    team = setting("APPLE_TEAM_ID", "[A-Z0-9]{10}")
    args.output = args.output.absolute()
    require(not args.output.exists() and not args.output.is_symlink(), "Choose a new output path")
    is_mac = args.mode.startswith("mac-")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temp:
        work = Path(temp)
        project = ROOT / "SimpleMail.xcodeproj"
        if args.extensions:
            run(sys.executable, "-B", ROOT.parent / "prepare-integrations.py", "--developer-id")
            project = ROOT / "SimpleMailDistribution.xcodeproj"
        build = ["xcodebuild", "-project", project,
                 "-scheme", "SimpleMail" if is_mac else "SimpleMail-iOS", "-configuration", "Release",
                 "-derivedDataPath", work, "CODE_SIGN_STYLE=Manual", f"DEVELOPMENT_TEAM={team}"]
        if cloud_enabled():
            prefix = setting("IOS_APP_ID_PREFIX", "[A-Z0-9]{10}")
            environment = "Development" if args.mode in ("mac-build", "ios-development") else "Production"
            build.extend(["SIMPLEMAIL_CLOUD=YES", f"SM_APP_PREFIX={prefix}", f"SM_CLOUD_ENVIRONMENT={environment}"])
        if not is_mac and push_enabled():
            environment = "development" if args.mode == "ios-development" else "production"
            build.extend(["SIMPLEMAIL_PUSH=YES", f"SM_PUSH_ENVIRONMENT={environment}"])
        (mac if is_mac else ios)(args, work, build, team, versions)
    print(f"{args.mode} complete: {versions[0]} ({versions[1]})")


if __name__ == "__main__":
    main()
