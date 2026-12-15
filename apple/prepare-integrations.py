"""Create a separate Xcode project for targets with managed capabilities. No signing or registration."""
import argparse
import json
from pathlib import Path
import plistlib
import subprocess

from release import ROOT, MAC, IOS

BASE = ROOT / "SimpleMail.xcodeproj"
OUTPUT = ROOT / "SimpleMailIntegrations.xcodeproj"
GROUPS = {"Share": "group." + MAC + ".share", "Unread": "group." + MAC + ".unread"}
APP_GROUPS = "com.apple.security.application-groups"
MAIL_CLIENT = "com.apple.developer.mail-client"


def entitlements(name, base, extra):
    values = plistlib.loads((ROOT / "App" / base).read_bytes()) if base else {}
    values.update(extra)
    path = OUTPUT / (name + ".entitlements")
    path.write_bytes(plistlib.dumps(values))
    return str(path.relative_to(ROOT))


def prepare(extensions, mail, developer_id=False):
    project = json.loads(subprocess.check_output(["plutil", "-convert", "json", "-o", "-", BASE / "project.pbxproj"]))
    objects = project["objects"]
    root = objects[project["rootObject"]]
    OUTPUT.mkdir(exist_ok=True)
    schemes = OUTPUT / "xcshareddata/xcschemes"
    schemes.mkdir(parents=True, exist_ok=True)
    for scheme in (BASE / "xcshareddata/xcschemes").glob("*.xcscheme"):
        (schemes / scheme.name).write_text(scheme.read_text().replace(BASE.name, OUTPUT.name))

    def add(isa, **fields):
        key = f"F606{len(objects):020X}"
        assert key not in objects
        objects[key] = dict(isa=isa, **fields)
        return key

    def reference(path):
        for key, entry in objects.items():
            if entry.get("path") == path:
                return key
        key = add("PBXFileReference", path=path, sourceTree="<group>", lastKnownFileType="sourcecode.swift")
        objects[root["mainGroup"]]["children"].append(key)
        return key

    for host_id in root["targets"].copy():
        host = objects[host_id]
        ios = host["name"] == "SimpleMail-iOS"
        if developer_id and ios:
            continue
        if not extensions and not ios:
            continue
        extra = {APP_GROUPS: list(GROUPS.values())} if extensions else {}
        if mail and ios:
            extra[MAIL_CLIENT] = True
        settings = {}
        if developer_id:
            settings["PROVISIONING_PROFILE_SPECIFIER"] = "$(MAC_CLOUD_PROFILE)"
        for cloud in ("NO", "YES"):
            for push in (("NO", "YES") if ios else ("NO",)):
                stem = ("Cloud" if cloud == "YES" else "") + ("Push" if push == "YES" else "")
                base = (stem + "-iOS.entitlements" if stem else None) if ios else (stem or "SimpleMail") + ".entitlements"
                settings[f"SM_CAPS_{cloud}_{push}"] = entitlements(host["name"] + (stem or "Local"), base, extra)
        settings["CODE_SIGN_ENTITLEMENTS"] = "$(SM_CAPS_$(SIMPLEMAIL_CLOUD)_" + ("$(SIMPLEMAIL_PUSH)" if ios else "NO") + ")"
        if extensions:
            settings["SWIFT_ACTIVE_COMPILATION_CONDITIONS"] = "$(inherited) SIMPLEMAIL_EXTENSIONS"
        for key in objects[host["buildConfigurationList"]]["buildConfigurations"]:
            objects[key]["buildSettings"].update(settings)
        if not extensions:
            continue

        embedded = []
        for kind, group in GROUPS.items():
            share = kind == "Share"
            name = host["name"] + kind
            ext = {"NSExtensionPointIdentifier": "com.apple.widgetkit-extension"}
            if share:
                ext = dict(NSExtensionPointIdentifier="com.apple.share-services",
                           NSExtensionPrincipalClass="$(PRODUCT_MODULE_NAME).ShareController",
                           NSExtensionAttributes=dict(NSExtensionActivationRule=dict(
                               NSExtensionActivationSupportsText=True, NSExtensionActivationSupportsImageWithMaxCount=8,
                               NSExtensionActivationSupportsFileWithMaxCount=8)))
            info = OUTPUT / (kind + ".plist")
            info.write_bytes(plistlib.dumps(dict(CFBundleDisplayName="SimpleMail" if share else "SimpleMail 未读",
                                                NSExtension=ext)))
            caps = {APP_GROUPS: [group]}
            if not ios:
                caps["com.apple.security.app-sandbox"] = True
                if developer_id:
                    caps["com.apple.application-identifier"] = "$(AppIdentifierPrefix)$(PRODUCT_BUNDLE_IDENTIFIER)"
                    caps["com.apple.developer.team-identifier"] = "$(DEVELOPMENT_TEAM)"
                if share:
                    caps["com.apple.security.files.user-selected.read-only"] = True
            config = dict(PRODUCT_NAME=name, PRODUCT_BUNDLE_IDENTIFIER=(IOS if ios else MAC) + "." + kind,
                          CODE_SIGN_ENTITLEMENTS=entitlements(name, None, caps),
                          GENERATE_INFOPLIST_FILE="YES", INFOPLIST_FILE=str(info.relative_to(ROOT)),
                          ALWAYS_SEARCH_USER_PATHS="NO", APPLICATION_EXTENSION_API_ONLY="YES", SKIP_INSTALL="YES",
                          SWIFT_VERSION="6.0", SWIFT_STRICT_CONCURRENCY="complete")
            if ios:
                config.update(SDKROOT="iphoneos", IPHONEOS_DEPLOYMENT_TARGET="18.0", TARGETED_DEVICE_FAMILY="1",
                              SUPPORTED_PLATFORMS="iphoneos iphonesimulator", SUPPORTS_MACCATALYST="NO")
            else:
                config.update(SDKROOT="macosx", MACOSX_DEPLOYMENT_TARGET="26.0", ENABLE_HARDENED_RUNTIME="YES")
            if developer_id:
                config["PROVISIONING_PROFILE_SPECIFIER"] = "$(MAC_" + kind.upper() + "_PROFILE)"
            versions = reference("App/Version.xcconfig")
            objects[versions]["lastKnownFileType"] = "text.xcconfig"
            configs = [add("XCBuildConfiguration", name=mode, baseConfigurationReference=versions, buildSettings=config)
                       for mode in ("Debug", "Release")]
            config_list = add("XCConfigurationList", buildConfigurations=configs, defaultConfigurationName="Release")
            sources = ["Extensions/ShareController.swift", "Platform/MailShare.swift"] if share else [
                "Extensions/UnreadWidget.swift", "Platform/UnreadSnapshot.swift"]
            phase = add("PBXSourcesBuildPhase", files=[add("PBXBuildFile", fileRef=reference(path)) for path in sources],
                        buildActionMask="2147483647", runOnlyForDeploymentPostprocessing="0")
            phases = [phase]
            if share and ios:
                privacy = reference("Extensions/PrivacyInfo.xcprivacy")
                objects[privacy]["lastKnownFileType"] = "text.xml"
                phases.append(add("PBXResourcesBuildPhase", files=[add("PBXBuildFile", fileRef=privacy)],
                                  buildActionMask="2147483647", runOnlyForDeploymentPostprocessing="0"))
            product = add("PBXFileReference", explicitFileType="wrapper.app-extension", path=name + ".appex",
                          sourceTree="BUILT_PRODUCTS_DIR")
            objects[root["productRefGroup"]]["children"].append(product)
            target = add("PBXNativeTarget", name=name, productName=name, productType="com.apple.product-type.app-extension",
                         buildConfigurationList=config_list, buildPhases=phases, buildRules=[], dependencies=[],
                         productReference=product)
            root["targets"].append(target)
            proxy = add("PBXContainerItemProxy", containerPortal=project["rootObject"], proxyType="1",
                        remoteGlobalIDString=target, remoteInfo=name)
            host["dependencies"].append(add("PBXTargetDependency", target=target, targetProxy=proxy))
            embedded.append(add("PBXBuildFile", fileRef=product, settings={"ATTRIBUTES": ["RemoveHeadersOnCopy"]}))
        host["buildPhases"].append(add("PBXCopyFilesBuildPhase", name="Embed App Extensions", dstPath="",
                                       dstSubfolderSpec="13", files=embedded, buildActionMask="2147483647",
                                       runOnlyForDeploymentPostprocessing="0"))
    (OUTPUT / "project.pbxproj").write_bytes(plistlib.dumps(project))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--extensions", action="store_true")
    parser.add_argument("--mail-client", action="store_true")
    parser.add_argument("--developer-id", action="store_true", help="Generate a dedicated Mac distribution project")
    options = parser.parse_args()
    if options.developer_id:
        OUTPUT = ROOT / "SimpleMailDistribution.xcodeproj"
        options.extensions = True
    if not (options.extensions or options.mail_client):
        parser.error("Choose --extensions and/or --mail-client")
    prepare(options.extensions, options.mail_client, options.developer_id)
    print(OUTPUT)
