//! On-device L0 Vision: pure-Rust ONNX object detection (YOLO11n / YOLOv8n 320x320)
//! paired with a lightweight multi-object IoU tracker + box smoother.

use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tract_onnx::prelude::*;

pub const INPUT_SIZE: usize = 320;
const CONF_THRESHOLD: f32 = 0.35;
const NMS_IOU_THRESHOLD: f32 = 0.45;
const MAX_DETECTIONS: usize = 12;
const TRACK_MATCH_IOU: f32 = 0.30;
const TRACK_SMOOTH_ALPHA: f32 = 0.48;
const TRACK_MAX_MISSED: u32 = 3;

type RunnableModel = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedBox {
    pub id: u32,
    pub class_id: u16,
    pub label: &'static str,
    pub label_zh: &'static str,
    pub is_animal: bool,
    pub score: f32,
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub hits: u32,
}

#[derive(Debug, Clone)]
pub struct RawDet {
    pub class_id: u16,
    pub score: f32,
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

#[derive(Debug, Clone)]
struct TrackState {
    id: u32,
    class_id: u16,
    score: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    hits: u32,
    missed: u32,
}

pub struct IoUTracker {
    next_id: u32,
    tracks: Vec<TrackState>,
}

impl Default for IoUTracker {
    fn default() -> Self {
        Self {
            next_id: 1,
            tracks: Vec::new(),
        }
    }
}

impl IoUTracker {
    pub fn reset(&mut self) {
        self.tracks.clear();
        self.next_id = 1;
    }

    pub fn update(&mut self, dets: &[RawDet]) -> Vec<TrackedBox> {
        let mut matched_track = vec![false; self.tracks.len()];
        let mut matched_det = vec![false; dets.len()];

        // Greedy best-IoU association (same class preferred; very high IoU allowed across classes).
        loop {
            let mut best: Option<(f32, usize, usize)> = None;
            for (ti, tr) in self.tracks.iter().enumerate() {
                if matched_track[ti] {
                    continue;
                }
                for (di, d) in dets.iter().enumerate() {
                    if matched_det[di] {
                        continue;
                    }
                    let iou = box_iou([tr.x1, tr.y1, tr.x2, tr.y2], [d.x1, d.y1, d.x2, d.y2]);
                    let min_iou = if tr.class_id == d.class_id {
                        TRACK_MATCH_IOU
                    } else {
                        0.60
                    };
                    if iou >= min_iou && best.map(|(b, _, _)| iou > b).unwrap_or(true) {
                        best = Some((iou, ti, di));
                    }
                }
            }
            let Some((_, ti, di)) = best else {
                break;
            };
            matched_track[ti] = true;
            matched_det[di] = true;
            let tr = &mut self.tracks[ti];
            let d = &dets[di];
            let a = TRACK_SMOOTH_ALPHA;
            tr.x1 = tr.x1 * (1.0 - a) + d.x1 * a;
            tr.y1 = tr.y1 * (1.0 - a) + d.y1 * a;
            tr.x2 = tr.x2 * (1.0 - a) + d.x2 * a;
            tr.y2 = tr.y2 * (1.0 - a) + d.y2 * a;
            tr.score = tr.score * 0.4 + d.score * 0.6;
            if d.score > tr.score {
                tr.class_id = d.class_id;
            }
            tr.hits = tr.hits.saturating_add(1);
            tr.missed = 0;
        }

        // Age unmatched tracks (brief coasting prevents flicker).
        for (ti, tr) in self.tracks.iter_mut().enumerate() {
            if !matched_track[ti] {
                tr.missed = tr.missed.saturating_add(1);
            }
        }
        self.tracks.retain(|tr| tr.missed <= TRACK_MAX_MISSED);

        // Spawn new tracks for unmatched detections.
        for (di, d) in dets.iter().enumerate() {
            if matched_det[di] {
                continue;
            }
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            self.tracks.push(TrackState {
                id,
                class_id: d.class_id,
                score: d.score,
                x1: d.x1,
                y1: d.y1,
                x2: d.x2,
                y2: d.y2,
                hits: 1,
                missed: 0,
            });
        }

        // Emit active tracks sorted by animal priority then score.
        let mut out: Vec<TrackedBox> = self
            .tracks
            .iter()
            .filter(|tr| tr.missed <= 1)
            .map(|tr| {
                let (label, label_zh, is_animal) = coco_label(tr.class_id as usize);
                TrackedBox {
                    id: tr.id,
                    class_id: tr.class_id,
                    label,
                    label_zh,
                    is_animal,
                    score: (tr.score * 100.0).round() / 100.0,
                    x1: tr.x1.clamp(0.0, 1.0),
                    y1: tr.y1.clamp(0.0, 1.0),
                    x2: tr.x2.clamp(0.0, 1.0),
                    y2: tr.y2.clamp(0.0, 1.0),
                    hits: tr.hits,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.is_animal
                .cmp(&a.is_animal)
                .then_with(|| b.score.total_cmp(&a.score))
        });
        out.truncate(MAX_DETECTIONS);
        out
    }
}

struct VisionEngine {
    model: RunnableModel,
    tracker: IoUTracker,
}

static ENGINE: OnceLock<Mutex<Option<VisionEngine>>> = OnceLock::new();

fn engine_slot() -> &'static Mutex<Option<VisionEngine>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

pub fn init_model(model_path: &str) -> Result<(), String> {
    let t0 = Instant::now();
    let model = tract_onnx::onnx()
        .model_for_path(model_path)
        .map_err(|e| format!("onnx load failed: {e}"))?
        .with_input_fact(0, f32::fact([1, 3, INPUT_SIZE, INPUT_SIZE]).into())
        .map_err(|e| format!("onnx input fact failed: {e}"))?
        .into_optimized()
        .map_err(|e| format!("onnx optimize failed: {e}"))?
        .into_runnable()
        .map_err(|e| format!("onnx runnable failed: {e}"))?;

    let mut guard = engine_slot().lock().map_err(|_| "vision lock poisoned")?;
    *guard = Some(VisionEngine {
        model,
        tracker: IoUTracker::default(),
    });
    tracing::info!(
        "vision ONNX model ready: {} ({}ms)",
        model_path,
        t0.elapsed().as_millis()
    );
    Ok(())
}

pub fn reset_tracker() {
    if let Ok(mut guard) = engine_slot().lock() {
        if let Some(eng) = guard.as_mut() {
            eng.tracker.reset();
        }
    }
}

pub fn detect_rgb(rgb: &[u8], src_w: usize, src_h: usize) -> Result<Vec<TrackedBox>, String> {
    let mut guard = engine_slot().lock().map_err(|_| "vision lock poisoned")?;
    let Some(eng) = guard.as_mut() else {
        return Ok(Vec::new());
    };
    if src_w == 0 || src_h == 0 || rgb.len() < src_w * src_h * 3 {
        return Err("invalid rgb buffer dimensions".into());
    }

    let (chw, lb) = letterbox_rgb_to_nchw(rgb, src_w, src_h, INPUT_SIZE);
    let tensor = tract_ndarray::Array4::from_shape_vec((1, 3, INPUT_SIZE, INPUT_SIZE), chw)
        .map_err(|e| format!("input tensor shape: {e}"))?
        .into_tensor();

    let outputs = eng
        .model
        .run(tvec!(tensor.into()))
        .map_err(|e| format!("onnx inference failed: {e}"))?;
    let arr = outputs[0]
        .to_array_view::<f32>()
        .map_err(|e| format!("output tensor view failed: {e}"))?;
    let shape = arr.shape();
    let raw_slice = arr
        .as_slice()
        .ok_or_else(|| "non-contiguous output tensor".to_string())?;

    let raw_dets = decode_yolo_output(raw_slice, shape, lb, src_w, src_h);
    let kept = nms(raw_dets, NMS_IOU_THRESHOLD, MAX_DETECTIONS);
    Ok(eng.tracker.update(&kept))
}

#[derive(Debug, Clone, Copy)]
pub struct LetterboxParams {
    pub scale: f32,
    pub pad_x: f32,
    pub pad_y: f32,
}

/// Fast nearest-neighbor letterbox from RGB888 `(src_w, src_h)` to planar NCHW `[0.0..1.0]`.
pub fn letterbox_rgb_to_nchw(
    rgb: &[u8],
    src_w: usize,
    src_h: usize,
    dst: usize,
) -> (Vec<f32>, LetterboxParams) {
    let scale = (dst as f32 / src_w as f32).min(dst as f32 / src_h as f32);
    let new_w = ((src_w as f32 * scale).round() as usize).clamp(1, dst);
    let new_h = ((src_h as f32 * scale).round() as usize).clamp(1, dst);
    let pad_x = (dst - new_w) / 2;
    let pad_y = (dst - new_h) / 2;

    let plane = dst * dst;
    let mut out = vec![114.0 / 255.0_f32; 3 * plane];
    let inv255 = 1.0_f32 / 255.0_f32;

    for dy in 0..new_h {
        let sy = ((dy as f32 / scale) as usize).min(src_h - 1);
        let row_dst = (dy + pad_y) * dst;
        let row_src = sy * src_w * 3;
        for dx in 0..new_w {
            let sx = ((dx as f32 / scale) as usize).min(src_w - 1);
            let s_idx = row_src + sx * 3;
            let d_idx = row_dst + dx + pad_x;
            out[d_idx] = rgb[s_idx] as f32 * inv255;
            out[plane + d_idx] = rgb[s_idx + 1] as f32 * inv255;
            out[2 * plane + d_idx] = rgb[s_idx + 2] as f32 * inv255;
        }
    }

    (
        out,
        LetterboxParams {
            scale,
            pad_x: pad_x as f32,
            pad_y: pad_y as f32,
        },
    )
}

/// Decode Ultralytics YOLOv8/YOLO11 `[1, 4+C, N]` (or `[1, N, 4+C]`) output into normalized boxes.
pub fn decode_yolo_output(
    data: &[f32],
    shape: &[usize],
    lb: LetterboxParams,
    src_w: usize,
    src_h: usize,
) -> Vec<RawDet> {
    if shape.len() != 3 || shape[0] != 1 {
        return Vec::new();
    }
    let (d1, d2) = (shape[1], shape[2]);
    let channels_first = (d1 == 84 && d2 != 84) || (d1 <= 128 && d2 > d1);
    let (num_ch, num_anchors) = if channels_first { (d1, d2) } else { (d2, d1) };
    if num_ch <= 4 || num_anchors == 0 {
        return Vec::new();
    }
    let num_classes = num_ch - 4;
    let inv_w = 1.0_f32 / src_w.max(1) as f32;
    let inv_h = 1.0_f32 / src_h.max(1) as f32;

    let mut out = Vec::new();
    for a in 0..num_anchors {
        let mut best_cls = 0usize;
        let mut best_score = 0.0_f32;
        if channels_first {
            for c in 0..num_classes {
                let s = data[(4 + c) * num_anchors + a];
                if s > best_score {
                    best_score = s;
                    best_cls = c;
                }
            }
        } else {
            let base = a * num_ch;
            for c in 0..num_classes {
                let s = data[base + 4 + c];
                if s > best_score {
                    best_score = s;
                    best_cls = c;
                }
            }
        }
        if best_score < CONF_THRESHOLD {
            continue;
        }
        let (cx, cy, bw, bh) = if channels_first {
            (
                data[a],
                data[num_anchors + a],
                data[2 * num_anchors + a],
                data[3 * num_anchors + a],
            )
        } else {
            let base = a * num_ch;
            (data[base], data[base + 1], data[base + 2], data[base + 3])
        };

        let x1 = ((cx - bw * 0.5 - lb.pad_x) / lb.scale * inv_w).clamp(0.0, 1.0);
        let y1 = ((cy - bh * 0.5 - lb.pad_y) / lb.scale * inv_h).clamp(0.0, 1.0);
        let x2 = ((cx + bw * 0.5 - lb.pad_x) / lb.scale * inv_w).clamp(0.0, 1.0);
        let y2 = ((cy + bh * 0.5 - lb.pad_y) / lb.scale * inv_h).clamp(0.0, 1.0);
        if (x2 - x1) < 0.02 || (y2 - y1) < 0.02 {
            continue;
        }
        out.push(RawDet {
            class_id: best_cls as u16,
            score: best_score,
            x1,
            y1,
            x2,
            y2,
        });
    }
    out
}

pub fn box_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let [ax1, ay1, ax2, ay2] = a;
    let [bx1, by1, bx2, by2] = b;
    let ix1 = ax1.max(bx1);
    let iy1 = ay1.max(by1);
    let ix2 = ax2.min(bx2);
    let iy2 = ay2.min(by2);
    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (ax2 - ax1).max(0.0) * (ay2 - ay1).max(0.0);
    let area_b = (bx2 - bx1).max(0.0) * (by2 - by1).max(0.0);
    let denom = area_a + area_b - inter;
    if denom <= 0.0 {
        0.0
    } else {
        inter / denom
    }
}

pub fn nms(mut dets: Vec<RawDet>, iou_thresh: f32, max_keep: usize) -> Vec<RawDet> {
    dets.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<RawDet> = Vec::new();
    for d in dets {
        let suppressed = keep.iter().any(|k| {
            k.class_id == d.class_id
                && box_iou([k.x1, k.y1, k.x2, k.y2], [d.x1, d.y1, d.x2, d.y2]) >= iou_thresh
        });
        if !suppressed {
            keep.push(d);
            if keep.len() >= max_keep {
                break;
            }
        }
    }
    keep
}

/// COCO 80-class labels (English, Chinese, is_animal).
pub fn coco_label(class_id: usize) -> (&'static str, &'static str, bool) {
    match class_id {
        0 => ("person", "人", false),
        1 => ("bicycle", "自行车", false),
        2 => ("car", "汽车", false),
        3 => ("motorcycle", "摩托车", false),
        4 => ("airplane", "飞机", false),
        5 => ("bus", "公交车", false),
        6 => ("train", "火车", false),
        7 => ("truck", "卡车", false),
        8 => ("boat", "船", false),
        9 => ("traffic light", "红绿灯", false),
        10 => ("fire hydrant", "消防栓", false),
        11 => ("stop sign", "停车牌", false),
        12 => ("parking meter", "停车表", false),
        13 => ("bench", "长椅", false),
        14 => ("bird", "小鸟", true),
        15 => ("cat", "猫咪", true),
        16 => ("dog", "小狗", true),
        17 => ("horse", "马", true),
        18 => ("sheep", "绵羊", true),
        19 => ("cow", "奶牛", true),
        20 => ("elephant", "大象", true),
        21 => ("bear", "熊", true),
        22 => ("zebra", "斑马", true),
        23 => ("giraffe", "长颈鹿", true),
        24 => ("backpack", "双肩包", false),
        25 => ("umbrella", "雨伞", false),
        26 => ("handbag", "手提包", false),
        27 => ("tie", "领带", false),
        28 => ("suitcase", "行李箱", false),
        29 => ("frisbee", "飞盘", false),
        30 => ("skis", "滑雪板", false),
        31 => ("snowboard", "单板", false),
        32 => ("sports ball", "球", false),
        33 => ("kite", "风筝", false),
        34 => ("baseball bat", "球棒", false),
        35 => ("baseball glove", "手套", false),
        36 => ("skateboard", "滑板", false),
        37 => ("surfboard", "冲浪板", false),
        38 => ("tennis racket", "球拍", false),
        39 => ("bottle", "瓶子", false),
        40 => ("wine glass", "高脚杯", false),
        41 => ("cup", "杯子", false),
        42 => ("fork", "叉子", false),
        43 => ("knife", "刀", false),
        44 => ("spoon", "勺子", false),
        45 => ("bowl", "碗", false),
        46 => ("banana", "香蕉", false),
        47 => ("apple", "苹果", false),
        48 => ("sandwich", "三明治", false),
        49 => ("orange", "橙子", false),
        50 => ("broccoli", "西兰花", false),
        51 => ("carrot", "胡萝卜", false),
        52 => ("hot dog", "热狗", false),
        53 => ("pizza", "披萨", false),
        54 => ("donut", "甜甜圈", false),
        55 => ("cake", "蛋糕", false),
        56 => ("chair", "椅子", false),
        57 => ("couch", "沙发", false),
        58 => ("potted plant", "盆栽", false),
        59 => ("bed", "床", false),
        60 => ("dining table", "餐桌", false),
        61 => ("toilet", "马桶", false),
        62 => ("tv", "电视", false),
        63 => ("laptop", "笔记本电脑", false),
        64 => ("mouse", "鼠标", false),
        65 => ("remote", "遥控器", false),
        66 => ("keyboard", "键盘", false),
        67 => ("cell phone", "手机", false),
        68 => ("microwave", "微波炉", false),
        69 => ("oven", "烤箱", false),
        70 => ("toaster", "烤面包机", false),
        71 => ("sink", "洗手池", false),
        72 => ("refrigerator", "冰箱", false),
        73 => ("book", "书", false),
        74 => ("clock", "时钟", false),
        75 => ("vase", "花瓶", false),
        76 => ("scissors", "剪刀", false),
        77 => ("teddy bear", "泰迪熊", true),
        78 => ("hair drier", "吹风机", false),
        79 => ("toothbrush", "牙刷", false),
        _ => ("object", "物体", false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_yolo_channels_first_applies_nms_and_tracks_smoothly() {
        // Fake [1, 84, 3] output: two overlapping giraffes (cls=23) + one distant bird (cls=14).
        let n = 3usize;
        let mut data = vec![0.0_f32; 84 * n];
        // Anchor 0: giraffe center (160, 160), size (80, 160), score 0.90
        data[0] = 160.0;
        data[n] = 160.0;
        data[2 * n] = 80.0;
        data[3 * n] = 160.0;
        data[(4 + 23) * n] = 0.90;
        // Anchor 1: duplicate overlapping giraffe, score 0.72 -> should be suppressed by NMS
        data[1] = 164.0;
        data[n + 1] = 162.0;
        data[2 * n + 1] = 82.0;
        data[3 * n + 1] = 158.0;
        data[(4 + 23) * n + 1] = 0.72;
        // Anchor 2: bird top-left (60, 60), size (40, 40), score 0.65
        data[2] = 60.0;
        data[n + 2] = 60.0;
        data[2 * n + 2] = 40.0;
        data[3 * n + 2] = 40.0;
        data[(4 + 14) * n + 2] = 0.65;

        let lb = LetterboxParams {
            scale: 1.0,
            pad_x: 0.0,
            pad_y: 0.0,
        };
        let raw = decode_yolo_output(&data, &[1, 84, n], lb, 320, 320);
        assert_eq!(raw.len(), 3);
        let kept = nms(raw, NMS_IOU_THRESHOLD, MAX_DETECTIONS);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].class_id, 23);
        assert_eq!(kept[1].class_id, 14);

        let mut tracker = IoUTracker::default();
        let f1 = tracker.update(&kept);
        assert_eq!(f1.len(), 2);
        assert_eq!(f1[0].label_zh, "长颈鹿");
        assert!(f1[0].is_animal);
        let giraffe_id = f1[0].id;

        // Second frame: giraffe shifted slightly right -> same track ID, hits == 2.
        let mut shifted = kept.clone();
        shifted[0].x1 += 0.02;
        shifted[0].x2 += 0.02;
        let f2 = tracker.update(&shifted);
        let g2 = f2.iter().find(|t| t.id == giraffe_id).expect("track kept");
        assert_eq!(g2.hits, 2);
    }

    #[test]
    fn loads_and_runs_exported_yolo11n_onnx_if_present() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let path = std::path::PathBuf::from(home).join(".mayphus/models/yolo11n-320.onnx");
        if !path.is_file() {
            return;
        }
        init_model(path.to_str().unwrap()).expect("load yolo11n-320.onnx");
        let rgb = vec![128u8; 240 * 320 * 3];
        let t0 = Instant::now();
        let res = detect_rgb(&rgb, 240, 320).expect("run inference");
        eprintln!(
            "yolo11n-320.onnx host inference ok: {} detections in {}ms",
            res.len(),
            t0.elapsed().as_millis()
        );
    }
}
