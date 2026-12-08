"""Verify Debug and Release builds against the shipped entitlement allowlist."""

import plistlib
from pathlib import Path
import subprocess
import sys


def main():
    if len(sys.argv) != 3:
        raise SystemExit("Usage: python3 apple/test-signed-entitlements.py DEBUG_APP RELEASE_APP")

    expected_path = Path(__file__).parent / "SimpleMail/App/SimpleMail.entitlements"
    release_expected = plistlib.loads(expected_path.read_bytes())
    debug_expected = {**release_expected, "com.apple.security.get-task-allow": True}
    debug_app, release_app = sys.argv[1:]
    for app, expected in ((debug_app, debug_expected), (release_app, release_expected)):
        subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
        signed = subprocess.check_output(["codesign", "-d", "--entitlements", "-", "--xml", app])
        actual = plistlib.loads(signed)
        if actual != expected:
            raise SystemExit(f"{app}: expected {expected}, found {actual}")
        print(f"{app}: signed entitlements match")


if __name__ == "__main__":
    main()
