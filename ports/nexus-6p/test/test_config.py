import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent


def read_list(path: pathlib.Path) -> set[str]:
    out = set()
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            out.add(line)
    return out


class Nexus6PConfigTest(unittest.TestCase):
    def test_no_overlap_between_disable_and_keep(self) -> None:
        disable = read_list(ROOT / "config/services.disable")
        keep = read_list(ROOT / "config/services.keep")
        self.assertTrue(disable)
        self.assertTrue(keep)
        self.assertEqual(disable & keep, set())

    def test_critical_services_never_disabled(self) -> None:
        disable = read_list(ROOT / "config/services.disable")
        for svc in ("adbd", "wpa_supplicant", "netd", "thermal-engine", "ueventd"):
            self.assertNotIn(svc, disable)

    def test_device_env_has_required_keys(self) -> None:
        kv = {}
        for raw in (ROOT / "config/device.env").read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if line and not line.startswith("#") and "=" in line:
                k, v = line.split("=", 1)
                kv[k.strip()] = v.strip()
        for key in ("DEVICE_NAME", "DEVICE_CODENAME", "DEVICE_SERIAL", "ADB_HOST", "SERVER_URL"):
            self.assertIn(key, kv)
            if key != "DEVICE_SERIAL":
                self.assertTrue(kv[key])
        self.assertEqual(kv["DEVICE_CODENAME"], "angler")


if __name__ == "__main__":
    unittest.main()
