import pathlib
import re
import subprocess
import unittest
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parents[1]
ANDROID_NS = "{http://schemas.android.com/apk/res/android}"
APPLIANCE_CFG = "flavors/appliance/config"
VALID_NAMESPACES = {"device_config", "global", "system", "secure", "lineage_system", "lockscreen"}
CRITICAL_KEEP = {
    "android",
    "com.android.sdksandbox",
    "com.android.systemui",
    "com.android.settings",
    "com.android.dialer",
    "com.android.phone",
    "com.android.server.telecom",
    "com.android.providers.telephony",
    "org.codeaurora.ims",
    "lineageos.platform",
}
EXPECTED_PACKAGES = {
    "appliance": "org.mayphus.node",
    "phone": "org.mayphus.app",
    "tv": "org.mayphus.tv",
}
FORBIDDEN_NON_APPLIANCE_PERMS = {
    "android.permission.CALL_PHONE",
    "android.permission.ANSWER_PHONE_CALLS",
    "android.permission.READ_SMS",
    "android.permission.SEND_SMS",
    "android.permission.RECEIVE_SMS",
    "android.permission.READ_PHONE_STATE",
    "android.permission.READ_CONTACTS",
    "android.permission.CAMERA",
    "android.permission.FOREGROUND_SERVICE_CAMERA",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.RECEIVE_BOOT_COMPLETED",
}


def read_list(rel_path: str) -> list[str]:
    entries: list[str] = []
    for raw in (ROOT / rel_path).read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            entries.append(line)
    return entries


def parse_manifest(flavor: str) -> tuple[str, set[str], set[str], dict[str, str]]:
    manifest_path = ROOT / "flavors" / flavor / "AndroidManifest.xml"
    tree = ET.parse(manifest_path)
    root = tree.getroot()
    pkg = root.attrib["package"]
    perms = {el.attrib[f"{ANDROID_NS}name"] for el in root.findall("uses-permission")}
    categories = {
        el.attrib[f"{ANDROID_NS}name"]
        for el in root.findall(".//intent-filter/category")
    }
    features = {
        el.attrib[f"{ANDROID_NS}name"]: el.attrib.get(f"{ANDROID_NS}required", "true")
        for el in root.findall("uses-feature")
    }
    return pkg, perms, categories, features


class AndroidConfigTest(unittest.TestCase):
    def test_no_duplicates_in_package_lists(self) -> None:
        for name in ("packages.keep", "packages.disable", "packages.uninstall"):
            rel = f"{APPLIANCE_CFG}/{name}"
            items = read_list(rel)
            self.assertEqual(len(items), len(set(items)), f"Duplicate entries in {rel}")

    def test_no_overlap_between_keep_and_disable_or_uninstall(self) -> None:
        keep = set(read_list(f"{APPLIANCE_CFG}/packages.keep"))
        disable = set(read_list(f"{APPLIANCE_CFG}/packages.disable"))
        uninstall = set(read_list(f"{APPLIANCE_CFG}/packages.uninstall"))
        self.assertEqual(keep & disable, set(), "Overlap between packages.keep and packages.disable")
        self.assertEqual(keep & uninstall, set(), "Overlap between packages.keep and packages.uninstall")
        self.assertEqual(disable & uninstall, set(), "Overlap between packages.disable and packages.uninstall")

    def test_critical_packages_kept_and_not_disabled(self) -> None:
        keep = set(read_list(f"{APPLIANCE_CFG}/packages.keep"))
        disable = set(read_list(f"{APPLIANCE_CFG}/packages.disable"))
        self.assertIn("org.mayphus.node", keep)
        self.assertTrue(CRITICAL_KEEP.issubset(keep), f"Missing critical keep packages: {CRITICAL_KEEP - keep}")
        self.assertEqual(CRITICAL_KEEP & disable, set(), f"Critical packages in disable list: {CRITICAL_KEEP & disable}")

    def test_settings_conf_format_and_uniqueness(self) -> None:
        seen: set[tuple[str, str]] = set()
        for raw in read_list(f"{APPLIANCE_CFG}/settings.conf"):
            parts = raw.split(None, 2)
            self.assertEqual(len(parts), 3, f"Invalid settings.conf line: {raw!r}")
            ns, key, _ = parts
            self.assertIn(ns, VALID_NAMESPACES, f"Unknown namespace in {raw!r}")
            if ns == "device_config":
                self.assertIn("/", key, f"device_config key must be ns/key: {raw!r}")
            pair = (ns, key)
            self.assertNotIn(pair, seen, f"Duplicate setting {pair}")
            seen.add(pair)

    def test_flavors_have_distinct_packages_and_bridge(self) -> None:
        seen_pkgs: set[str] = set()
        for flavor, expected_pkg in EXPECTED_PACKAGES.items():
            flavor_dir = ROOT / "flavors" / flavor
            self.assertTrue((flavor_dir / "AndroidManifest.xml").is_file(), f"Missing manifest for {flavor}")
            self.assertTrue(
                (flavor_dir / "src/org/mayphus/node/FlavorBridge.java").is_file(),
                f"Missing FlavorBridge.java for {flavor}",
            )
            pkg, _, _, _ = parse_manifest(flavor)
            self.assertEqual(pkg, expected_pkg, f"Unexpected package for {flavor}")
            self.assertNotIn(pkg, seen_pkgs, f"Duplicate package {pkg}")
            seen_pkgs.add(pkg)

    def test_flavor_permission_and_launcher_isolation(self) -> None:
        _, _, app_cats, _ = parse_manifest("appliance")
        self.assertIn("android.intent.category.HOME", app_cats)

        for flavor in ("phone", "tv"):
            _, perms, cats, _ = parse_manifest(flavor)
            self.assertNotIn("android.intent.category.HOME", cats, f"{flavor} must not hijack HOME")
            overlap = perms & FORBIDDEN_NON_APPLIANCE_PERMS
            self.assertEqual(overlap, set(), f"{flavor} requests appliance-only permissions: {overlap}")

        tv_root = ET.parse(ROOT / "flavors/tv/AndroidManifest.xml").getroot()
        _, _, tv_cats, tv_features = parse_manifest("tv")
        self.assertIn("android.intent.category.LEANBACK_LAUNCHER", tv_cats)
        self.assertEqual(tv_features.get("android.hardware.touchscreen"), "false")
        self.assertEqual(tv_features.get("android.software.leanback"), "false")
        app_el = tv_root.find("application")
        self.assertIsNotNone(app_el)
        self.assertTrue(app_el.attrib.get(f"{ANDROID_NS}banner"), "tv manifest must declare android:banner")

    def test_common_java_has_no_flavor_specific_coupling(self) -> None:
        forbidden = re.compile(
            r"\b(R\.raw|TelephonyHelper|MayphusInCallService|LocationCopilotHelper|CameraCaptureHelper|BlackHomeActivity)\b"
        )
        common_src = ROOT / "common/src/org/mayphus/node"
        for java_file in sorted(common_src.glob("*.java")):
            text = java_file.read_text()
            match = forbidden.search(text)
            self.assertIsNone(match, f"{java_file.name} references flavor-specific symbol: {match.group(0) if match else ''}")

    def test_shell_scripts_syntax(self) -> None:
        scripts = [ROOT / "deploy.sh", *sorted((ROOT / "scripts").glob("*.sh"))]
        for script in scripts:
            res = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True, check=False)
            self.assertEqual(res.returncode, 0, f"bash -n failed for {script}: {res.stderr}")


if __name__ == "__main__":
    unittest.main()
