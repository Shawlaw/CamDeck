#!/usr/bin/env python3
"""Generate Xcode project and build signed native iOS CamDeck.app."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent
IOS_DIR = ROOT / "ios_native"
SRC_DIR = IOS_DIR / "Sources"
PROJ_DIR = IOS_DIR / "CamDeck.xcodeproj"
ASSETS_DIR = IOS_DIR / "Assets.xcassets"
ICON_SET = ASSETS_DIR / "AppIcon.appiconset"

TEAM_ID = os.environ.get("CAMDECK_IOS_TEAM_ID", "")
BUNDLE_ID = os.environ.get("CAMDECK_IOS_BUNDLE_ID", "com.example.camdeck")


def prepare_assets() -> None:
    from PIL import Image
    ICON_SET.mkdir(parents=True, exist_ok=True)
    (ASSETS_DIR / "Contents.json").write_text(
        json.dumps({"info": {"author": "xcode", "version": 1}}, indent=2),
        encoding="utf-8",
    )

    # iOS requires opaque (no alpha) full-bleed 1024x1024 AppIcon PNG (iOS applies the squircle mask)
    logo_src = ROOT / "assets" / "app_icon_ios.png"
    if not logo_src.exists():
        logo_src = ROOT / "assets" / "app_icon.png"
    im = Image.open(logo_src)
    if im.mode in ("RGBA", "LA"):
        bg = Image.new("RGB", (1024, 1024), (255, 255, 255))
        fg = im.convert("RGBA").resize((1024, 1024), Image.Resampling.LANCZOS)
        bg.paste(fg, (0, 0), fg)
        im = bg
    else:
        im = im.convert("RGB").resize((1024, 1024), Image.Resampling.LANCZOS)
    im.save(ICON_SET / "AppIcon-1024.png", format="PNG")

    (ICON_SET / "Contents.json").write_text(
        json.dumps(
            {
                "images": [
                    {
                        "filename": "AppIcon-1024.png",
                        "idiom": "universal",
                        "platform": "ios",
                        "size": "1024x1024",
                    }
                ],
                "info": {"author": "xcode", "version": 1},
            },
            indent=2,
        ),
        encoding="utf-8",
    )


def write_xcodeproj(team_id: str = "", bundle_id: str = "com.example.camdeck") -> None:
    PROJ_DIR.mkdir(parents=True, exist_ok=True)
    team_val = f'"{team_id}"' if not team_id else team_id
    pbxproj = f"""// !$*UTF8*$!
{{
	archiveVersion = 1;
	classes = {{
	}};
	objectVersion = 56;
	objects = {{

/* Begin PBXBuildFile section */
		AA0000010000000000000001 /* CamDeckIOSApp.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000010000000000000001 /* CamDeckIOSApp.swift */; }};
		AA0000020000000000000002 /* IOSAppStore.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000020000000000000002 /* IOSAppStore.swift */; }};
		AA0000030000000000000003 /* IOSContentView.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000030000000000000003 /* IOSContentView.swift */; }};
		AA0000040000000000000004 /* RTSPStreamPlayer.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000040000000000000004 /* RTSPStreamPlayer.swift */; }};
		AA0000070000000000000007 /* CameraModels.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000090000000000000009 /* CameraModels.swift */; }};
		AA0000080000000000000008 /* Go2RTCClient.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000100000000000000010 /* Go2RTCClient.swift */; }};
		AA0000090000000000000009 /* LocalCloudHLSProxy.swift in Sources */ = {{isa = PBXBuildFile; fileRef = BB0000110000000000000011 /* LocalCloudHLSProxy.swift */; }};
		AA0000050000000000000005 /* Assets.xcassets in Resources */ = {{isa = PBXBuildFile; fileRef = BB0000050000000000000005 /* Assets.xcassets */; }};
		AA0000100000000000000010 /* PrivacyInfo.xcprivacy in Resources */ = {{isa = PBXBuildFile; fileRef = BB0000120000000000000012 /* PrivacyInfo.xcprivacy */; }};
		AA0000060000000000000006 /* libgo2rtc.a in Frameworks */ = {{isa = PBXBuildFile; fileRef = BB0000060000000000000006 /* libgo2rtc.a */; }};
/* End PBXBuildFile section */

/* Begin PBXFileReference section */
		BB0000010000000000000001 /* CamDeckIOSApp.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = Sources/CamDeckIOSApp.swift; sourceTree = "<group>"; }};
		BB0000020000000000000002 /* IOSAppStore.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = Sources/IOSAppStore.swift; sourceTree = "<group>"; }};
		BB0000030000000000000003 /* IOSContentView.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = Sources/IOSContentView.swift; sourceTree = "<group>"; }};
		BB0000040000000000000004 /* RTSPStreamPlayer.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = ../Packages/CamDeckCore/Sources/CamDeckCore/RTSPStreamPlayer.swift; sourceTree = "<group>"; }};
		BB0000090000000000000009 /* CameraModels.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = ../Packages/CamDeckCore/Sources/CamDeckCore/CameraModels.swift; sourceTree = "<group>"; }};
		BB0000100000000000000010 /* Go2RTCClient.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = ../Packages/CamDeckCore/Sources/CamDeckCore/Go2RTCClient.swift; sourceTree = "<group>"; }};
		BB0000110000000000000011 /* LocalCloudHLSProxy.swift */ = {{isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = ../Packages/CamDeckCore/Sources/CamDeckCore/LocalCloudHLSProxy.swift; sourceTree = "<group>"; }};
		BB0000050000000000000005 /* Assets.xcassets */ = {{isa = PBXFileReference; lastKnownFileType = folder.assetcatalog; path = Assets.xcassets; sourceTree = "<group>"; }};
		BB0000060000000000000006 /* libgo2rtc.a */ = {{isa = PBXFileReference; lastKnownFileType = archive.ar; path = Vendor/libgo2rtc.a; sourceTree = "<group>"; }};
		BB0000070000000000000007 /* Info.plist */ = {{isa = PBXFileReference; lastKnownFileType = text.plist.xml; path = Info.plist; sourceTree = "<group>"; }};
		BB0000120000000000000012 /* PrivacyInfo.xcprivacy */ = {{isa = PBXFileReference; lastKnownFileType = text.xml; path = PrivacyInfo.xcprivacy; sourceTree = "<group>"; }};
		BB0000080000000000000008 /* CamDeck.app */ = {{isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = CamDeck.app; sourceTree = BUILT_PRODUCTS_DIR; }};
/* End PBXFileReference section */

/* Begin PBXFrameworksBuildPhase section */
		CC0000010000000000000001 /* Frameworks */ = {{
			isa = PBXFrameworksBuildPhase;
			buildActionMask = 2147483647;
			files = (
				AA0000060000000000000006 /* libgo2rtc.a in Frameworks */,
			);
			runOnlyForDeploymentPostprocessing = 0;
		}};
/* End PBXFrameworksBuildPhase section */

/* Begin PBXGroup section */
		DD0000010000000000000001 = {{
			isa = PBXGroup;
			children = (
				BB0000010000000000000001 /* CamDeckIOSApp.swift */,
				BB0000020000000000000002 /* IOSAppStore.swift */,
				BB0000030000000000000003 /* IOSContentView.swift */,
				BB0000040000000000000004 /* RTSPStreamPlayer.swift */,
				BB0000090000000000000009 /* CameraModels.swift */,
				BB0000100000000000000010 /* Go2RTCClient.swift */,
				BB0000110000000000000011 /* LocalCloudHLSProxy.swift */,
				BB0000050000000000000005 /* Assets.xcassets */,
				BB0000060000000000000006 /* libgo2rtc.a */,
				BB0000070000000000000007 /* Info.plist */,
				BB0000120000000000000012 /* PrivacyInfo.xcprivacy */,
				DD0000020000000000000002 /* Products */,
			);
			sourceTree = "<group>";
		}};
		DD0000020000000000000002 /* Products */ = {{
			isa = PBXGroup;
			children = (
				BB0000080000000000000008 /* CamDeck.app */,
			);
			name = Products;
			sourceTree = "<group>";
		}};
/* End PBXGroup section */

/* Begin PBXNativeTarget section */
		EE0000010000000000000001 /* CamDeck */ = {{
			isa = PBXNativeTarget;
			buildConfigurationList = FF0000020000000000000002 /* Build configuration list for PBXNativeTarget "CamDeck" */;
			buildPhases = (
				CC0000020000000000000002 /* Sources */,
				CC0000010000000000000001 /* Frameworks */,
				CC0000030000000000000003 /* Resources */,
			);
			buildRules = (
			);
			dependencies = (
			);
			name = CamDeck;
			productName = CamDeck;
			productReference = BB0000080000000000000008 /* CamDeck.app */;
			productType = "com.apple.product-type.application";
		}};
/* End PBXNativeTarget section */

/* Begin PBXProject section */
		EE0000020000000000000002 /* Project object */ = {{
			isa = PBXProject;
			attributes = {{
				BuildIndependentTargetsInParallel = 1;
				LastSwiftUpdateCheck = 1600;
				LastUpgradeCheck = 1600;
				TargetAttributes = {{
					EE0000010000000000000001 = {{
						CreatedOnToolsVersion = 16.0;
						DevelopmentTeam = {team_val};
						ProvisioningStyle = Automatic;
					}};
				}};
			}};
			buildConfigurationList = FF0000010000000000000001 /* Build configuration list for PBXProject "CamDeck" */;
			compatibilityVersion = "Xcode 14.0";
			developmentRegion = zh_CN;
			hasScannedForEncodings = 0;
			knownRegions = (
				zh_CN,
				en,
				Base,
			);
			mainGroup = DD0000010000000000000001;
			productRefGroup = DD0000020000000000000002 /* Products */;
			projectDirPath = "";
			projectRoot = "";
			targets = (
				EE0000010000000000000001 /* CamDeck */,
			);
		}};
/* End PBXProject section */

/* Begin PBXResourcesBuildPhase section */
		CC0000030000000000000003 /* Resources */ = {{
			isa = PBXResourcesBuildPhase;
			buildActionMask = 2147483647;
			files = (
				AA0000050000000000000005 /* Assets.xcassets in Resources */,
				AA0000100000000000000010 /* PrivacyInfo.xcprivacy in Resources */,
			);
			runOnlyForDeploymentPostprocessing = 0;
		}};
/* End PBXResourcesBuildPhase section */

/* Begin PBXSourcesBuildPhase section */
		CC0000020000000000000002 /* Sources */ = {{
			isa = PBXSourcesBuildPhase;
			buildActionMask = 2147483647;
			files = (
				AA0000010000000000000001 /* CamDeckIOSApp.swift in Sources */,
				AA0000020000000000000002 /* IOSAppStore.swift in Sources */,
				AA0000030000000000000003 /* IOSContentView.swift in Sources */,
				AA0000040000000000000004 /* RTSPStreamPlayer.swift in Sources */,
				AA0000070000000000000007 /* CameraModels.swift in Sources */,
				AA0000080000000000000008 /* Go2RTCClient.swift in Sources */,
				AA0000090000000000000009 /* LocalCloudHLSProxy.swift in Sources */,
			);
			runOnlyForDeploymentPostprocessing = 0;
		}};
/* End PBXSourcesBuildPhase section */

/* Begin XCBuildConfiguration section */
		110000010000000000000001 /* Release */ = {{
			isa = XCBuildConfiguration;
			buildSettings = {{
				ALWAYS_SEARCH_USER_PATHS = NO;
				CAMDECK_BUNDLE_ID = "{bundle_id}";
				CLANG_ENABLE_MODULES = YES;
				CODE_SIGN_STYLE = Automatic;
				DEVELOPMENT_TEAM = {team_val};
				ENABLE_BITCODE = NO;
				IPHONEOS_DEPLOYMENT_TARGET = 16.0;
				SDKROOT = iphoneos;
				SWIFT_VERSION = 5.0;
				TARGETED_DEVICE_FAMILY = "1,2";
			}};
			name = Release;
		}};
		110000020000000000000002 /* Release */ = {{
			isa = XCBuildConfiguration;
			buildSettings = {{
				ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;
				CODE_SIGN_STYLE = Automatic;
				CURRENT_PROJECT_VERSION = 44;
				DEVELOPMENT_TEAM = {team_val};
				GENERATE_INFOPLIST_FILE = NO;
				INFOPLIST_FILE = Info.plist;
				LD_RUNPATH_SEARCH_PATHS = (
					"$(inherited)",
					"@executable_path/Frameworks",
				);
				LIBRARY_SEARCH_PATHS = (
					"$(inherited)",
					"$(PROJECT_DIR)/Vendor",
				);
				MARKETING_VERSION = 0.4.4;
				OTHER_LDFLAGS = (
					"$(inherited)",
					"-lgo2rtc",
					"-lresolv",
				);
				PRODUCT_BUNDLE_IDENTIFIER = "$(CAMDECK_BUNDLE_ID)";
				PRODUCT_NAME = CamDeck;
				SWIFT_OBJC_BRIDGING_HEADER = "Sources/CamDeck-Bridging-Header.h";
				SWIFT_OPTIMIZATION_LEVEL = "-O";
				TARGETED_DEVICE_FAMILY = "1,2";
			}};
			name = Release;
		}};
/* End XCBuildConfiguration section */

/* Begin XCConfigurationList section */
		FF0000010000000000000001 /* Build configuration list for PBXProject "CamDeck" */ = {{
			isa = XCConfigurationList;
			buildConfigurations = (
				110000010000000000000001 /* Release */,
			);
			defaultConfigurationIsVisible = 0;
			defaultConfigurationName = Release;
		}};
		FF0000020000000000000002 /* Build configuration list for PBXNativeTarget "CamDeck" */ = {{
			isa = XCConfigurationList;
			buildConfigurations = (
				110000020000000000000002 /* Release */,
			);
			defaultConfigurationIsVisible = 0;
			defaultConfigurationName = Release;
		}};
/* End XCConfigurationList section */
	}};
	rootObject = EE0000020000000000000002 /* Project object */;
}}
"""
    (PROJ_DIR / "project.pbxproj").write_text(pbxproj, encoding="utf-8")


def main() -> None:
    prepare_assets()
    try:
        write_xcodeproj(team_id=TEAM_ID, bundle_id=BUNDLE_ID)
        pbx_p = PROJ_DIR / "project.pbxproj"
        pbx = pbx_p.read_text(encoding="utf-8")
        pbx = pbx.replace('PRODUCT_BUNDLE_IDENTIFIER = "$(CAMDECK_BUNDLE_ID)";', f'PRODUCT_BUNDLE_IDENTIFIER = "{BUNDLE_ID}";')
        pbx_p.write_text(pbx, encoding="utf-8")

        derived = ROOT / "build" / "ios_derived"
        dest = os.environ.get("CAMDECK_IOS_DEST", "").strip()
        cmd = [
            "xcodebuild",
            "-project", str(PROJ_DIR),
            "-scheme" if dest else "-target", "CamDeck",
            "-configuration", "Release",
            "-sdk", "iphoneos",
            *(["-destination", dest] if dest else []),
            f"SYMROOT={derived}/Products",
            f"OBJROOT={derived}/Intermediates",
            "-allowProvisioningUpdates",
            "-allowProvisioningDeviceRegistration",
            "build",
        ]
        print("Building & signing CamDeck iOS ARM64 app ...")
        subprocess.run(cmd, check=True)
        app_path = derived / "Products" / "Release-iphoneos" / "CamDeck.app"
        print(f"Built signed iOS app: {app_path}")
    finally:
        write_xcodeproj()


if __name__ == "__main__":
    main()
