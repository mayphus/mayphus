#!/usr/bin/env python3
"""Render live Mayphus A2UI v1.0 display cards as a paced RGBA stream for ffmpeg.

Subscribes to GET {MAYPHUS_URL}/api/display/events (reading MAYPHUS_ADMIN_TOKEN
from the environment when set, never from CLI args), renders the latest A2UI
v1.0 card using Pillow, and writes raw RGBA frames to stdout at --fps.

When idle or after a clear_card event, renders a minimal live clock fallback so
the floating card block stays visible on stream.
"""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass, field
from datetime import datetime
import io
import json
import os
import re
import signal
import sys
import threading
import time
from typing import Any
import urllib.error
import urllib.request

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError:  # pragma: no cover - tested with skip when PIL is absent
    Image = None  # type: ignore[assignment]
    ImageDraw = None  # type: ignore[assignment]
    ImageFont = None  # type: ignore[assignment]


DEFAULT_ACCENT = "#34D399"
DEFAULT_FONT_BOLD_CANDIDATES = (
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
)
DEFAULT_FONT_REGULAR_CANDIDATES = (
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
)
DEFAULT_FONT_CJK_CANDIDATES = (
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/System/Library/Fonts/PingFang.ttc",
)

GAP_PX = {"xs": 4, "sm": 8, "md": 13, "lg": 18}
HEX_RE = re.compile(r"^#?([0-9a-fA-F]{6})$")
MAX_IMAGE_BYTES = 5 * 1024 * 1024
IMAGE_RETRY_SECS = 30.0


def parse_hex_color(raw: Any, fallback: tuple[int, int, int] = (52, 211, 153)) -> tuple[int, int, int]:
    """Parse a #RRGGBB hex string into an (R, G, B) tuple."""
    if not isinstance(raw, str):
        return fallback
    m = HEX_RE.match(raw.strip())
    if not m:
        return fallback
    val = m.group(1)
    return (int(val[0:2], 16), int(val[2:4], 16), int(val[4:6], 16))


def format_remaining_mmss(remaining_ms: int) -> str:
    """Format a timer countdown in milliseconds as MM:SS (or H:MM:SS)."""
    if remaining_ms <= 0:
        return "00:00"
    total_secs = (remaining_ms + 999) // 1000
    hours, rem = divmod(total_secs, 3600)
    mins, secs = divmod(rem, 60)
    if hours > 0:
        return f"{hours}:{mins:02d}:{secs:02d}"
    return f"{mins:02d}:{secs:02d}"


def build_fallback_clock_card(now_secs: float | None = None) -> dict[str, Any]:
    """Build a minimal A2UI v1.0 standby clock card when no card is active."""
    dt = datetime.fromtimestamp(time.time() if now_secs is None else now_secs)
    clock = dt.strftime("%H:%M")
    date_label = f"{dt.strftime('%a')}, {dt.strftime('%b')} {dt.day}"
    return {
        "type": "show_card",
        "kind": "standby",
        "sticky": True,
        "ttlSecs": 0,
        "a2ui": {
            "version": "1.0",
            "createSurface": {
                "surfaceId": "main",
                "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
                "dataModel": {"accent": DEFAULT_ACCENT},
                "components": [
                    {"id": "eyebrow", "component": "Text", "text": "MAYPHUS LIVE", "variant": "caption", "color": "#34D399"},
                    {"id": "clock", "component": "Text", "text": clock, "variant": "hero", "color": "#FFFFFF"},
                    {"id": "date", "component": "Text", "text": date_label, "variant": "h2", "color": "#D1D5DB"},
                    {"id": "root", "component": "Column", "children": ["eyebrow", "clock", "date"], "gap": "sm", "align": "center"},
                ],
            },
        },
    }


def _has_cjk(text: str) -> bool:
    for ch in text:
        cp = ord(ch)
        if (
            0x2E80 <= cp <= 0x9FFF
            or 0xAC00 <= cp <= 0xD7AF
            or 0xF900 <= cp <= 0xFAFF
            or 0x3000 <= cp <= 0x303F
            or 0xFF00 <= cp <= 0xFFEF
        ):
            return True
    return False


def _first_existing(candidates: tuple[str, ...]) -> str | None:
    for path in candidates:
        if path and os.path.isfile(path):
            return path
    return None


def _resolve_fonts(
    font_bold: str | None = None,
    font_regular: str | None = None,
    font_cjk: str | None = None,
) -> tuple[str | None, str | None, str | None]:
    bold = font_bold if (font_bold and os.path.isfile(font_bold)) else _first_existing(DEFAULT_FONT_BOLD_CANDIDATES)
    reg = font_regular if (font_regular and os.path.isfile(font_regular)) else _first_existing(DEFAULT_FONT_REGULAR_CANDIDATES)
    if reg is None:
        reg = bold
    cjk = font_cjk if (font_cjk and os.path.isfile(font_cjk)) else _first_existing(DEFAULT_FONT_CJK_CANDIDATES)
    return bold, reg, cjk


class _FontCache:
    def __init__(self, bold_path: str | None, reg_path: str | None, cjk_path: str | None) -> None:
        self.bold_path = bold_path
        self.reg_path = reg_path
        self.cjk_path = cjk_path
        self._cache: dict[tuple[str | None, int], Any] = {}

    def get(self, size: int, bold: bool = False, text: str = "") -> Any:
        if _has_cjk(text) and self.cjk_path:
            path = self.cjk_path
        else:
            path = self.bold_path if bold else (self.reg_path or self.bold_path)
        key = (path, size)
        if key not in self._cache:
            if path:
                try:
                    self._cache[key] = ImageFont.truetype(path, size)
                except OSError:
                    self._cache[key] = ImageFont.load_default()
            else:
                self._cache[key] = ImageFont.load_default()
        return self._cache[key]


def _text_width(draw: Any, text: str, font: Any) -> int:
    if not text:
        return 0
    bbox = draw.textbbox((0, 0), text, font=font)
    return max(0, int(bbox[2] - bbox[0]))


def _line_height(font: Any, size: int) -> int:
    try:
        ascent, descent = font.getmetrics()
        return max(size, ascent + descent)
    except Exception:
        return int(round(size * 1.25))


def _wrap_text(draw: Any, text: str, font: Any, max_width: int, max_lines: int = 8) -> list[str]:
    if max_width <= 8:
        return [text] if text else []
    out: list[str] = []
    for raw_para in text.replace("\r\n", "\n").replace("\r", "\n").split("\n"):
        para = " ".join(raw_para.split())
        if not para:
            continue
        words = para.split(" ")
        cur = ""
        for word in words:
            candidate = word if not cur else f"{cur} {word}"
            if _text_width(draw, candidate, font) <= max_width:
                cur = candidate
                continue
            if cur:
                out.append(cur)
                if len(out) >= max_lines:
                    out[-1] = _ellipsize(draw, out[-1], font, max_width)
                    return out
            # Hard-break a single overly long token (e.g. URL or CJK run)
            chunk = word
            while chunk and _text_width(draw, chunk, font) > max_width:
                cut = max(1, len(chunk) - 1)
                while cut > 1 and _text_width(draw, chunk[:cut], font) > max_width:
                    cut -= 1
                out.append(chunk[:cut])
                if len(out) >= max_lines:
                    out[-1] = _ellipsize(draw, out[-1], font, max_width)
                    return out
                chunk = chunk[cut:]
            cur = chunk
        if cur:
            out.append(cur)
            if len(out) >= max_lines:
                return out
    return out


def _ellipsize(draw: Any, text: str, font: Any, max_width: int) -> str:
    if _text_width(draw, text, font) <= max_width:
        return text
    suffix = "..."
    s = text
    while s and _text_width(draw, s + suffix, font) > max_width:
        s = s[:-1]
    return (s.rstrip() + suffix) if s else suffix


def _cover_crop(img: Any, target_w: int, target_h: int) -> Any:
    src_w, src_h = img.size
    if src_w <= 0 or src_h <= 0:
        return img.resize((target_w, target_h))
    src_ratio = src_w / float(src_h)
    dst_ratio = target_w / float(target_h)
    if src_ratio > dst_ratio:
        new_w = max(1, int(round(src_h * dst_ratio)))
        left = (src_w - new_w) // 2
        img = img.crop((left, 0, left + new_w, src_h))
    elif src_ratio < dst_ratio:
        new_h = max(1, int(round(src_w / dst_ratio)))
        top = (src_h - new_h) // 2
        img = img.crop((0, top, src_w, top + new_h))
    return img.resize((target_w, target_h), Image.Resampling.LANCZOS)


def fetch_image(
    url: str,
    cache: dict[str, tuple[float, Any]] | None = None,
    timeout: float = 4.0,
) -> Any:
    """Decode a data:image/ URL or fetch an http(s):// image with caching."""
    if Image is None or not isinstance(url, str):
        return None
    u = url.strip()
    if not u:
        return None
    now = time.monotonic()
    if cache is not None and u in cache:
        cached_at, cached_img = cache[u]
        if cached_img is not None or (now - cached_at) < IMAGE_RETRY_SECS:
            return cached_img

    raw: bytes | None = None
    if u.startswith("data:image/"):
        comma = u.find(",")
        if comma > 0 and ";base64" in u[:comma]:
            try:
                raw = base64.b64decode(u[comma + 1 :], validate=False)
            except Exception:
                raw = None
    elif u.startswith("https://") or u.startswith("http://"):
        req = urllib.request.Request(u, headers={"User-Agent": "mayphus-youtube-overlay/1.0"})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                raw = resp.read(MAX_IMAGE_BYTES + 1)
            if len(raw) > MAX_IMAGE_BYTES:
                raw = None
        except Exception:
            raw = None

    img = None
    if raw:
        try:
            loaded = Image.open(io.BytesIO(raw))
            img = loaded.convert("RGBA")
        except Exception:
            img = None

    if cache is not None:
        if len(cache) > 24:
            oldest_key = min(cache, key=lambda k: cache[k][0])
            cache.pop(oldest_key, None)
        cache[u] = (now, img)
    return img


def _is_valid_show_card(payload: Any) -> bool:
    if not isinstance(payload, dict) or payload.get("type") != "show_card":
        return False
    a2ui = payload.get("a2ui")
    if not isinstance(a2ui, dict):
        return False
    cs = a2ui.get("createSurface")
    if not isinstance(cs, dict):
        return False
    return isinstance(cs.get("components"), list)


def _extract_components_and_root(card: dict[str, Any]) -> tuple[dict[str, dict[str, Any]], list[str], tuple[int, int, int], dict[str, Any]]:
    cs = card["a2ui"]["createSurface"]
    data_model = cs.get("dataModel") if isinstance(cs.get("dataModel"), dict) else {}
    accent = parse_hex_color(data_model.get("accent"), (52, 211, 153))
    raw_comps = cs.get("components") or []
    comp_map: dict[str, dict[str, Any]] = {}
    order: list[str] = []
    for item in raw_comps:
        if not isinstance(item, dict):
            continue
        cid = item.get("id")
        if isinstance(cid, str) and cid:
            comp_map[cid] = item
            order.append(cid)
    if "root" in comp_map:
        root_ids = ["root"]
    else:
        root_ids = [cid for cid in order if comp_map[cid].get("component") not in ("Column", "Row")]
    return comp_map, root_ids, accent, data_model


def _make_countdown_override(card: dict[str, Any], comp_map: dict[str, dict[str, Any]], now_ms: int) -> str | None:
    if not card.get("countdown"):
        return None
    fire_at = card.get("fireAtMs")
    if not isinstance(fire_at, (int, float)):
        return None
    return format_remaining_mmss(int(fire_at) - now_ms)


def _norm_align(raw: Any) -> str:
    if isinstance(raw, str):
        v = raw.strip().lower()
        if v in ("center", "end"):
            return v
    return "start"


def _aligned_x(max_w: int, elem_w: int, align: str) -> int:
    if align == "center":
        return max(0, (max_w - elem_w) // 2)
    if align == "end":
        return max(0, max_w - elem_w)
    return 0


def _contain_fit(img: Any, max_w: int, max_h: int) -> Any:
    src_w, src_h = img.size
    if src_w <= 0 or src_h <= 0 or max_w <= 0 or max_h <= 0:
        return img
    scale = min(max_w / float(src_w), max_h / float(src_h))
    dst_w = max(1, min(max_w, int(round(src_w * scale))))
    dst_h = max(1, min(max_h, int(round(src_h * scale))))
    return img.resize((dst_w, dst_h), Image.Resampling.LANCZOS)


def _render_block_text(
    draw: Any,
    text: str,
    variant: str,
    color_rgb: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    paint: bool,
    align: str = "start",
) -> int:
    if not text:
        return y
    if variant == "caption":
        render_text = text.upper()
        size = 13
        bold = True
        max_lines = 2
        extra_gap = 2
    elif variant == "hero":
        render_text = text
        size = 54
        bold = True
        while size > 32:
            f_probe = fonts.get(size, bold=True, text=render_text)
            if _text_width(draw, render_text, f_probe) <= max_w:
                break
            size -= 4
        max_lines = 1
        extra_gap = 4
    elif variant == "h1":
        render_text = text
        size = 24
        bold = True
        max_lines = 3
        extra_gap = 4
    elif variant == "h2":
        render_text = text
        size = 17
        bold = False
        max_lines = 3
        extra_gap = 3
    else:
        render_text = text
        size = 15
        bold = False
        max_lines = 6
        extra_gap = 4

    font = fonts.get(size, bold=bold, text=render_text)
    lines = _wrap_text(draw, render_text, font, max_w, max_lines=max_lines)
    lh = _line_height(font, size) + extra_gap
    for line in lines:
        if paint:
            lw = _text_width(draw, line, font)
            draw.text((_aligned_x(max_w, lw, align), y), line, font=font, fill=(*color_rgb, 255))
        y += lh
    return y


def _render_badge_flow(
    draw: Any,
    items: list[dict[str, Any]],
    accent: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    paint: bool,
    align: str = "start",
) -> int:
    if not items:
        return y
    gap_x = 7
    gap_y = 7
    pad_x = 10
    pad_y = 5
    # Group pills into wrapped rows so row-level alignment works cleanly.
    rows: list[list[tuple[str, Any, int, int, tuple[int, int, int, int], tuple[int, int, int, int], tuple[int, int, int, int]]]] = []
    cur_row: list[tuple[str, Any, int, int, tuple[int, int, int, int], tuple[int, int, int, int], tuple[int, int, int, int]]] = []
    cur_w = 0
    for item in items:
        kind = item.get("component")
        if kind == "Button":
            label = str(item.get("label") or "").strip()
            variant = str(item.get("variant") or "secondary")
            if variant == "danger":
                col = (255, 69, 58)
            elif variant == "primary":
                col = accent
            else:
                col = (209, 213, 219)
            fill = (*col, 48 if variant != "secondary" else 24)
            outline = (*col, 130)
            txt_col = (255, 255, 255, 235)
        else:
            label = str(item.get("text") or "").strip()
            col = parse_hex_color(item.get("color"), accent)
            fill = (*col, 42)
            outline = (*col, 110)
            txt_col = (243, 244, 246, 255)
        if not label:
            continue
        font = fonts.get(13, bold=True, text=label)
        tw = _text_width(draw, label, font)
        lh = _line_height(font, 13)
        pill_w = min(max_w, tw + pad_x * 2)
        pill_h = lh + pad_y * 2
        next_w = pill_w if not cur_row else (cur_w + gap_x + pill_w)
        if cur_row and next_w > max_w:
            rows.append(cur_row)
            cur_row = []
            cur_w = 0
            next_w = pill_w
        cur_row.append((label, font, pill_w, pill_h, fill, outline, txt_col))
        cur_w = next_w
    if cur_row:
        rows.append(cur_row)
    if not rows:
        return y

    for r_idx, row in enumerate(rows):
        row_w = sum(p[2] for p in row) + gap_x * (len(row) - 1)
        row_h = max(p[3] for p in row)
        cur_x = _aligned_x(max_w, row_w, align)
        if paint:
            for label, font, pill_w, pill_h, fill, outline, txt_col in row:
                draw.rounded_rectangle(
                    (cur_x, y, cur_x + pill_w, y + pill_h),
                    radius=pill_h // 2,
                    fill=fill,
                    outline=outline,
                    width=1,
                )
                shown = _ellipsize(draw, label, font, max(8, pill_w - pad_x * 2))
                draw.text((cur_x + pad_x, y + pad_y - 1), shown, font=font, fill=txt_col)
                cur_x += pill_w + gap_x
        y += row_h
        if r_idx + 1 < len(rows):
            y += gap_y
    return y


def _render_metric_row(
    draw: Any,
    items: list[dict[str, Any]],
    accent: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    paint: bool,
) -> int:
    valid = [it for it in items if str(it.get("value") or "").strip()]
    if not valid:
        return y
    cols = min(len(valid), 2 if len(valid) > 2 else len(valid))
    gap = 8
    tile_w = max(60, (max_w - gap * (cols - 1)) // cols)
    tile_h = 62
    for idx, it in enumerate(valid):
        r_idx, c_idx = divmod(idx, cols)
        x0 = c_idx * (tile_w + gap)
        y0 = y + r_idx * (tile_h + gap)
        val = str(it.get("value") or "").strip()
        lbl = str(it.get("label") or "").strip().upper()
        col = parse_hex_color(it.get("color"), accent)
        if paint:
            draw.rounded_rectangle(
                (x0, y0, x0 + tile_w, y0 + tile_h),
                radius=12,
                fill=(255, 255, 255, 16),
                outline=(255, 255, 255, 26),
                width=1,
            )
            vf = fonts.get(22, bold=True, text=val)
            lf = fonts.get(11, bold=True, text=lbl)
            draw.text((x0 + 12, y0 + 10), _ellipsize(draw, val, vf, tile_w - 24), font=vf, fill=(*col, 255))
            if lbl:
                draw.text((x0 + 12, y0 + 38), _ellipsize(draw, lbl, lf, tile_w - 24), font=lf, fill=(156, 163, 175, 255))
    rows = (len(valid) + cols - 1) // cols
    return y + rows * tile_h + max(0, rows - 1) * gap


def _render_progress(
    draw: Any,
    comp: dict[str, Any],
    accent: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    paint: bool,
) -> int:
    lbl = str(comp.get("label") or "").strip()
    raw_val = comp.get("value", 0)
    try:
        pct = max(0, min(100, int(round(float(raw_val)))))
    except (TypeError, ValueError):
        pct = 0
    col = parse_hex_color(comp.get("color"), accent)
    f = fonts.get(13, bold=True, text=lbl)
    lh = _line_height(f, 13)
    if paint:
        if lbl:
            draw.text((0, y), _ellipsize(draw, lbl, f, max_w - 50), font=f, fill=(229, 231, 235, 255))
        pct_str = f"{pct}%"
        pw = _text_width(draw, pct_str, f)
        draw.text((max_w - pw, y), pct_str, font=f, fill=(*col, 255))
        bar_y = y + lh + 5
        draw.rounded_rectangle((0, bar_y, max_w, bar_y + 7), radius=3, fill=(255, 255, 255, 28))
        fill_w = int(round(max_w * (pct / 100.0)))
        if fill_w > 0:
            draw.rounded_rectangle((0, bar_y, max(6, fill_w), bar_y + 7), radius=3, fill=(*col, 255))
    return y + lh + 13


def _render_list_item(
    draw: Any,
    comp: dict[str, Any],
    accent: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    paint: bool,
) -> int:
    title = str(comp.get("title") or "").strip()
    if not title:
        return y
    sub = str(comp.get("subtitle") or "").strip()
    trailing = str(comp.get("trailing") or "").strip()
    badge = str(comp.get("badge") or "").strip()
    col = parse_hex_color(comp.get("color"), accent)

    ft = fonts.get(15, bold=True, text=title)
    right_text = trailing or badge
    fr = fonts.get(13, bold=True, text=right_text) if right_text else None
    right_w = _text_width(draw, right_text, fr) + (12 if badge and not trailing else 0) if (right_text and fr) else 0
    left_max = max(60, max_w - right_w - 8)
    lh_t = _line_height(ft, 15)

    if paint:
        draw.text((0, y), _ellipsize(draw, title, ft, left_max), font=ft, fill=(255, 255, 255, 255))
        if right_text and fr:
            if trailing:
                tw = _text_width(draw, trailing, fr)
                draw.text((max_w - tw, y + 1), trailing, font=fr, fill=(*col, 255))
            else:
                tw = _text_width(draw, badge, fr)
                bx0 = max_w - tw - 12
                draw.rounded_rectangle(
                    (bx0, y, max_w, y + lh_t + 2),
                    radius=8,
                    fill=(*col, 42),
                    outline=(*col, 110),
                    width=1,
                )
                draw.text((bx0 + 6, y + 1), badge, font=fr, fill=(243, 244, 246, 255))

    y += lh_t + 2
    if sub:
        fs = fonts.get(13, bold=False, text=sub)
        lh_s = _line_height(fs, 13)
        if paint:
            draw.text((0, y), _ellipsize(draw, sub, fs, max_w), font=fs, fill=(156, 163, 175, 255))
        y += lh_s + 2
    return y + 3


def _render_image_node(
    canvas: Any,
    comp: dict[str, Any],
    max_w: int,
    max_h: int,
    y: int,
    image_cache: dict[str, tuple[float, Any]] | None,
    paint: bool,
    align: str = "start",
    card_kind: str = "",
) -> int:
    url = str(comp.get("url") or "").strip()
    if not url:
        return y
    img = fetch_image(url, cache=image_cache)
    if img is None:
        return y
    is_art = card_kind == "standby" or (img.size[0] <= 160 and img.size[1] <= 120)
    if is_art:
        fitted = _contain_fit(img, min(max_w, 168), min(max_h, 108))
        if paint:
            ox = _aligned_x(max_w, fitted.size[0], align)
            canvas.paste(fitted, (ox, y), fitted)
        return y + fitted.size[1]
    target_h = min(max_h, 155)
    if paint:
        cropped = _cover_crop(img, max_w, target_h)
        mask = Image.new("L", (max_w, target_h), 0)
        md = ImageDraw.Draw(mask)
        md.rounded_rectangle((0, 0, max_w - 1, target_h - 1), radius=12, fill=255)
        canvas.paste(cropped, (0, y), mask)
    return y + target_h


def _render_node(
    canvas: Any,
    draw: Any,
    node_id: str,
    comp_map: dict[str, dict[str, Any]],
    accent: tuple[int, int, int],
    max_w: int,
    fonts: _FontCache,
    y: int,
    countdown_text: str | None,
    hero_used: list[bool],
    image_cache: dict[str, tuple[float, Any]] | None,
    paint: bool,
    align: str = "start",
    card_kind: str = "",
) -> int:
    comp = comp_map.get(node_id)
    if comp is None:
        return y
    ctype = comp.get("component")
    if ctype == "Column":
        col_align = _norm_align(comp.get("align")) if comp.get("align") else align
        gap = GAP_PX.get(str(comp.get("gap") or "md"), 12)
        children = [cid for cid in (comp.get("children") or []) if isinstance(cid, str) and cid in comp_map]
        for idx, cid in enumerate(children):
            prev_y = y
            y = _render_node(
                canvas, draw, cid, comp_map, accent, max_w, fonts, y, countdown_text, hero_used, image_cache, paint,
                align=col_align, card_kind=card_kind,
            )
            if y > prev_y and idx < len(children) - 1:
                y += gap
        return y

    if ctype == "Row":
        row_align = _norm_align(comp.get("align")) if comp.get("align") else align
        children = [comp_map[cid] for cid in (comp.get("children") or []) if isinstance(cid, str) and cid in comp_map]
        if not children:
            return y
        types = {c.get("component") for c in children}
        if types == {"Metric"}:
            return _render_metric_row(draw, children, accent, max_w, fonts, y, paint)
        if types <= {"Badge", "Button"}:
            return _render_badge_flow(draw, children, accent, max_w, fonts, y, paint, align=row_align)
        # Mixed row fallback: render children sequentially
        gap = GAP_PX.get(str(comp.get("gap") or "sm"), 8)
        for idx, child in enumerate(children):
            cid = child.get("id")
            if isinstance(cid, str):
                prev_y = y
                y = _render_node(
                    canvas, draw, cid, comp_map, accent, max_w, fonts, y, countdown_text, hero_used, image_cache, paint,
                    align=row_align, card_kind=card_kind,
                )
                if y > prev_y and idx < len(children) - 1:
                    y += gap
        return y

    if ctype == "Text":
        variant = str(comp.get("variant") or "body")
        text = str(comp.get("text") or "").strip()
        if variant == "hero" and countdown_text is not None and not hero_used[0]:
            text = countdown_text
            hero_used[0] = True
        default_col = (255, 255, 255) if variant in ("hero", "h1") else (209, 213, 219)
        color = parse_hex_color(comp.get("color"), default_col)
        return _render_block_text(draw, text, variant, color, max_w, fonts, y, paint, align=align)

    if ctype in ("Badge", "Button"):
        return _render_badge_flow(draw, [comp], accent, max_w, fonts, y, paint, align=align)

    if ctype == "Metric":
        return _render_metric_row(draw, [comp], accent, max_w, fonts, y, paint)

    if ctype == "Progress":
        return _render_progress(draw, comp, accent, max_w, fonts, y, paint)

    if ctype == "ListItem":
        return _render_list_item(draw, comp, accent, max_w, fonts, y, paint)

    if ctype == "Divider":
        if paint:
            draw.line((0, y + 3, max_w, y + 3), fill=(255, 255, 255, 32), width=1)
        return y + 7

    if ctype == "Image":
        return _render_image_node(canvas, comp, max_w, 155, y, image_cache, paint, align=align, card_kind=card_kind)

    return y


def render_a2ui_card(
    card: dict[str, Any] | None,
    width: int = 360,
    height: int = 420,
    font_bold: str | None = None,
    font_regular: str | None = None,
    font_cjk: str | None = None,
    now_ms: int | None = None,
    image_cache: dict[str, tuple[float, Any]] | None = None,
) -> Any:
    """Render an A2UI v1.0 show_card envelope into an RGBA Pillow Image."""
    if Image is None:
        raise RuntimeError("Pillow (PIL) is required to render A2UI cards")

    eff_now_ms = int(time.time() * 1000) if now_ms is None else int(now_ms)
    if not _is_valid_show_card(card):
        card = build_fallback_clock_card(eff_now_ms / 1000.0)
    assert card is not None

    bold_p, reg_p, cjk_p = _resolve_fonts(font_bold, font_regular, font_cjk)
    fonts = _FontCache(bold_p, reg_p, cjk_p)
    comp_map, root_ids, accent, _ = _extract_components_and_root(card)
    countdown_text = _make_countdown_override(card, comp_map, eff_now_ms)

    radius = 20
    pad_x = 22
    pad_top = 24
    pad_bottom = 20
    inner_w = max(40, width - pad_x * 2)
    avail_h = max(40, height - pad_top - pad_bottom)

    # Rounded card background + clipped 5px top accent bar
    out = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    bg = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    bg_draw = ImageDraw.Draw(bg)
    bg_draw.rectangle((0, 0, width, height), fill=(10, 14, 22, 226))
    bg_draw.rectangle((0, 0, width, 5), fill=(*accent, 255))

    mask = Image.new("L", (width, height), 0)
    mask_draw = ImageDraw.Draw(mask)
    mask_draw.rounded_rectangle((0, 0, width - 1, height - 1), radius=radius, fill=255)
    out.paste(bg, (0, 0), mask)

    border_draw = ImageDraw.Draw(out)
    border_draw.rounded_rectangle(
        (0, 0, width - 1, height - 1),
        radius=radius,
        outline=(255, 255, 255, 42),
        width=1,
    )

    card_kind = str(card.get("kind") or "")
    # Pass 1: measure total content height to vertically center compact cards.
    probe = Image.new("RGBA", (inner_w, 8), (0, 0, 0, 0))
    probe_draw = ImageDraw.Draw(probe)
    total_h = 0
    hero_used_probe = [False]
    for idx, rid in enumerate(root_ids):
        prev_h = total_h
        total_h = _render_node(
            probe, probe_draw, rid, comp_map, accent, inner_w, fonts, total_h,
            countdown_text, hero_used_probe, image_cache, paint=False,
            card_kind=card_kind,
        )
        if total_h > prev_h and idx < len(root_ids) - 1:
            total_h += 12

    content_h = max(1, min(avail_h, max(total_h, avail_h)))
    content = Image.new("RGBA", (inner_w, content_h), (0, 0, 0, 0))
    content_draw = ImageDraw.Draw(content)
    y_offset = max(0, (avail_h - total_h) // 2) if total_h < avail_h else 0
    cur_y = 0
    hero_used_paint = [False]
    for idx, rid in enumerate(root_ids):
        prev_y = cur_y
        cur_y = _render_node(
            content, content_draw, rid, comp_map, accent, inner_w, fonts, cur_y,
            countdown_text, hero_used_paint, image_cache, paint=True,
            card_kind=card_kind,
        )
        if cur_y > prev_y and idx < len(root_ids) - 1:
            cur_y += 12

    # Clip content cleanly inside inner padding bounds.
    visible = content.crop((0, 0, inner_w, avail_h))
    out.alpha_composite(visible, (pad_x, pad_top + y_offset if (pad_top + y_offset + min(total_h, avail_h) <= height - pad_bottom) else pad_top))
    return out


@dataclass
class SseCardState:
    lock: threading.Lock = field(default_factory=threading.Lock)
    card: dict[str, Any] | None = None
    gen: int = 0

    def set_card(self, card: dict[str, Any]) -> None:
        with self.lock:
            self.card = card
            self.gen += 1

    def clear(self) -> None:
        with self.lock:
            self.card = None
            self.gen += 1

    def snapshot(self) -> tuple[dict[str, Any] | None, int]:
        with self.lock:
            return self.card, self.gen


def handle_sse_payload(raw_data: str, state: SseCardState) -> None:
    """Process one SSE event JSON payload."""
    try:
        msg = json.loads(raw_data)
    except json.JSONDecodeError:
        return
    if not isinstance(msg, dict):
        return
    mtype = msg.get("type")
    if mtype == "show_card" and _is_valid_show_card(msg):
        state.set_card(msg)
    elif mtype in ("clear_card", "clear"):
        state.clear()


def _sse_worker(mayphus_url: str, admin_token: str, state: SseCardState, stop: dict[str, bool]) -> None:
    url = f"{mayphus_url.rstrip('/')}/api/display/events"
    backoff = 2.0
    while not stop["flag"]:
        headers = {"Accept": "text/event-stream", "Cache-Control": "no-cache"}
        if admin_token:
            headers["Authorization"] = f"Bearer {admin_token}"
        req = urllib.request.Request(url, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=45) as resp:
                backoff = 2.0
                data_lines: list[str] = []
                while not stop["flag"]:
                    raw = resp.readline()
                    if not raw:
                        break
                    line = raw.decode("utf-8", errors="replace").rstrip("\r\n")
                    if line == "":
                        if data_lines:
                            handle_sse_payload("\n".join(data_lines), state)
                            data_lines.clear()
                    elif line.startswith("data:"):
                        data_lines.append(line[5:].lstrip(" "))
        except (urllib.error.URLError, TimeoutError, OSError, ValueError) as exc:
            print(f"[overlay_feeder] SSE reconnect in {backoff:.0f}s ({type(exc).__name__})", file=sys.stderr, flush=True)
        sleep_until = time.monotonic() + backoff
        while not stop["flag"] and time.monotonic() < sleep_until:
            time.sleep(0.2)
        backoff = min(10.0, backoff * 1.6)


def _load_static_card(path_or_dash: str) -> dict[str, Any]:
    if path_or_dash == "-":
        raw = sys.stdin.read()
    else:
        with open(path_or_dash, "r", encoding="utf-8") as fh:
            raw = fh.read()
    data = json.loads(raw)
    if not _is_valid_show_card(data):
        raise ValueError("card JSON must be a valid A2UI v1.0 show_card envelope")
    return data


def _time_cache_key(card: dict[str, Any] | None, now_ms: int) -> int:
    if card is None:
        return now_ms // 60000
    if card.get("countdown") and isinstance(card.get("fireAtMs"), (int, float)):
        return now_ms // 1000
    return 0


def run_stream(args: argparse.Namespace) -> int:
    if Image is None:
        print("error: Pillow (PIL) is required for overlay_feeder.py", file=sys.stderr)
        return 2

    admin_token = os.environ.get("MAYPHUS_ADMIN_TOKEN", "").strip()
    state = SseCardState()
    image_cache: dict[str, tuple[float, Any]] = {}
    stop = {"flag": False}

    def _on_signal(_signum: int, _frame: object) -> None:
        stop["flag"] = True

    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)

    if args.card_json:
        state.set_card(_load_static_card(args.card_json))
    elif not args.snapshot:
        t = threading.Thread(
            target=_sse_worker,
            args=(args.mayphus_url, admin_token, state, stop),
            daemon=True,
        )
        t.start()
    else:
        # One-shot snapshot from live SSE: wait briefly for initial card event.
        t = threading.Thread(
            target=_sse_worker,
            args=(args.mayphus_url, admin_token, state, stop),
            daemon=True,
        )
        t.start()
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and state.snapshot()[0] is None:
            time.sleep(0.05)

    if args.snapshot:
        card, _ = state.snapshot()
        stop["flag"] = True
        img = render_a2ui_card(
            card,
            width=args.width,
            height=args.height,
            font_bold=args.font,
            image_cache=image_cache,
        )
        if args.snapshot.lower().endswith((".jpg", ".jpeg")):
            bg = Image.new("RGB", img.size, (0, 0, 0))
            bg.paste(img, mask=img.split()[3])
            bg.save(args.snapshot, quality=92)
        else:
            img.save(args.snapshot)
        return 0

    fps = max(0.2, float(args.fps))
    frame_period = 1.0 / fps
    cached_key: tuple[int, int] | None = None
    cached_bytes = b""
    out = sys.stdout.buffer
    next_deadline = time.monotonic()

    try:
        while not stop["flag"]:
            now_ms = int(time.time() * 1000)
            card, gen = state.snapshot()
            key = (gen, _time_cache_key(card, now_ms))
            if key != cached_key:
                img = render_a2ui_card(
                    card,
                    width=args.width,
                    height=args.height,
                    font_bold=args.font,
                    now_ms=now_ms,
                    image_cache=image_cache,
                )
                cached_bytes = img.tobytes()
                cached_key = key

            out.write(cached_bytes)
            out.flush()

            next_deadline += frame_period
            delay = next_deadline - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            elif delay < -1.0:
                next_deadline = time.monotonic()
    except (BrokenPipeError, OSError):
        return 0
    finally:
        stop["flag"] = True
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Render live Mayphus A2UI v1.0 cards to raw RGBA.")
    parser.add_argument(
        "--mayphus-url",
        default=os.environ.get("MAYPHUS_URL", "http://127.0.0.1:9123"),
        help="Mayphus hub base URL (default: $MAYPHUS_URL or http://127.0.0.1:9123)",
    )
    parser.add_argument("--width", type=int, default=360, help="Card width in pixels")
    parser.add_argument("--height", type=int, default=420, help="Card height in pixels")
    parser.add_argument("--fps", type=float, default=1.0, help="Output frame rate")
    parser.add_argument("--font", default=None, help="Optional bold TTF/TTC font path override")
    parser.add_argument("--snapshot", default=None, help="Render a single PNG/JPEG snapshot and exit")
    parser.add_argument("--card-json", default=None, help="Static A2UI show_card JSON file (or - for stdin)")
    args = parser.parse_args()
    return run_stream(args)


if __name__ == "__main__":
    raise SystemExit(main())
