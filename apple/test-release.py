"""Offline delivery checks. Every process, including codesign and xcrun, is a stub."""

from hashlib import sha256
import datetime
import json
import os
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import release
import release_ci


class Delivery(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.out = self.root / "dist"
        self.calls = []
        self.status = b'{"status":"Accepted"}'
        self.archs = b"x86_64 arm64\n"
        self.failure = None
        self.bad_slice = None
        self.ios_problem = None
        self.team = "TESTTEAM01"
        self.prefix = "TESTPREF01"
        self.env = dict(APPLE_TEAM_ID=self.team, IOS_APP_ID_PREFIX=self.prefix,
                        IOS_DEVELOPMENT_PROFILE="local", IOS_DISTRIBUTION_PROFILE="store",
                        APPLE_NOTARY_PROFILE="test", ASC_KEY_ID="TESTKEY001",
                        ASC_ISSUER_ID="00000000-0000-0000-0000-000000000000",
                        API_PRIVATE_KEYS_DIR=str(self.root))
        (self.root / "AuthKey_TESTKEY001.p8").write_text("fixture")

    def invoke(self, mode, *args):
        with patch.dict(os.environ, self.env, clear=True), patch("subprocess.run", self.process), patch("builtins.print"), \
                patch("sys.argv", ["release.py", mode, "--output", str(self.out), *args]):
            release.main()

    def app(self, path):
        path.mkdir(parents=True)
        version, build = release.version()
        (path / "Info.plist").write_bytes(plistlib.dumps(dict(
            SMCloudSigning="YES",
            SMPushEnvironment=getattr(self, "push", ""),
            SMCloudContainer="iCloud." + release.MAC if release.cloud_enabled() else "",
            SMCloudKeychainGroup=self.prefix + "." + release.MAC + ".shared" if release.cloud_enabled() else "",
            CFBundleIdentifier=self.bundle, CFBundleShortVersionString=version, CFBundleVersion=build,
            CFBundleExecutable="SimpleMail-iOS")))
        if self.bundle == release.IOS and self.ios_problem != "archive":
            (path / "PrivacyInfo.xcprivacy").write_bytes((release.ROOT / "App/PrivacyInfo.xcprivacy").read_bytes())

    def process(self, command, **kwargs):
        cmd = list(map(str, command))
        self.calls.append(cmd)
        self.assertNotIn("-allowProvisioningUpdates", cmd)
        out = err = b""
        if cmd[:2] == ["xcodebuild", "-project"]:
            self.assertIn("CODE_SIGN_STYLE=Manual", cmd)
            self.identity = next(a.split("=")[1] for a in cmd if a.startswith("CODE_SIGN_IDENTITY="))
            products = Path(cmd[cmd.index("-derivedDataPath") + 1]) / "Build/Products"
            if "SimpleMail" in cmd:
                self.bundle = release.MAC
                self.app(products / "Release/SimpleMail.app/Contents")
            else:
                self.bundle = release.IOS
                self.push = next((a.split("=")[1] for a in cmd if a.startswith("SM_PUSH_ENVIRONMENT=")), "")
                if "archive" in cmd:
                    self.app(Path(cmd[cmd.index("-archivePath") + 1]) / "Products/Applications/SimpleMail-iOS.app")
                else:
                    self.app(products / "Release-iphoneos/SimpleMail-iOS.app")
        elif cmd[:2] == ["xcodebuild", "-exportArchive"]:
            options = plistlib.loads(Path(cmd[-1]).read_bytes())
            self.assertEqual(options["destination"], "export")
            self.assertEqual(options["method"], "app-store-connect")
            self.assertFalse(options["manageAppVersionAndBuildNumber"])
            self.assertEqual(options["provisioningProfiles"], {release.IOS: "store"})
            export = Path(cmd[cmd.index("-exportPath") + 1])
            export.mkdir()
            ipa = export / "App.ipa"
            if self.ios_problem == "empty":
                ipa.touch()
            else:
                app = Path(cmd[cmd.index("-archivePath") + 1]) / "Products/Applications/SimpleMail-iOS.app"
                with zipfile.ZipFile(ipa, "w") as package:
                    for file in app.iterdir():
                        if self.ios_problem != "ipa" or file.name != "PrivacyInfo.xcprivacy":
                            package.write(file, f"Payload/SimpleMail-iOS.app/{file.name}")
        elif cmd[:2] == ["codesign", "-dv"]:
            err = f"Authority={self.identity}: Fixture\nTeamIdentifier={self.team}\nflags=0x10000(runtime)\nTimestamp=test".encode()
            if "x86_64" in cmd and self.bad_slice:
                err = err.replace(self.bad_slice, b"invalid")
        elif cmd[:2] == ["codesign", "-d"]:
            if self.bundle == release.MAC:
                out = (release.ROOT / "App/SimpleMail.entitlements").read_bytes()
                if "x86_64" in cmd and self.bad_slice == b"entitlements":
                    out = plistlib.dumps({"com.apple.security.get-task-allow": True})
            else:
                out = plistlib.dumps({"application-identifier": self.prefix + "." + release.IOS,
                                      "com.apple.developer.team-identifier": self.team, "beta-reports-active": True})
            if release.cloud_enabled():
                template = "Cloud.entitlements" if self.bundle == release.MAC else "Cloud-iOS.entitlements"
                xml = (release.ROOT / "App" / template).read_text()
                for key, value in {
                    "SM_CLOUD_CONTAINER": "iCloud." + release.MAC,
                    "SM_CLOUD_ENVIRONMENT": "Development" if self.identity == "Apple Development" else "Production",
                    "AppIdentifierPrefix": self.prefix + ".", "PRODUCT_BUNDLE_IDENTIFIER": self.bundle,
                    "DEVELOPMENT_TEAM": self.team, "SM_CLOUD_GROUP": self.prefix + "." + release.MAC + ".shared",
                }.items():
                    xml = xml.replace("$(" + key + ")", value)
                signed = {**plistlib.loads(out), **plistlib.loads(xml.encode())}
                if self.ios_problem:
                    signed[self.ios_problem] = ["wrong"]
                out = plistlib.dumps(signed)
            if self.bundle == release.IOS and (self.push or self.ios_problem == "unexpected-push"):
                template = "CloudPush-iOS.entitlements" if release.cloud_enabled() else "Push-iOS.entitlements"
                xml = (release.ROOT / "App" / template).read_text()
                aps = plistlib.loads(xml.replace("$(SM_PUSH_ENVIRONMENT)", self.push).encode())
                self.assertEqual(set(aps) - {"aps-environment"}, set(plistlib.loads(
                    (release.ROOT / "App/Cloud-iOS.entitlements").read_bytes())) if release.cloud_enabled() else set())
                signed = plistlib.loads(out)
                signed["aps-environment"] = "wrong" if self.ios_problem else aps["aps-environment"]
                out = plistlib.dumps(signed)
        elif cmd[:2] == ["lipo", "-archs"]:
            out = self.archs
        elif cmd[:2] == ["xcrun", "notarytool"]:
            out = self.status
        elif cmd[:2] == ["ditto", "-x"]:
            with zipfile.ZipFile(cmd[-2]) as package:
                package.extractall(cmd[-1])
        elif cmd[0] == "nm" and self.ios_problem == "bundled":
            out = b"_fstatfs\n"
        elif cmd[:3] == ["xcrun", "altool", "--upload-package"]:
            self.assertEqual(Path(cmd[3]), self.out / "export/App.ipa")
            self.assertEqual(Path(cmd[cmd.index("--p8-file-path") + 1]), self.root.resolve() / "AuthKey_TESTKEY001.p8")
            self.assertTrue(Path(cmd[3]).stat().st_size > 0)
        elif cmd[0] == "ditto" and len(cmd) == 3:
            Path(cmd[-1]).mkdir(parents=True)
        elif cmd[0] in ["ditto", "hdiutil"]:
            Path(cmd[-1]).touch()
        return subprocess.CompletedProcess(cmd, int(self.failure in cmd), out, err)

    def test_build_only(self):
        self.invoke("mac-build", "--label", "preview")
        self.assertEqual(self.identity, "Apple Development")
        self.assertFalse(any(c[0] == "xcrun" for c in self.calls))
        self.assertEqual(sorted(p.suffix for p in self.out.iterdir()), [".dmg", ".txt", ".zip"])

    def test_notarize_both_before_checksums(self):
        self.invoke("mac-notarize")
        self.assertEqual(self.identity, "Developer ID Application")
        events = [c[2] for c in self.calls if c[0] == "xcrun"]
        self.assertEqual(events, ["submit", "staple", "validate"] * 2)
        self.assertEqual(self.calls[-1][0], "shasum")

    def test_ci_notary_keychain(self):
        self.env["NOTARY_KEYCHAIN"] = "/tmp/test.keychain-db"
        self.invoke("mac-notarize")
        submissions = [c for c in self.calls if "notarytool" in c]
        self.assertEqual(len(submissions), 2)
        for cmd in submissions:
            self.assertEqual(cmd[cmd.index("--keychain") + 1], self.env["NOTARY_KEYCHAIN"])

    def test_extensions_require_distribution_and_cloud(self):
        for mode in ("mac-build", "mac-notarize", "ios-development"):
            with self.assertRaisesRegex(SystemExit, "Extensions require"):
                self.invoke(mode, "--extensions")
        self.assertEqual(self.calls, [])

    def test_signed_extension_profile_and_groups(self):
        bundle = release.MAC + ".Share"
        package = self.root / "SimpleMailShare.appex"
        self.bundle = bundle
        self.app(package / "Contents")
        groups = "com.apple.security.application-groups"
        expected = {"com.apple.application-identifier": self.prefix + "." + bundle,
                    groups: ["group." + release.MAC + ".share"]}
        grants = dict(expected)
        profile = dict(ProvisionsAllDevices=True, TeamIdentifier=[self.team], Entitlements=grants,
                       ExpirationDate=datetime.datetime(2099, 1, 1))
        def output(*cmd):
            return plistlib.dumps(profile) if cmd[0] == "security" else self.archs
        def verify():
            with patch("release.run", output), patch("release.signature", return_value=(
                    "Developer ID Application: Fixture", ["flags=0x10000(runtime)", "Timestamp=test"], expected)):
                return release.verify_mac_target(package, bundle, self.team, "Developer ID Application",
                                                 release.version(), expected, True)
        self.assertTrue(verify())
        grants[groups] = ["group." + release.MAC + ".unread"]
        with self.assertRaisesRegex(SystemExit, "profile"):
            verify()
        grants[groups] = expected[groups]
        profile["ExpirationDate"] = datetime.datetime(2000, 1, 1)
        with self.assertRaisesRegex(SystemExit, "profile"):
            verify()

    def test_no_fallback(self):
        for self.failure in ("validate", "spctl", "--sign", "notarytool", "codesign", "open"):
            with self.assertRaises(SystemExit):
                self.invoke("mac-notarize")
            self.assertFalse(self.out.exists())
        self.failure = None
        self.status = b'{"status":"Invalid"}'
        with self.assertRaisesRegex(SystemExit, "not accepted"):
            self.invoke("mac-notarize")
        self.assertFalse(self.out.exists())

    def test_wrong_team_before_submission(self):
        self.env["APPLE_TEAM_ID"] = "OTHERTEAM1"
        with self.assertRaisesRegex(SystemExit, "signing team"):
            self.invoke("mac-notarize")
        self.assertFalse(any("notarytool" in c for c in self.calls))

    def test_single_architecture_before_submission(self):
        self.archs = b"arm64\n"
        with self.assertRaisesRegex(SystemExit, "universal"):
            self.invoke("mac-notarize")
        self.assertFalse(any("notarytool" in c for c in self.calls))

    def test_inconsistent_mac_slices(self):
        for self.bad_slice in (b"TeamIdentifier", b"Authority", b"runtime", b"Timestamp", b"entitlements"):
            with self.subTest(self.bad_slice), self.assertRaises(SystemExit):
                self.invoke("mac-notarize")
        self.assertFalse(any("notarytool" in c for c in self.calls))

    def test_reject_invalid_ios_delivery(self):
        for self.ios_problem in ("empty", "archive", "ipa", "bundled"):
            with self.subTest(self.ios_problem), self.assertRaises(SystemExit):
                self.invoke("testflight")
        self.assertFalse(any("altool" in c for c in self.calls))

    def test_preflight(self):
        for mode, name in (("mac-build", "APPLE_TEAM_ID"), ("mac-notarize", "APPLE_NOTARY_PROFILE"),
                           ("ios-export", "IOS_DISTRIBUTION_PROFILE"), ("testflight", "ASC_KEY_ID")):
            with patch.dict(self.env, {name: ""}), self.assertRaisesRegex(SystemExit, name):
                self.invoke(mode)
        with self.assertRaises(SystemExit):
            self.invoke("mac-notarize", "--label", "preview")
        with self.assertRaises(SystemExit):
            self.invoke("mac-build", "--label", "v999.0.0")
        with patch.dict(self.env, {"API_PRIVATE_KEYS_DIR": str(self.root / "empty")}), self.assertRaises(SystemExit):
            self.invoke("testflight")
        self.assertEqual(self.calls, [])

    def test_ios_prefix(self):
        self.env["IOS_APP_ID_PREFIX"] = self.team
        with self.assertRaisesRegex(SystemExit, "identity mismatch"):
            self.invoke("testflight")
        self.assertFalse(any("altool" in c for c in self.calls))
        self.assertFalse(self.out.exists())

    def test_upload_failure_keeps_verified_export(self):
        self.failure = "altool"
        with self.assertRaisesRegex(SystemExit, "altool"):
            self.invoke("testflight")
        self.assertTrue((self.out / "export/App.ipa").is_file())

    def test_ios_modes(self):
        for mode in ("ios-development", "ios-export", "testflight"):
            self.out = self.root / mode
            self.calls.clear()
            self.invoke(mode)
            self.assertEqual(self.identity, "Apple Development" if mode == "ios-development" else "Apple Distribution")
            self.assertEqual(any("--upload-package" in c for c in self.calls), mode == "testflight")

    def test_cloud_profiles_and_signed_allowlists(self):
        self.env.update(SIMPLEMAIL_CLOUD="YES", MAC_CLOUD_PROFILE="cloud")
        for mode in ("mac-build", "mac-notarize", "ios-development", "ios-export"):
            self.out = self.root / mode
            self.calls.clear()
            self.invoke(mode)
            self.assertIn("SIMPLEMAIL_CLOUD=YES", self.calls[0])
            self.assertIn("SM_APP_PREFIX=" + self.prefix, self.calls[0])
            if mode.startswith("mac"):
                self.assertIn("PROVISIONING_PROFILE_SPECIFIER=cloud", self.calls[0])
        self.out = self.root / "blocked"
        for mode in ("mac-notarize", "testflight"):
            for self.ios_problem in ("keychain-access-groups", "com.apple.developer.icloud-container-identifiers",
                                     "com.apple.developer.icloud-services", "com.apple.developer.icloud-container-environment",
                                     "com.apple.developer.ubiquity-container-identifiers",
                                     "com.apple.security.application-groups", "com.apple.developer.mail-client"):
                self.calls.clear()
                with self.assertRaises(SystemExit):
                    self.invoke(mode)
                self.assertFalse(any("altool" in c or "notarytool" in c for c in self.calls))

    def test_push_profiles(self):
        self.ios_problem = "unexpected-push"
        with self.assertRaisesRegex(SystemExit, "APNs"):
            self.invoke("ios-development")
        for cloud in ("NO", "YES"):
            self.env.update(SIMPLEMAIL_PUSH="YES", SIMPLEMAIL_CLOUD=cloud)
            for mode, environment in (("ios-development", "development"), ("ios-export", "production")):
                self.ios_problem = "wrong-push"
                self.out = self.root / (cloud + mode)
                with self.assertRaisesRegex(SystemExit, "APNs"):
                    self.invoke(mode)
                self.ios_problem = None
                self.calls.clear()
                self.invoke(mode)
                self.assertIn("SIMPLEMAIL_PUSH=YES", self.calls[0])
                self.assertEqual(self.push, environment)

    def test_version(self):
        config = self.root / "Version.xcconfig"
        config.write_text("MARKETING_VERSION = 1.2.3\nCURRENT_PROJECT_VERSION = 9\n")
        with patch.object(release, "VERSION", config):
            self.invoke("next-build")
            self.assertEqual(release.version(), ("1.2.3", "10"))
            config.write_text("MARKETING_VERSION = 1.2\nCURRENT_PROJECT_VERSION = 0\n")
            with self.assertRaises(SystemExit):
                self.invoke("mac-build")


class Workflow(unittest.TestCase):
    def test_events(self):
        self.assertEqual(release_ci.select("workflow_dispatch", "branch", "main", "1.2.3"), ("v1.2.3", False))
        self.assertEqual(release_ci.select("push", "tag", "v1.2.3", "1.2.3"), ("v1.2.3", True))
        for args in (("push", "branch", "main"), ("push", "tag", "v1.2.4"), ("push", "tag", "1.2.3"),
                     ("workflow_dispatch", "tag", "v1.2.3"), ("workflow_dispatch", "branch", "other"),
                     ("pull_request", "branch", "main")):
            with self.subTest(args), self.assertRaises(SystemExit):
                release_ci.select(*args, "1.2.3")

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(tmp.name)
        self.commit = "a" * 40
        marketing, self.build = release.version()
        self.tag = "v" + marketing
        self.ref = "refs/tags/" + self.tag
        self.head = f"{self.commit}\tHEAD\n"
        self.direct = f"{self.commit}\t{self.ref}\n"
        self.refs = self.head + self.direct
        self.releases = b"[[]]"
        self.env = dict(GITHUB_EVENT_NAME="push", GITHUB_REF_TYPE="tag", GITHUB_REF_NAME=self.tag,
                        GITHUB_SHA=self.commit, BUILD_SHA=self.commit,
                        GITHUB_REPOSITORY="sample/repo", TAG_SNAPSHOT=self.commit, GITHUB_OUTPUT="meta")
        self.calls = []
        Path("dist").mkdir()
        stem = Path("dist") / f"SimpleMail-{self.tag}-macos-universal"
        self.dmg, self.archive = Path(str(stem) + ".dmg"), Path(str(stem) + ".zip")
        self.dmg.write_bytes(b"example")
        self.package(marketing)

    def package(self, marketing):
        with zipfile.ZipFile(self.archive, "w") as package:
            package.writestr("SimpleMail.app/Contents/Info.plist", plistlib.dumps(dict(
                CFBundleIdentifier=release.MAC, CFBundleShortVersionString=marketing, CFBundleVersion=self.build)))
        sums = "".join(f"{sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (self.dmg, self.archive))
        Path("dist/SHA256SUMS.txt").write_text(sums)
        self.env["SUMS_SHA256"] = sha256(sums.encode()).hexdigest()

    def command(self, *args):
        self.calls.append(args)
        if args[:2] == ("git", "rev-parse"):
            return self.commit.encode()
        if "ls-remote" in args:
            self.assertIn(self.ref + "^{}", args)
            return self.refs.encode()
        if "--paginate" in args:
            return self.releases
        self.assertNotIn("POST", args)
        self.assertEqual(args[:3], ("gh", "release", "create"))
        self.assertIn("--verify-tag", args)
        self.assertNotIn("--clobber", args)

    def invoke(self, phase="publish"):
        with patch.dict(os.environ, self.env, clear=True), patch("release_ci.run", self.command), \
                patch("sys.argv", ["release_ci.py", phase]):
            release_ci.main()

    def test_published_or_ambiguous(self):
        for self.releases in (b"[]", b"{}", b"[[{}]]", b"null", b"not json",
                              ('[[],[{"tag_name":"' + self.tag + '","assets":[{}]}]]').encode()):
            with self.subTest(self.releases), self.assertRaises((SystemExit, ValueError)):
                self.invoke()
        self.assertFalse(any("create" in call or "POST" in call for call in self.calls))

    def test_version_alias_conflicts_before_and_during_build(self):
        self.invoke("select")
        for existing in (self.tag, self.tag[1:]):
            self.releases = json.dumps([[], [{"tag_name": existing}]]).encode()
            for phase in ("publish", "select"):
                with self.assertRaisesRegex(SystemExit, "already exists"):
                    self.invoke(phase)
            self.assertFalse(any("POST" in call or "create" in call for call in self.calls))

    def test_manual_ignores_legacy_publish_flag(self):
        self.env.update(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                        GITHUB_REF_NAME="main", INPUT_PUBLISH="true")
        self.invoke("select")
        self.assertIn("label=" + self.tag, Path("meta").read_text().splitlines())
        with self.assertRaisesRegex(SystemExit, "Unexpected publication"):
            self.invoke()
        self.assertTrue(all(call[:2] == ("git", "rev-parse") for call in self.calls))

    def test_bare_tag_appears_alongside_canonical_tag(self):
        self.invoke("select")
        self.refs += f"{self.commit}\trefs/tags/{self.tag[1:]}\n"
        with self.assertRaisesRegex(SystemExit, "already exists"):
            self.invoke()
        self.assertFalse(any("POST" in call or "create" in call for call in self.calls))

    def test_failed_queries(self):
        for tool in ("gh", "git"):
            def failed(cmd, **kwargs):
                if "rev-parse" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, self.commit.encode())
                self.assertFalse("POST" in cmd or "create" in cmd)
                return subprocess.CompletedProcess(cmd, 1 if cmd[0] == tool else 0, b"[[]]")
            with patch.dict(os.environ, self.env, clear=True), patch("subprocess.run", failed), \
                    patch("sys.argv", ["release_ci.py", "publish"]), self.assertRaisesRegex(SystemExit, tool):
                release_ci.main()

    def test_wrong_commit_cannot_publish(self):
        self.env["BUILD_SHA"] = "b" * 40
        with self.assertRaisesRegex(SystemExit, "Unexpected publication"):
            self.invoke()
        self.assertFalse(any(call[0] == "gh" for call in self.calls))

    def test_tag_changed_or_missing(self):
        for self.refs in ("", self.head, self.head + self.direct.replace(self.commit, "b"*40),
                          self.head + self.direct + f"{'c'*40}\t{self.ref}^{{}}\n", self.head + "bad\tref\n"):
            with self.subTest(self.refs), self.assertRaises(SystemExit):
                self.invoke()
        self.assertFalse(any("create" in call or "POST" in call for call in self.calls))

    def test_annotated_tag(self):
        self.env["TAG_SNAPSHOT"] = "b" * 40
        self.refs = self.head + f"{'b'*40}\t{self.ref}\n{self.commit}\t{self.ref}^{{}}\n"
        self.invoke("select")
        self.invoke()
        self.assertFalse(any("POST" in call for call in self.calls))
        self.assertEqual(self.calls[-1][:4], ("gh", "release", "create", self.tag))

    def test_missing_tag_cannot_be_created(self):
        self.refs = self.head
        for phase in ("select", "publish"):
            with self.assertRaisesRegex(SystemExit, "Missing tag"):
                self.invoke(phase)
        self.assertFalse(any("POST" in call or "create" in call for call in self.calls))

    def test_bad_handoff(self):
        self.dmg.write_bytes(b"changed")
        with self.assertRaisesRegex(SystemExit, "checksum"):
            self.invoke()
        self.package("99.99.99")
        with self.assertRaisesRegex(SystemExit, "version"):
            self.invoke()
        self.env["SUMS_SHA256"] = "d" * 64
        with self.assertRaisesRegex(SystemExit, "Handoff"):
            self.invoke()
        self.assertFalse(any(call[0] == "gh" for call in self.calls))


if __name__ == "__main__":
    unittest.main()
