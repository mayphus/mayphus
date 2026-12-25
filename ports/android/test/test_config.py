import pathlib
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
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


def read_list(rel_path: str) -> list[str]:
    entries: list[str] = []
    for raw in (ROOT / rel_path).read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            entries.append(line)
    return entries


class AndroidConfigTest(unittest.TestCase):
    def test_no_duplicates_in_package_lists(self) -> None:
        for rel in ("config/packages.keep", "config/packages.disable", "config/packages.uninstall"):
            items = read_list(rel)
            self.assertEqual(len(items), len(set(items)), f"Duplicate entries in {rel}")

    def test_no_overlap_between_keep_and_disable_or_uninstall(self) -> None:
        keep = set(read_list("config/packages.keep"))
        disable = set(read_list("config/packages.disable"))
        uninstall = set(read_list("config/packages.uninstall"))
        self.assertEqual(keep & disable, set(), "Overlap between packages.keep and packages.disable")
        self.assertEqual(keep & uninstall, set(), "Overlap between packages.keep and packages.uninstall")
        self.assertEqual(disable & uninstall, set(), "Overlap between packages.disable and packages.uninstall")

    def test_critical_packages_kept_and_not_disabled(self) -> None:
        keep = set(read_list("config/packages.keep"))
        disable = set(read_list("config/packages.disable"))
        self.assertIn("org.mayphus.node", keep)
        self.assertTrue(CRITICAL_KEEP.issubset(keep), f"Missing critical keep packages: {CRITICAL_KEEP - keep}")
        self.assertEqual(CRITICAL_KEEP & disable, set(), f"Critical packages in disable list: {CRITICAL_KEEP & disable}")

    def test_settings_conf_format_and_uniqueness(self) -> None:
        seen: set[tuple[str, str]] = set()
        for raw in read_list("config/settings.conf"):
            parts = raw.split(None, 2)
            self.assertEqual(len(parts), 3, f"Invalid settings.conf line: {raw!r}")
            ns, key, _ = parts
            self.assertIn(ns, VALID_NAMESPACES, f"Unknown namespace in {raw!r}")
            if ns == "device_config":
                self.assertIn("/", key, f"device_config key must be ns/key: {raw!r}")
            pair = (ns, key)
            self.assertNotIn(pair, seen, f"Duplicate setting {pair}")
            seen.add(pair)

    def test_shell_scripts_syntax(self) -> None:
        scripts = [ROOT / "deploy.sh", *sorted((ROOT / "scripts").glob("*.sh"))]
        for script in scripts:
            res = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True, check=False)
            self.assertEqual(res.returncode, 0, f"bash -n failed for {script}: {res.stderr}")


if __name__ == "__main__":
    unittest.main()
