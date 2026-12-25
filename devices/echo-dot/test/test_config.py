import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
CRITICAL_KEEP = {"adbd", "wifisvc", "wpa_supplicant", "servicemanager", "mayphus-node"}
REQUIRED_DISABLE = {
    "puffin",
    "otad",
    "update_engine",
    "mixer",
    "ledcontroller",
    "halo-regiond",
    "pwrsvcd",
    "dha_service",
    "neo-coordinator",
    "neo-init",
    "shmd",
}
REQUIRED_ENV_KEYS = {
    "DEVICE_NAME",
    "DEVICE_CODENAME",
    "DEVICE_MODEL",
    "VOICE_URL",
}


def read_list(rel_path: str) -> list[str]:
    out: list[str] = []
    for raw in (ROOT / rel_path).read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            out.append(line)
    return out


def read_env(rel_path: str) -> dict[str, str]:
    env: dict[str, str] = {}
    for raw in (ROOT / rel_path).read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        key, sep, val = line.partition("=")
        if not sep:
            raise AssertionError(f"Invalid env line in {rel_path}: {raw!r}")
        env[key.strip()] = val.strip()
    return env


class EchoDotConfigTest(unittest.TestCase):
    def test_device_env_has_required_keys(self) -> None:
        env = read_env("config/device.env")
        missing = REQUIRED_ENV_KEYS - set(env.keys())
        self.assertEqual(missing, set(), f"Missing keys in device.env: {missing}")
        self.assertEqual(env["DEVICE_MODEL"], "RS03QR")
        self.assertTrue(env["VOICE_URL"].startswith("ws://"))
        self.assertEqual(env["VOICE_URL"], "ws://127.0.0.1:9123/voice/stream")

    def test_no_duplicates_in_service_lists(self) -> None:
        for rel in ("config/services.keep", "config/services.disable"):
            items = read_list(rel)
            self.assertEqual(len(items), len(set(items)), f"Duplicate entries in {rel}")

    def test_no_overlap_between_keep_and_disable(self) -> None:
        keep = set(read_list("config/services.keep"))
        disable = set(read_list("config/services.disable"))
        self.assertEqual(keep & disable, set(), "Overlap between services.keep and services.disable")

    def test_critical_services_kept_and_amazon_bloat_disabled(self) -> None:
        keep = set(read_list("config/services.keep"))
        disable = set(read_list("config/services.disable"))
        self.assertTrue(CRITICAL_KEEP.issubset(keep), f"Missing critical keep: {CRITICAL_KEEP - keep}")
        self.assertTrue(REQUIRED_DISABLE.issubset(disable), f"Missing required disable: {REQUIRED_DISABLE - disable}")

    def test_pb62_dsp_server_compiles(self) -> None:
        server_py = ROOT / "pb62-dsp" / "dsp_server.py"
        self.assertTrue(server_py.is_file(), f"Missing {server_py}")
        source = server_py.read_text(encoding="utf-8")
        compile(source, str(server_py), "exec")

    def test_export_local_assets_compiles(self) -> None:
        export_py = ROOT / "pb62-dsp" / "export_local_assets.py"
        self.assertTrue(export_py.is_file(), f"Missing {export_py}")
        source = export_py.read_text(encoding="utf-8")
        compile(source, str(export_py), "exec")


if __name__ == "__main__":
    unittest.main()
