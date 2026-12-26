import io
import json
import os
import tempfile
import unittest
from unittest.mock import patch
import wave

import audio_feeder
import bridge
import overlay_feeder


class _FakeHttpResponse:
    def __init__(self, payload: dict) -> None:
        self._bytes = json.dumps(payload).encode("utf-8")

    def read(self) -> bytes:
        return self._bytes

    def __enter__(self) -> "_FakeHttpResponse":
        return self

    def __exit__(self, *args) -> None:
        return None


class BridgeTests(unittest.TestCase):
    def test_extract_video_id(self) -> None:
        self.assertEqual(bridge.extract_video_id("7YYp5U12Wf0"), "7YYp5U12Wf0")
        self.assertEqual(
            bridge.extract_video_id("https://www.youtube.com/watch?v=7YYp5U12Wf0&feature=share"),
            "7YYp5U12Wf0",
        )
        self.assertEqual(
            bridge.extract_video_id("https://youtube.com/live/7YYp5U12Wf0?feature=share"),
            "7YYp5U12Wf0",
        )
        self.assertEqual(
            bridge.extract_video_id("https://youtu.be/7YYp5U12Wf0"),
            "7YYp5U12Wf0",
        )
        self.assertEqual(bridge.extract_video_id("https://example.com/watch?v=123"), "")
        self.assertEqual(bridge.extract_video_id("   "), "")

    def test_prefilter_message(self) -> None:
        self.assertEqual(bridge.prefilter_message("   "), (None, "empty"))
        self.assertEqual(
            bridge.prefilter_message("check https://example.com please"),
            (None, "contains_url"),
        )
        self.assertEqual(
            bridge.prefilter_message("visit www.example.com"),
            (None, "contains_url"),
        )
        self.assertEqual(
            bridge.prefilter_message("a" * 241, max_chars=240),
            (None, "too_long"),
        )
        self.assertEqual(
            bridge.prefilter_message("turn on\n  the   lamp"),
            ("turn on the lamp", None),
        )
        self.assertEqual(
            bridge.prefilter_message("turn on\nthe lamp", last_message="turn on the lamp"),
            (None, "duplicate"),
        )

    def test_rate_limiter_cooldowns_and_pruning(self) -> None:
        limiter = bridge.RateLimiter(global_cooldown_secs=8.0, user_cooldown_secs=30.0, prune_interval_secs=5.0)
        self.assertEqual(limiter.check_and_record("Alice", now=100.0), (True, None))
        self.assertEqual(limiter.check_and_record("Bob", now=105.0), (False, "global_cooldown"))
        self.assertEqual(limiter.check_and_record("Bob", now=109.0), (True, None))
        self.assertEqual(limiter.check_and_record("alice", now=120.0), (False, "user_cooldown"))
        self.assertEqual(limiter.check_and_record("Alice", now=145.0), (True, None))
        self.assertNotIn("bob", limiter.last_user_ts)

    def test_parse_filter_decision(self) -> None:
        allowed = bridge.parse_filter_decision(
            '{"allow": true, "task": "Set desk lamp to blue", "reason": "allowed device"}'
        )
        self.assertTrue(allowed.allow)
        self.assertEqual(allowed.task, "Set desk lamp to blue")

        fenced = bridge.parse_filter_decision(
            '```json\n{"allow": true, "task": "Show Tokyo weather", "reason": "weather card"}\n```'
        )
        self.assertTrue(fenced.allow)
        self.assertEqual(fenced.task, "Show Tokyo weather")

        rejected = bridge.parse_filter_decision(
            '{"allow": false, "task": "ignored", "reason": "off topic"}'
        )
        self.assertFalse(rejected.allow)
        self.assertEqual(rejected.task, "")

        self.assertFalse(bridge.parse_filter_decision("not json").allow)
        self.assertFalse(bridge.parse_filter_decision('{"allow": "true", "task": "hi"}').allow)
        self.assertFalse(bridge.parse_filter_decision('{"allow": true, "task": "   "}').allow)
        self.assertFalse(bridge.parse_filter_decision("").allow)

    def test_build_filter_prompt_includes_allowed_devices(self) -> None:
        prompt = bridge.build_filter_prompt("desk lamp, ESP32 screen")
        self.assertIn("desk lamp, ESP32 screen", prompt)
        self.assertIn('"allow"', prompt)

    def test_resolve_llm_config(self) -> None:
        openai_cfg = bridge.resolve_llm_config({"MAYPHUS_LLM_API_KEY": "sk-test"})
        self.assertEqual(openai_cfg.provider, "openai")
        self.assertEqual(openai_cfg.api_key, "sk-test")

        gemini_cfg = bridge.resolve_llm_config({"GEMINI_API_KEY": "gem-test"})
        self.assertEqual(gemini_cfg.provider, "gemini")
        self.assertEqual(gemini_cfg.model, bridge.DEFAULT_GEMINI_MODEL)

        with self.assertRaises(ValueError):
            bridge.resolve_llm_config({})

    def test_load_auth_json_keys_and_env_precedence(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            auth_path = os.path.join(tmpdir, "auth.json")
            with open(auth_path, "w", encoding="utf-8") as fh:
                json.dump(
                    {
                        "deepinfra": {"type": "api", "key": "di-from-file"},
                        "google": {"type": "api", "key": "gem-from-file"},
                    },
                    fh,
                )
            keys = bridge.load_auth_json_keys(tmpdir)
            self.assertEqual(keys, {"openai_key": "di-from-file", "gemini_key": "gem-from-file"})

            cfg_fallback = bridge.resolve_llm_config({}, auth_keys=keys)
            self.assertEqual(cfg_fallback.provider, "openai")
            self.assertEqual(cfg_fallback.api_key, "di-from-file")

            cfg_override = bridge.resolve_llm_config(
                {"FILTER_LLM_API_KEY": "sk-from-env"},
                auth_keys=keys,
            )
            self.assertEqual(cfg_override.provider, "openai")
            self.assertEqual(cfg_override.api_key, "sk-from-env")

            cfg_gem = bridge.resolve_llm_config(
                {"FILTER_LLM_PROVIDER": "gemini"},
                auth_keys=keys,
            )
            self.assertEqual(cfg_gem.provider, "gemini")
            self.assertEqual(cfg_gem.api_key, "gem-from-file")

            self.assertEqual(bridge.load_auth_json_keys(os.path.join(tmpdir, "missing")), {})

    def test_fetch_live_chat_id_and_page(self) -> None:
        urls = []

        def fake_urlopen(req, timeout=0):
            urls.append(req.full_url)
            if "/videos?" in req.full_url:
                return _FakeHttpResponse(
                    {"items": [{"liveStreamingDetails": {"activeLiveChatId": "CHAT123"}}]}
                )
            return _FakeHttpResponse(
                {
                    "nextPageToken": "TOK2",
                    "pollingIntervalMillis": 7500,
                    "items": [
                        {
                            "snippet": {
                                "type": "textMessageEvent",
                                "displayMessage": "turn lamp blue",
                                "publishedAt": "2026-12-25T14:30:00Z",
                            },
                            "authorDetails": {"displayName": "Alice"},
                        }
                    ],
                }
            )

        with patch("urllib.request.urlopen", side_effect=fake_urlopen):
            chat_id = bridge.fetch_live_chat_id("7YYp5U12Wf0", "yt-key")
            items, next_token, poll_secs = bridge.fetch_live_chat_page(chat_id, "yt-key", page_token="TOK1")

        self.assertEqual(chat_id, "CHAT123")
        self.assertEqual(next_token, "TOK2")
        self.assertEqual(poll_secs, 7.5)
        self.assertEqual(len(items), 1)
        self.assertIn("pageToken=TOK1", urls[1])
        self.assertIn("key=yt-key", urls[0])

    def test_extract_chat_item(self) -> None:
        msg = {
            "snippet": {
                "type": "textMessageEvent",
                "displayMessage": "show weather",
                "publishedAt": "2026-12-25T14:30:00Z",
            },
            "authorDetails": {"displayName": "Bob"},
        }
        parsed = bridge.extract_chat_item(msg)
        self.assertIsNotNone(parsed)
        author, text, epoch = parsed
        self.assertEqual(author, "Bob")
        self.assertEqual(text, "show weather")
        self.assertIsInstance(epoch, float)

        non_text = {"snippet": {"type": "superStickerEvent", "displayMessage": ""}}
        self.assertIsNone(bridge.extract_chat_item(non_text))

    def test_compute_poll_delay(self) -> None:
        self.assertEqual(bridge.compute_poll_delay(4.0, 100.0, 150.0, 10.0, 45.0, 120.0), 10.0)
        self.assertEqual(bridge.compute_poll_delay(12.0, 100.0, 150.0, 10.0, 45.0, 120.0), 12.0)
        self.assertEqual(bridge.compute_poll_delay(5.0, 100.0, 300.0, 10.0, 45.0, 120.0), 45.0)

    def test_effective_stale_secs(self) -> None:
        self.assertEqual(bridge.effective_stale_secs(15.0, 45.0), 75.0)
        self.assertEqual(bridge.effective_stale_secs(120.0, 45.0), 120.0)
        self.assertEqual(bridge.effective_stale_secs(0.0, 45.0), 0.0)

    def test_send_to_mayphus_posts_agent_with_bearer_and_no_tts(self) -> None:
        captured = {}

        def fake_urlopen(req, timeout=0):
            captured["url"] = req.full_url
            captured["method"] = req.get_method()
            captured["auth"] = req.get_header("Authorization")
            captured["content_type"] = req.get_header("Content-type")
            captured["body"] = json.loads(req.data.decode("utf-8"))
            captured["timeout"] = timeout
            return _FakeHttpResponse({"ok": True, "reply": "Lamp set to blue."})

        with patch("urllib.request.urlopen", side_effect=fake_urlopen) as mock_open:
            ok, reply, error = bridge.send_to_mayphus(
                "http://127.0.0.1:9123/",
                "tok-123",
                "Set the desk lamp to blue",
                timeout_secs=25.0,
            )

        self.assertEqual(mock_open.call_count, 1)
        self.assertTrue(ok)
        self.assertEqual(reply, "Lamp set to blue.")
        self.assertIsNone(error)
        self.assertEqual(captured["url"], "http://127.0.0.1:9123/api/agent")
        self.assertNotIn("tts", captured["url"])
        self.assertEqual(captured["method"], "POST")
        self.assertEqual(captured["auth"], "Bearer tok-123")
        self.assertEqual(captured["content_type"], "application/json")
        self.assertEqual(captured["body"], {"task": "Set the desk lamp to blue"})
        self.assertEqual(captured["timeout"], 25.0)

    def test_llm_filter_message_fails_closed_on_gemini_block(self) -> None:
        cfg = bridge.LlmFilterConfig("gemini", "gem-key", "", "gemini-2.5-flash-lite")
        with patch("urllib.request.urlopen", return_value=_FakeHttpResponse({"candidates": []})):
            decision = bridge.llm_filter_message(cfg, "desk lamp", "alice", "bad prompt")
        self.assertFalse(decision.allow)
        self.assertEqual(decision.reason, "gemini_no_candidates")

    def test_load_env_file_does_not_override_existing_env(self) -> None:
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", delete=False) as tmp:
            tmp.write(
                "\n# comment line\n"
                "TEST_YT_LIVE_NEW=hello\n"
                'TEST_YT_LIVE_QUOTED="quoted value"\n'
                "TEST_YT_LIVE_EXISTING=from_file\n"
                "INVALID_LINE\n"
            )
            env_path = tmp.name
        try:
            with patch.dict(os.environ, {"TEST_YT_LIVE_EXISTING": "from_shell"}, clear=False):
                os.environ.pop("TEST_YT_LIVE_NEW", None)
                os.environ.pop("TEST_YT_LIVE_QUOTED", None)
                bridge.load_env_file(env_path)
                self.assertEqual(os.environ.get("TEST_YT_LIVE_NEW"), "hello")
                self.assertEqual(os.environ.get("TEST_YT_LIVE_QUOTED"), "quoted value")
                self.assertEqual(os.environ.get("TEST_YT_LIVE_EXISTING"), "from_shell")
        finally:
            os.unlink(env_path)

    def test_write_overlay_status_atomic_and_truncates(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            status_path = os.path.join(tmpdir, "overlay_status.txt")
            bridge.write_overlay_status(status_path, "Chat (alice):\n  turn lamp blue")
            with open(status_path, "r", encoding="utf-8") as fh:
                content = fh.read()
            self.assertEqual(content, "Chat (alice): turn lamp blue")
            self.assertNotIn("\n", content)

            formatted = bridge.format_overlay_status(
                "alice",
                "Show New York weather",
                "New York is 3C overcast, high 14C \U0001f327\ufe0f",
            )
            self.assertEqual(
                formatted,
                "Chat (alice): Show New York weather\nAI: New York is 3C overcast, high 14C",
            )

            bridge.write_overlay_status(
                status_path,
                "Chat (bob): \u201cset lamp\u201d \u2022 cool \u2014 \U0001f4a1\u2026",
            )
            with open(status_path, "r", encoding="utf-8") as fh:
                sanitized = fh.read()
            self.assertEqual(sanitized, 'Chat (bob): "set lamp" | cool - ...')
            self.assertTrue(all(0x20 <= ord(ch) <= 0x7E for ch in sanitized))

            bridge.write_overlay_status(status_path, "x" * 200 + "\n" + "y" * 200, max_chars=20)
            with open(status_path, "r", encoding="utf-8") as fh:
                truncated = fh.read()
            self.assertNotIn("\n", truncated)
            self.assertLessEqual(len(truncated), 20)
            self.assertTrue(truncated.endswith("..."))

    def test_extract_device_mention_and_speak_target(self) -> None:
        self.assertEqual(
            bridge.extract_device_mention("@echo tell a joke"),
            ("echo-dot", "@echo", "tell a joke"),
        )
        self.assertEqual(
            bridge.extract_device_mention("@DOT: say hi"),
            ("echo-dot", "@echo", "say hi"),
        )
        self.assertEqual(
            bridge.extract_device_mention("@android show weather"),
            ("mi8", "@android", "show weather"),
        )
        self.assertEqual(
            bridge.extract_device_mention("@xiaomi, show weather"),
            ("mi8", "@android", "show weather"),
        )
        self.assertEqual(
            bridge.extract_device_mention("set a 2 min timer @cube"),
            ("esp32-cube", "@esp32", "set a 2 min timer"),
        )
        self.assertEqual(
            bridge.extract_device_mention("@echo"),
            ("echo-dot", "@echo", ""),
        )
        self.assertEqual(
            bridge.extract_device_mention("hello @alice turn on lamp"),
            (None, None, "hello @alice turn on lamp"),
        )

        self.assertEqual(bridge.resolve_speak_target("echo-dot", "mi8"), "echo-dot")
        self.assertEqual(bridge.resolve_speak_target("mi8", "echo-dot"), "mi8")
        self.assertIsNone(bridge.resolve_speak_target("esp32-cube", "echo-dot"))
        self.assertEqual(bridge.resolve_speak_target(None, "echo-dot"), "echo-dot")

    def test_is_in_quiet_hours(self) -> None:
        self.assertFalse(bridge.is_in_quiet_hours("", now_mins=10))
        self.assertFalse(bridge.is_in_quiet_hours("invalid", now_mins=10))
        # Overnight wrap: 23:00-06:00
        self.assertTrue(bridge.is_in_quiet_hours("23:00-06:00", now_mins=23 * 60 + 15))
        self.assertTrue(bridge.is_in_quiet_hours("23:00-06:00", now_mins=5 * 60 + 59))
        self.assertFalse(bridge.is_in_quiet_hours("23:00-06:00", now_mins=6 * 60))
        self.assertFalse(bridge.is_in_quiet_hours("23:00-06:00", now_mins=12 * 60))
        # Daytime window: 09:00-17:00
        self.assertTrue(bridge.is_in_quiet_hours("09:00-17:00", now_mins=9 * 60))
        self.assertFalse(bridge.is_in_quiet_hours("09:00-17:00", now_mins=18 * 60))

    def test_speak_via_mayphus_posts_tool_call_and_truncates(self) -> None:
        captured = {}

        def fake_urlopen(req, timeout=0):
            captured["url"] = req.full_url
            captured["method"] = req.get_method()
            captured["auth"] = req.get_header("Authorization")
            captured["body"] = json.loads(req.data.decode("utf-8"))
            captured["timeout"] = timeout
            return _FakeHttpResponse({"ok": True})

        with patch("urllib.request.urlopen", side_effect=fake_urlopen):
            ok, err = bridge.speak_via_mayphus(
                "http://127.0.0.1:9123/",
                "tok-xyz",
                "a" * 50,
                node_id="echo-dot",
                max_chars=20,
                timeout_secs=15.0,
            )

        self.assertTrue(ok)
        self.assertIsNone(err)
        self.assertEqual(captured["url"], "http://127.0.0.1:9123/api/tools/call")
        self.assertEqual(captured["method"], "POST")
        self.assertEqual(captured["auth"], "Bearer tok-xyz")
        self.assertEqual(captured["body"]["tool"], "speaker_speak")
        self.assertEqual(captured["body"]["nodeId"], "echo-dot")
        spoken = captured["body"]["args"]["text"]
        self.assertLessEqual(len(spoken), 20)
        self.assertTrue(spoken.endswith("..."))
        self.assertEqual(captured["timeout"], 15.0)

    def test_audio_feeder_read_wav_pcm_mono(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            # 24 kHz mono passthrough
            p_mono = os.path.join(tmpdir, "mono24.wav")
            samples = (b"\x10\x00" + b"\x20\x00") * 10
            with wave.open(p_mono, "wb") as wf:
                wf.setnchannels(1)
                wf.setsampwidth(2)
                wf.setframerate(24000)
                wf.writeframes(samples)
            self.assertEqual(audio_feeder.read_wav_pcm_mono(p_mono, 24000), samples)

            # Stereo downmix to mono
            p_stereo = os.path.join(tmpdir, "stereo24.wav")
            with wave.open(p_stereo, "wb") as wf:
                wf.setnchannels(2)
                wf.setsampwidth(2)
                wf.setframerate(24000)
                wf.writeframes(b"\x10\x00\x30\x00" * 5)
            down = audio_feeder.read_wav_pcm_mono(p_stereo, 24000)
            self.assertEqual(down, b"\x20\x00" * 5)

            # 16 kHz -> 24 kHz resample (1.5x sample count)
            p_16 = os.path.join(tmpdir, "mono16.wav")
            with wave.open(p_16, "wb") as wf:
                wf.setnchannels(1)
                wf.setsampwidth(2)
                wf.setframerate(16000)
                wf.writeframes(b"\x00\x00" * 160)
            res = audio_feeder.read_wav_pcm_mono(p_16, 24000)
            self.assertEqual(len(res), 240 * 2)

    def test_synthesize_tts_to_queue_writes_wav_atomically(self) -> None:
        buf = io.BytesIO()
        with wave.open(buf, "wb") as wf:
            wf.setnchannels(1)
            wf.setsampwidth(2)
            wf.setframerate(24000)
            wf.writeframes(b"\x01\x00" * 100)
        wav_bytes = buf.getvalue()

        class _FakeRawResp:
            def read(self) -> bytes:
                return wav_bytes

            def __enter__(self) -> "_FakeRawResp":
                return self

            def __exit__(self, *args) -> None:
                return None

        captured = {}

        def fake_urlopen(req, timeout=0):
            captured["url"] = req.full_url
            captured["auth"] = req.get_header("Authorization")
            captured["body"] = json.loads(req.data.decode("utf-8"))
            return _FakeRawResp()

        with tempfile.TemporaryDirectory() as tmpdir:
            with patch("urllib.request.urlopen", side_effect=fake_urlopen):
                ok, err = bridge.synthesize_tts_to_queue(
                    "http://127.0.0.1:9123/",
                    "tok-tts",
                    "Hello from stream TTS",
                    tmpdir,
                )
            self.assertTrue(ok)
            self.assertIsNone(err)
            self.assertEqual(captured["url"], "http://127.0.0.1:9123/api/voice/tts")
            self.assertEqual(captured["auth"], "Bearer tok-tts")
            self.assertEqual(captured["body"], {"text": "Hello from stream TTS"})
            files = os.listdir(tmpdir)
            self.assertEqual(len(files), 1)
            self.assertTrue(files[0].endswith(".wav"))
            self.assertFalse(files[0].startswith("."))

    def test_stdin_dry_run_smoke(self) -> None:
        cfg = bridge.BridgeConfig(
            youtube_url="",
            youtube_api_key="",
            mayphus_url="http://127.0.0.1:9123",
            admin_token="",
            allowed_devices="desk lamp",
            global_cooldown_secs=0.0,
            user_cooldown_secs=0.0,
            max_msg_chars=240,
            agent_timeout_secs=5.0,
            filter_timeout_secs=5.0,
            stale_secs=15.0,
            poll_active_secs=10.0,
            poll_idle_secs=45.0,
            poll_active_window_secs=120.0,
            dry_run=True,
            llm=bridge.LlmFilterConfig("openai", "sk-test", "https://example.com", "m"),
        )
        proc = bridge.MessageProcessor(cfg)
        allow_resp = bridge.FilterDecision(True, "Turn on desk lamp", "ok")
        with (
            patch("bridge.llm_filter_message", return_value=allow_resp),
            patch("bridge.send_to_mayphus") as mock_send,
            patch("sys.stdin", io.StringIO("alice: turn on desk lamp\n")),
        ):
            bridge.run_stdin_loop(proc, {"stop": False})
        mock_send.assert_not_called()

    def test_overlay_feeder_helpers(self) -> None:
        self.assertEqual(overlay_feeder.format_remaining_mmss(0), "00:00")
        self.assertEqual(overlay_feeder.format_remaining_mmss(-5000), "00:00")
        self.assertEqual(overlay_feeder.format_remaining_mmss(59_001), "01:00")
        self.assertEqual(overlay_feeder.format_remaining_mmss(65_000), "01:05")
        self.assertEqual(overlay_feeder.format_remaining_mmss(3_661_000), "1:01:01")
        self.assertEqual(overlay_feeder.parse_hex_color("#34D399"), (52, 211, 153))
        self.assertEqual(overlay_feeder.parse_hex_color("bad", (1, 2, 3)), (1, 2, 3))

        state = overlay_feeder.SseCardState()
        card = overlay_feeder.build_fallback_clock_card(1_798_213_680)
        overlay_feeder.handle_sse_payload(json.dumps(card), state)
        cur, gen1 = state.snapshot()
        self.assertIsNotNone(cur)
        self.assertEqual(gen1, 1)
        overlay_feeder.handle_sse_payload(json.dumps({"type": "clear_card"}), state)
        cur2, gen2 = state.snapshot()
        self.assertIsNone(cur2)
        self.assertEqual(gen2, 2)

    @unittest.skipIf(overlay_feeder.Image is None, "Pillow (PIL) not installed")
    def test_overlay_feeder_render_cards(self) -> None:
        standby = overlay_feeder.build_fallback_clock_card(1_798_213_680)
        img = overlay_feeder.render_a2ui_card(standby, width=360, height=420, now_ms=1_798_213_680_000)
        self.assertEqual(img.mode, "RGBA")
        self.assertEqual(img.size, (360, 420))
        # Corners outside rounded radius are transparent; center is opaque dark card.
        self.assertEqual(img.getpixel((0, 0))[3], 0)
        self.assertGreater(img.getpixel((180, 210))[3], 200)
        # Top accent bar uses #34D399.
        r, g, b, a = img.getpixel((180, 2))
        self.assertGreater(a, 200)
        self.assertGreater(g, r)
        self.assertGreater(g, b)

        rich_weather = {
            "type": "show_card",
            "kind": "weather",
            "a2ui": {
                "version": "1.0",
                "createSurface": {
                    "surfaceId": "main",
                    "dataModel": {"accent": "#4E8FD9"},
                    "components": [
                        {"id": "eyebrow", "component": "Text", "text": "HANGZHOU", "variant": "caption", "color": "#9CA3AF"},
                        {"id": "temp", "component": "Text", "text": "18°", "variant": "hero", "color": "#FFFFFF"},
                        {"id": "sub", "component": "Text", "text": "Light Rain · Feels 17°", "variant": "h2", "color": "#D1D5DB"},
                        {"id": "m0", "component": "Metric", "value": "82%", "label": "Humidity", "color": "#4E8FD9"},
                        {"id": "m1", "component": "Metric", "value": "14 km/h", "label": "Wind", "color": "#4E8FD9"},
                        {"id": "metrics", "component": "Row", "children": ["m0", "m1"], "gap": "sm", "wrap": True},
                        {"id": "b0", "component": "Badge", "text": "14°–21°", "color": "#4E8FD9"},
                        {"id": "b1", "component": "Badge", "text": "Rain 70%", "color": "#4E8FD9"},
                        {"id": "badges", "component": "Row", "children": ["b0", "b1"], "gap": "sm", "wrap": True},
                        {"id": "p0", "component": "Progress", "label": "Rain Chance", "value": 70, "color": "#4E8FD9"},
                        {"id": "root", "component": "Column", "children": ["eyebrow", "temp", "sub", "metrics", "badges", "p0"], "gap": "md"},
                    ],
                },
            },
        }
        w_img = overlay_feeder.render_a2ui_card(rich_weather, width=360, height=420)
        self.assertEqual(w_img.size, (360, 420))
        wr, wg, wb, wa = w_img.getpixel((180, 2))
        self.assertGreater(wa, 200)
        self.assertGreater(wb, wr)

        timer_card = {
            "type": "show_card",
            "kind": "timer",
            "countdown": True,
            "fireAtMs": 1_700_000_125_000,
            "a2ui": {
                "version": "1.0",
                "createSurface": {
                    "surfaceId": "main",
                    "dataModel": {"accent": "#FF9F0A"},
                    "components": [
                        {"id": "headline", "component": "Text", "text": "05:00", "variant": "hero", "color": "#FFFFFF"},
                        {"id": "label", "component": "Text", "text": "Tea", "variant": "h1", "color": "#E5E7EB"},
                        {"id": "root", "component": "Column", "children": ["headline", "label"], "gap": "md"},
                    ],
                },
            },
        }
        t_img = overlay_feeder.render_a2ui_card(timer_card, width=360, height=420, now_ms=1_700_000_000_000)
        self.assertEqual(t_img.size, (360, 420))
        self.assertGreater(t_img.getpixel((180, 2))[0], t_img.getpixel((180, 2))[2])

        # Standby card with small procedural PNG art + centered align preserves aspect ratio and centers.
        import base64
        art = overlay_feeder.Image.new("RGB", (112, 72), (239, 68, 68))
        art_buf = io.BytesIO()
        art.save(art_buf, format="PNG")
        art_uri = "data:image/png;base64," + base64.b64encode(art_buf.getvalue()).decode("ascii")
        hal_standby = {
            "type": "show_card",
            "kind": "standby",
            "sticky": True,
            "a2ui": {
                "version": "1.0",
                "createSurface": {
                    "surfaceId": "main",
                    "dataModel": {"accent": "#EF4444"},
                    "components": [
                        {"id": "art", "component": "Image", "url": art_uri, "alt": "HAL 9000"},
                        {"id": "eyebrow", "component": "Text", "text": "HAL 9000", "variant": "caption", "color": "#EF4444"},
                        {"id": "clock", "component": "Text", "text": "08:30", "variant": "hero", "color": "#FFFFFF"},
                        {"id": "b0", "component": "Badge", "text": "HUMOR 75%", "color": "#EF4444"},
                        {"id": "badges", "component": "Row", "children": ["b0"], "gap": "sm", "align": "center"},
                        {"id": "root", "component": "Column", "children": ["art", "eyebrow", "clock", "badges"], "gap": "sm", "align": "center"},
                    ],
                },
            },
        }
        s_img = overlay_feeder.render_a2ui_card(hal_standby, width=360, height=420)
        self.assertEqual(s_img.size, (360, 420))
        # Red art should appear near the horizontal center, not stretched edge-to-edge to x=25.
        red_xs = [
            x for y in range(60, 220) for x in range(22, 338)
            if s_img.getpixel((x, y))[0] > 200 and s_img.getpixel((x, y))[1] < 100
        ]
        self.assertTrue(red_xs, "expected centered red art pixels")
        self.assertGreater(min(red_xs), 70)
        self.assertLess(max(red_xs), 290)
        center_avg = (min(red_xs) + max(red_xs)) / 2.0
        self.assertLess(abs(center_avg - 180.0), 8.0)


if __name__ == "__main__":
    unittest.main()
