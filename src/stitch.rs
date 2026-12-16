//! 画像連結（複数の画像を 1 枚にまとめる）のデータ・レイアウト・合成処理。
//!
//! 座標系は基準画像の画素単位（canvas px）。基準画像の左上を `(0, 0)` とし、
//! 追加画像は「実寸が一致するように拡大縮小した後の左上位置」を整数 px で持つ。
//! 拡大縮小後の寸法・位置・出力 bbox はすべて整数 px で、端数は各画像ごとに
//! 一度だけ四捨五入する（詳細は [`scaled_dimensions`]）。
//!
//! このモジュールは UI に依存しない。`stitch_mode` が編集セッションから同じ
//! レイアウト計算・合成関数を呼び、`Command::Stitch` の `apply` も同じ関数を
//! 通ることで、プレビューと確定結果が一致する。

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use rust_i18n::t;

use crate::command::load_image;
use crate::frame::{Frame, Scale};
use crate::gray::Gray16;

/// 出力画素数の既定上限（100 Mpx）。16bit で約 200MB。
pub const DEFAULT_MAX_OUTPUT_PIXELS: u64 = 100_000_000;
/// 出力上限として選べる値。既定は先頭の 100 Mpx。
pub const OUTPUT_LIMIT_CHOICES: [u64; 3] = [100_000_000, 200_000_000, 400_000_000];
/// 出力画像の一辺の上限。
pub const MAX_OUTPUT_SIDE: i64 = 32_768;
/// 追加画像の拡大率の上限（両方にスケールがあるとき）。
pub const MAX_SCALE_RATIO: f64 = 8.0;
/// 追加画像の拡大率の下限。
pub const MIN_SCALE_RATIO: f64 = 1.0 / 8.0;
/// 追加できる画像の枚数（基準画像とは別）。
pub const MAX_ADDED_IMAGES: usize = 15;
/// 合計ソース画素数の上限（出力上限に対する倍率）。
pub const MAX_SOURCE_FACTOR: u64 = 2;
/// プレビューの長辺の上限。
pub const PREVIEW_MAX_SIDE: u64 = 1600;
/// プレビューの画素数の上限。
pub const PREVIEW_MAX_PIXELS: u64 = 4_000_000;

/// 重なり部分の合成方法。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// 先に読み込んだ画像が下、後から読み込んだ画像が上。
    #[default]
    LoadOrder,
    /// 逆順。先に読み込んだ画像が上（基準画像が最上）。
    ReverseLoadOrder,
    /// 重なり部分を、各画像の中心からの距離の比で合成する。
    CenterWeighted,
}

impl BlendMode {
    pub const ALL: [Self; 3] = [
        Self::LoadOrder,
        Self::ReverseLoadOrder,
        Self::CenterWeighted,
    ];

    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::LoadOrder => t!("cmd.blend_load_order"),
            Self::ReverseLoadOrder => t!("cmd.blend_reverse"),
            Self::CenterWeighted => t!("cmd.blend_center"),
        }
    }

    pub fn hint(self) -> Cow<'static, str> {
        match self {
            Self::LoadOrder => t!("stitch.blend_hint_load"),
            Self::ReverseLoadOrder => t!("stitch.blend_hint_reverse"),
            Self::CenterWeighted => t!("stitch.blend_hint_center"),
        }
    }
}

/// スナップの方式。ユーザーが右パネルで選ぶ。初期値は構造スナップ。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapKind {
    /// 重なり領域の構造（局所コントラスト正規化 ZNCC）。
    #[default]
    Structure,
    /// 画像全体の周期構造（2 次元 FFT の位相）。
    Periodic,
}

impl SnapKind {
    pub const ALL: [Self; 2] = [Self::Structure, Self::Periodic];

    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Structure => t!("stitch.snap_kind_structure"),
            Self::Periodic => t!("stitch.snap_kind_periodic"),
        }
    }

    pub fn hint(self) -> Cow<'static, str> {
        match self {
            Self::Structure => t!("stitch.snap_hint_structure"),
            Self::Periodic => t!("stitch.snap_hint_periodic"),
        }
    }
}

/// 追加画像 1 枚分。位置は基準画像の画素単位（整数）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StitchImage {
    pub path: std::path::PathBuf,
    /// 基準画像の画素単位での左上位置。整数 px。
    #[serde(default)]
    pub offset: [i64; 2],
    /// 追加時に取得した実寸（nm/px）。`None` はスケール無し（px 等倍）。
    #[serde(default)]
    pub nm_per_px: Option<f64>,
}

/// 画像連結コマンドのデータ。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StitchData {
    #[serde(default)]
    pub images: Vec<StitchImage>,
    #[serde(default)]
    pub blend: BlendMode,
    /// 出力画素数の上限。`OUTPUT_LIMIT_CHOICES` のいずれか。
    #[serde(default = "default_max_output_pixels")]
    pub max_output_pixels: u64,
    /// スナップの方式。初期値は構造スナップ。
    #[serde(default)]
    pub snap_kind: SnapKind,
}

pub fn default_max_output_pixels() -> u64 {
    DEFAULT_MAX_OUTPUT_PIXELS
}

impl Default for StitchData {
    fn default() -> Self {
        Self {
            images: Vec::new(),
            blend: BlendMode::default(),
            max_output_pixels: DEFAULT_MAX_OUTPUT_PIXELS,
            snap_kind: SnapKind::default(),
        }
    }
}

impl StitchData {
    /// 保存ファイルを手で書き換えられても壊れないように値を直す。
    pub fn sanitize(&mut self) {
        self.max_output_pixels = nearest_output_limit(self.max_output_pixels);
        for im in &mut self.images {
            for v in &mut im.offset {
                *v = (*v).clamp(-1_000_000_000, 1_000_000_000);
            }
            if let Some(nm) = im.nm_per_px
                && (!nm.is_finite() || nm <= 0.0)
            {
                im.nm_per_px = None;
            }
        }
    }

    pub fn limit_mpx(&self) -> u64 {
        self.max_output_pixels / 1_000_000
    }
}

/// 出力上限として選べる値のうち、`v` に最も近いもの。同距離なら小さい方。
pub fn nearest_output_limit(v: u64) -> u64 {
    if v == 0 {
        return DEFAULT_MAX_OUTPUT_PIXELS;
    }
    let mut best = OUTPUT_LIMIT_CHOICES[0];
    let mut best_diff = u64::MAX;
    for &choice in &OUTPUT_LIMIT_CHOICES {
        let diff = v.abs_diff(choice);
        if diff < best_diff {
            best = choice;
            best_diff = diff;
        }
    }
    best
}

/// 基準画像・追加画像のスケールから、追加画像に掛ける倍率を求める。
/// どちらかにスケールが無い（または不正）なら `None`（= 1:1 px）。
pub fn requested_ratio(base_nm: Option<f64>, added_nm: Option<f64>) -> Option<f64> {
    match (base_nm, added_nm) {
        (Some(base), Some(added))
            if base.is_finite() && base > 0.0 && added.is_finite() && added > 0.0 =>
        {
            Some(added / base)
        }
        _ => None,
    }
}

/// 倍率が許容範囲（1/8〜8）か。
pub fn ratio_in_range(ratio: f64) -> bool {
    ratio.is_finite() && (MIN_SCALE_RATIO..=MAX_SCALE_RATIO).contains(&ratio)
}

/// 拡大縮小後の寸法を整数 px で返す。
///
/// `round(w * ratio)` / `round(h * ratio)` を各軸 1 回だけ行い、0 になる場合は
/// 1 px にクランプする。端数はここで消え、以後の配置・合成は整数演算になる。
/// 丸めによる実効倍率の差は画像全体で最大 0.5 px。
pub fn scaled_dimensions(width: u32, height: u32, ratio: f64) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width.max(1), height.max(1));
    }
    let ratio = if ratio.is_finite() && ratio > 0.0 {
        ratio
    } else {
        1.0
    };
    let round = |v: u32| ((v as f64) * ratio).round().clamp(1.0, u32::MAX as f64) as u32;
    (round(width), round(height))
}

/// 軸平行の整数矩形。座標・幅・高さはすべて i64（負の offset を許すため）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

impl RectI {
    pub fn new(x: i64, y: i64, w: u32, h: u32) -> Self {
        Self {
            x,
            y,
            w: w as i64,
            h: h as i64,
        }
    }

    pub fn from_parts(x: i64, y: i64, w: i64, h: i64) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i64 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(&self) -> i64 {
        self.y.saturating_add(self.h)
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn area(&self) -> i128 {
        if self.is_empty() {
            0
        } else {
            (self.w as i128) * (self.h as i128)
        }
    }

    pub fn intersection(&self, other: &Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        (x1 > x0 && y1 > y0).then(|| Self::from_parts(x0, y0, x1 - x0, y1 - y0))
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::from_parts(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn contains(&self, x: i64, y: i64) -> bool {
        !self.is_empty() && x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// 内側へ `n` px 縮める。空になったら `None`。
    pub fn shrink(&self, n: i64) -> Option<Self> {
        if self.is_empty() {
            return None;
        }
        let x0 = self.x + n;
        let y0 = self.y + n;
        let x1 = self.right() - n;
        let y1 = self.bottom() - n;
        (x1 > x0 && y1 > y0).then(|| Self::from_parts(x0, y0, x1 - x0, y1 - y0))
    }

    /// 外側へ `n` px 広げる。
    pub fn expand(&self, n: i64) -> Self {
        if self.is_empty() {
            return *self;
        }
        Self::from_parts(self.x - n, self.y - n, self.w + 2 * n, self.h + 2 * n)
    }

    pub fn center(&self) -> (f64, f64) {
        (
            self.x as f64 + self.w as f64 / 2.0,
            self.y as f64 + self.h as f64 / 2.0,
        )
    }

    /// 2 つの矩形の辺どうしの最短距離（重なっていれば 0）。周期スナップの
    /// 基準候補選びに使う。平方根は取らず、二乗のまま比較する。
    pub fn edge_gap_sq(&self, other: &Self) -> i128 {
        if self.intersection(other).is_some() {
            return 0;
        }
        let dx = if self.right() <= other.x {
            (other.x - self.right()) as i128
        } else if other.right() <= self.x {
            (self.x - other.right()) as i128
        } else {
            0
        };
        let dy = if self.bottom() <= other.y {
            (other.y - self.bottom()) as i128
        } else if other.bottom() <= self.y {
            (self.y - other.bottom()) as i128
        } else {
            0
        };
        dx * dx + dy * dy
    }
}

/// レイアウト上の追加画像 1 枚分。
#[derive(Clone, Debug)]
pub struct PlacedImage {
    /// 拡大縮小後の矩形（canvas px、整数）。
    pub rect: RectI,
    /// 適用した倍率（範囲外なら 1.0）。
    pub ratio: f64,
    /// 拡大縮小後の寸法。
    pub scaled: (u32, u32),
    /// この画像だけの問題（読み込み不可・倍率範囲外・単体で上限超過）。
    pub error: Option<String>,
}

/// 画像連結のレイアウト計算結果。
#[derive(Clone, Debug)]
pub struct Layout {
    pub base: RectI,
    /// `data.images` と同じ並び。
    pub images: Vec<PlacedImage>,
    /// 基準画像と有効な追加画像を合わせた union bbox。
    pub bbox: RectI,
    pub output: (u32, u32),
    pub output_pixels: u64,
    /// bbox が出力上限（画素数または一辺）を超えているか。ドラッグの可否に使う。
    pub bbox_over_limit: bool,
    /// 合計ソース画素数の上限を超えているか。
    pub total_over_limit: bool,
    /// コミットを止めるべきエラー（画像ごとのエラーを含む）。
    pub errors: Vec<String>,
}

impl Layout {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }
}

fn file_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// 画像の寸法だけを使ってレイアウトを計算する（ファイルは読まない）。
///
/// `dims[i]` は `data.images[i]` の元画像サイズ。`None` は読み込み不可。
/// エラーは `Layout::errors` に集め、値として成り立つ範囲で bbox を返す。
pub fn resolve_layout(
    data: &StitchData,
    base_size: (u32, u32),
    base_scale: Option<Scale>,
    dims: &[Option<(u32, u32)>],
) -> Layout {
    let base = RectI::new(0, 0, base_size.0, base_size.1);
    let base_nm = base_scale.map(|s| s.nm_per_px);
    let mut bbox = base;
    let mut images = Vec::with_capacity(data.images.len());
    let mut errors: Vec<String> = Vec::new();
    let mut total_source_pixels = if base.is_empty() {
        0
    } else {
        (base.w as u128 * base.h as u128).min(u64::MAX as u128) as u64
    };

    if base.is_empty() {
        errors.push(t!("stitch.err_no_base").into_owned());
    }

    for (i, im) in data.images.iter().enumerate() {
        let name = file_label(&im.path);
        let dim = dims.get(i).copied().flatten();
        let (scaled, ratio, mut error) = match dim {
            Some((w, h)) if w > 0 && h > 0 => {
                match requested_ratio(base_nm, im.nm_per_px) {
                    Some(r) if ratio_in_range(r) => (scaled_dimensions(w, h, r), r, None),
                    Some(r) => {
                        let error = t!("stitch.err_ratio", name = name, ratio = format!("{r:.2}"))
                            .into_owned();
                        // 表示は 1:1 で行い、巨大なリサイズを避ける。
                        (scaled_dimensions(w, h, 1.0), 1.0, Some(error))
                    }
                    None => (scaled_dimensions(w, h, 1.0), 1.0, None),
                }
            }
            Some(_) => (
                (1, 1),
                1.0,
                Some(t!("stitch.err_zero", name = name).into_owned()),
            ),
            None => (
                (0, 0),
                1.0,
                Some(t!("stitch.err_missing", name = name).into_owned()),
            ),
        };

        if error.is_none() {
            let px = scaled.0 as u64 * scaled.1 as u64;
            if scaled.0 as i64 > MAX_OUTPUT_SIDE || scaled.1 as i64 > MAX_OUTPUT_SIDE {
                error = Some(t!("stitch.err_side", side = MAX_OUTPUT_SIDE).into_owned());
            } else if px > data.max_output_pixels {
                error = Some(t!("stitch.err_too_large", name = name).into_owned());
            } else {
                total_source_pixels = total_source_pixels.saturating_add(px);
            }
        }

        let rect = RectI::new(im.offset[0], im.offset[1], scaled.0, scaled.1);
        if !rect.is_empty() {
            bbox = bbox.union(rect);
        }
        if let Some(e) = &error {
            errors.push(e.clone());
        }
        images.push(PlacedImage {
            rect,
            ratio,
            scaled,
            error,
        });
    }

    let w = bbox.w;
    let h = bbox.h;
    let output_pixels = if w > 0 && h > 0 {
        ((w as u128) * (h as u128)).min(u64::MAX as u128) as u64
    } else {
        0
    };
    let bbox_over_limit = w > MAX_OUTPUT_SIDE
        || h > MAX_OUTPUT_SIDE
        || (w > 0 && h > 0 && (w as u128) * (h as u128) > data.max_output_pixels as u128);
    if bbox_over_limit {
        errors.push(t!("stitch.err_output", w = w, h = h, limit = data.limit_mpx()).into_owned());
    }
    let total_over_limit =
        total_source_pixels > data.max_output_pixels.saturating_mul(MAX_SOURCE_FACTOR);
    if total_over_limit {
        errors.push(t!("stitch.err_total_sources").into_owned());
    }
    if data.images.len() > MAX_ADDED_IMAGES {
        errors.push(
            t!(
                "stitch.err_too_many",
                max = MAX_ADDED_IMAGES,
                total = MAX_ADDED_IMAGES + 1
            )
            .into_owned(),
        );
    }

    let output = if w > 0 && h > 0 && w <= u32::MAX as i64 && h <= u32::MAX as i64 {
        (w as u32, h as u32)
    } else {
        (0, 0)
    };

    Layout {
        base,
        images,
        bbox,
        output,
        output_pixels,
        bbox_over_limit,
        total_over_limit,
        errors,
    }
}

/// 新しい追加画像の既定位置。現在の union の右端に、幅の 1/8 だけ重ねて置く。
/// 縦は基準画像の中心に合わせる。
pub fn default_offset(base: RectI, bbox: RectI, scaled: (u32, u32)) -> [i64; 2] {
    let w = scaled.0 as i64;
    let h = scaled.1 as i64;
    let bbox = if bbox.is_empty() { base } else { bbox };
    let overlap = (bbox.w.min(w) / 8).max(1);
    let x = bbox.right() - overlap;
    let y = base.y + (base.h - h) / 2;
    [x, y]
}

fn convert_depth(v: u16, from: u8, to: u8) -> u16 {
    if from == to {
        v
    } else if from == 8 && to == 16 {
        (v as u32 * 257) as u16
    } else if from == 16 && to == 8 {
        v >> 8
    } else {
        v
    }
}

/// `sources` を `rects` の位置へ合成する。`sources[0]` が基準画像。
pub fn compose(
    sources: &[&Gray16],
    rects: &[RectI],
    blend: BlendMode,
    max_pixels: u64,
) -> Result<Gray16, String> {
    if sources.is_empty() || sources.len() != rects.len() {
        return Err(t!("stitch.err_no_base").into_owned());
    }
    let bbox = rects
        .iter()
        .copied()
        .reduce(RectI::union)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| t!("stitch.err_no_base").into_owned())?;
    let (w, h) = (bbox.w, bbox.h);
    if w > MAX_OUTPUT_SIDE || h > MAX_OUTPUT_SIDE {
        return Err(t!("stitch.err_side", side = MAX_OUTPUT_SIDE).into_owned());
    }
    let pixels = (w as u128) * (h as u128);
    if pixels > max_pixels as u128 {
        return Err(t!(
            "stitch.err_output",
            w = w,
            h = h,
            limit = max_pixels / 1_000_000
        )
        .into_owned());
    }
    let depth = sources.iter().map(|s| s.depth).max().unwrap_or(16);
    let max_value = if depth == 8 { 255.0 } else { 65535.0 };
    let mut out = Gray16::blank(w as u32, h as u32, depth);
    let out_w = w as usize;

    match blend {
        BlendMode::LoadOrder | BlendMode::ReverseLoadOrder => {
            let order: Vec<usize> = match blend {
                BlendMode::LoadOrder => (0..sources.len()).collect(),
                // 追加画像を逆順に塗り、最後に基準画像を塗る。
                _ => {
                    let mut order: Vec<usize> = (1..sources.len()).rev().collect();
                    order.push(0);
                    order
                }
            };
            use rayon::prelude::*;
            out.data
                .par_chunks_mut(out_w)
                .enumerate()
                .for_each(|(oy, row)| {
                    let cy = bbox.y + oy as i64;
                    for &si in &order {
                        let r = rects[si];
                        if cy < r.y || cy >= r.bottom() {
                            continue;
                        }
                        let x0 = r.x.max(bbox.x);
                        let x1 = r.right().min(bbox.right());
                        if x1 <= x0 {
                            continue;
                        }
                        let src = sources[si];
                        let sy = (cy - r.y) as usize;
                        let src_start = (x0 - r.x) as usize;
                        let out_start = (x0 - bbox.x) as usize;
                        let len = (x1 - x0) as usize;
                        let src_row = &src.data[sy * src.width as usize + src_start..][..len];
                        let dst = &mut row[out_start..out_start + len];
                        for (d, &v) in dst.iter_mut().zip(src_row) {
                            *d = convert_depth(v, src.depth, depth);
                        }
                    }
                });
        }
        BlendMode::CenterWeighted => {
            let centers: Vec<(f64, f64, f64)> = rects
                .iter()
                .map(|r| {
                    let (cx, cy) = r.center();
                    let r2 = ((r.w as f64 / 2.0).powi(2) + (r.h as f64 / 2.0).powi(2)).max(1e-9);
                    (cx, cy, r2)
                })
                .collect();
            use rayon::prelude::*;
            out.data
                .par_chunks_mut(out_w)
                .enumerate()
                .for_each(|(oy, row)| {
                    let cy = bbox.y + oy as i64;
                    let active: Vec<usize> = (0..sources.len())
                        .filter(|&i| {
                            let r = rects[i];
                            !r.is_empty() && cy >= r.y && cy < r.bottom()
                        })
                        .collect();
                    for (ox, dst) in row.iter_mut().enumerate() {
                        let cx = bbox.x + ox as i64;
                        let mut sum = 0.0f64;
                        let mut wsum = 0.0f64;
                        let mut fallback = 0u16;
                        for &si in &active {
                            let r = rects[si];
                            if cx < r.x || cx >= r.right() {
                                continue;
                            }
                            let v = convert_depth(
                                sources[si].at((cx - r.x) as u32, (cy - r.y) as u32),
                                sources[si].depth,
                                depth,
                            );
                            fallback = v;
                            let (ccx, ccy, r2) = centers[si];
                            let dx = cx as f64 + 0.5 - ccx;
                            let dy = cy as f64 + 0.5 - ccy;
                            let weight = (1.0 - (dx * dx + dy * dy) / r2).max(0.0);
                            sum += weight * v as f64;
                            wsum += weight;
                        }
                        *dst = if wsum > 1e-9 {
                            (sum / wsum).round().clamp(0.0, max_value) as u16
                        } else {
                            fallback
                        };
                    }
                });
        }
    }
    Ok(out)
}

/// 追加画像を実寸が一致するように拡大縮小する（整数 px に丸める）。
/// 呼び出し側で倍率の範囲と上限を確認してから呼ぶこと。
pub fn resize_to_canvas(image: &Gray16, ratio: f64) -> Gray16 {
    let (nw, nh) = scaled_dimensions(image.width, image.height, ratio);
    if nw == image.width && nh == image.height {
        return image.clone();
    }
    let src = image::ImageBuffer::<image::Luma<u16>, Vec<u16>>::from_raw(
        image.width,
        image.height,
        image.data.clone(),
    )
    .expect("data length always matches width * height");
    let filter = if ratio < 1.0 {
        image::imageops::FilterType::CatmullRom
    } else {
        image::imageops::FilterType::Triangle
    };
    let dst = image::imageops::resize(&src, nw, nh, filter);
    let mut data = dst.into_raw();
    // CatmullRom は 8bit の値を 255 より上へ振ることがある。`Gray16` の
    // 深度（8bit）と表示 LUT の範囲を壊さないよう、深度の最大値へ丸める。
    if image.depth == 8 {
        for v in &mut data {
            *v = (*v).min(255);
        }
    }
    Gray16::from_parts(nw, nh, image.depth, data)
}

/// `Command::Stitch` の適用処理。入力フレームの画像を基準に合成する。
pub fn compose_command(
    data: &StitchData,
    input: &Frame,
    cache: &mut HashMap<std::path::PathBuf, Arc<Gray16>>,
) -> Result<Frame, String> {
    if data.images.is_empty() {
        return Ok(input.clone());
    }
    if data.images.len() > MAX_ADDED_IMAGES {
        return Err(t!(
            "stitch.err_too_many",
            max = MAX_ADDED_IMAGES,
            total = MAX_ADDED_IMAGES + 1
        )
        .into_owned());
    }
    let mut loaded: Vec<Option<Arc<Gray16>>> = Vec::with_capacity(data.images.len());
    for im in &data.images {
        loaded.push(Some(load_image(&im.path, cache)?));
    }
    let dims: Vec<Option<(u32, u32)>> = loaded
        .iter()
        .map(|o| o.as_ref().map(|img| (img.width, img.height)))
        .collect();
    let layout = resolve_layout(
        data,
        (input.image.width, input.image.height),
        input.scale,
        &dims,
    );
    if !layout.errors.is_empty() {
        return Err(layout.errors.join(" / "));
    }

    let mut resized: Vec<Arc<Gray16>> = Vec::with_capacity(loaded.len());
    for (i, img) in loaded.iter().enumerate() {
        let img = img.as_ref().expect("layout が有効なら全画像が読めている");
        let ratio = layout.images[i].ratio;
        if (ratio - 1.0).abs() < 1e-9 {
            resized.push(img.clone());
        } else {
            resized.push(Arc::new(resize_to_canvas(img, ratio)));
        }
    }

    let mut sources: Vec<&Gray16> = Vec::with_capacity(resized.len() + 1);
    let mut rects: Vec<RectI> = Vec::with_capacity(resized.len() + 1);
    sources.push(input.image.as_ref());
    rects.push(layout.base);
    for (i, img) in resized.iter().enumerate() {
        sources.push(img.as_ref());
        rects.push(layout.images[i].rect);
    }
    let out = compose(&sources, &rects, data.blend, data.max_output_pixels)?;
    Ok(Frame {
        image: Arc::new(out),
        scale: input.scale,
    })
}

/// プレビューの縮小倍率。長辺と画素数の両方の上限を満たす最小の整数倍率。
pub fn preview_factor(bbox: RectI) -> u32 {
    if bbox.is_empty() {
        return 1;
    }
    let w = bbox.w.max(1) as u64;
    let h = bbox.h.max(1) as u64;
    let side = w.max(h);
    let pixels = w.saturating_mul(h);
    let by_side = side.div_ceil(PREVIEW_MAX_SIDE);
    let by_pixels = ((pixels as f64 / PREVIEW_MAX_PIXELS as f64).sqrt().ceil() as u64).max(1);
    by_side.max(by_pixels).clamp(1, u32::MAX as u64) as u32
}

/// 低解像度の合成プレビューを作る。`sources[0]` が基準画像。
/// 失敗したら `None`（呼び出し側は生画像表示へフォールバックする）。
pub fn build_preview(
    sources: &[Arc<Gray16>],
    rects: &[RectI],
    blend: BlendMode,
) -> Option<Arc<Gray16>> {
    if sources.is_empty() || sources.len() != rects.len() {
        return None;
    }
    let bbox = rects
        .iter()
        .copied()
        .reduce(RectI::union)
        .filter(|r| !r.is_empty())?;
    let factor = preview_factor(bbox);
    let mut small: Vec<Arc<Gray16>> = Vec::with_capacity(sources.len());
    let mut small_rects: Vec<RectI> = Vec::with_capacity(rects.len());
    for (img, rect) in sources.iter().zip(rects) {
        let scaled = if factor <= 1 {
            img.clone()
        } else {
            Arc::new(img.downsample_box(factor))
        };
        let f = factor as i64;
        small_rects.push(RectI::new(
            rect.x.div_euclid(f),
            rect.y.div_euclid(f),
            scaled.width,
            scaled.height,
        ));
        small.push(scaled);
    }
    let refs: Vec<&Gray16> = small.iter().map(|a| a.as_ref()).collect();
    compose(&refs, &small_rects, blend, PREVIEW_MAX_PIXELS)
        .ok()
        .map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(width: u32, height: u32, depth: u8, f: impl Fn(u32, u32) -> u16) -> Gray16 {
        let mut data = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height {
            for x in 0..width {
                data.push(f(x, y));
            }
        }
        Gray16::from_parts(width, height, depth, data)
    }

    fn uniform(width: u32, height: u32, depth: u8, v: u16) -> Gray16 {
        gray(width, height, depth, |_, _| v)
    }

    fn image(path: &str) -> StitchImage {
        StitchImage {
            path: path.into(),
            offset: [0, 0],
            nm_per_px: None,
        }
    }

    fn base_frame(img: Gray16) -> Frame {
        Frame::new(Arc::new(img))
    }

    fn data(images: Vec<StitchImage>, max: u64) -> StitchData {
        StitchData {
            images,
            blend: BlendMode::LoadOrder,
            max_output_pixels: max,
            snap_kind: SnapKind::default(),
        }
    }

    /// 512 px を 0.289 倍すると 148 px（四捨五入）になること。
    #[test]
    fn scaled_dimensions_rounds_to_integer() {
        assert_eq!(scaled_dimensions(512, 512, 0.289), (148, 148));
        // 3 * 1.5 = 4.5 は 0 から遠い方へ丸めて 5。
        assert_eq!(scaled_dimensions(3, 3, 1.5), (5, 5));
        // 極端に小さい倍率でも 1 px を下回らない。
        assert_eq!(scaled_dimensions(2, 2, 0.1), (1, 1));
    }

    #[test]
    fn nearest_output_limit_snaps_to_choices() {
        assert_eq!(nearest_output_limit(0), 100_000_000);
        assert_eq!(nearest_output_limit(150_000_000), 100_000_000);
        assert_eq!(nearest_output_limit(300_000_000), 200_000_000);
        assert_eq!(nearest_output_limit(399_000_000), 400_000_000);
        assert_eq!(nearest_output_limit(999_999_999), 400_000_000);
    }

    #[test]
    fn ratio_uses_added_over_base_and_requires_both() {
        assert_eq!(requested_ratio(Some(0.1), Some(0.2)), Some(2.0));
        assert_eq!(requested_ratio(Some(0.2), Some(0.1)), Some(0.5));
        assert_eq!(requested_ratio(Some(0.1), None), None);
        assert_eq!(requested_ratio(None, Some(0.1)), None);
        assert!(!ratio_in_range(8.5));
        assert!(ratio_in_range(8.0));
    }

    #[test]
    fn layout_handles_negative_offsets_and_union() {
        let mut im = image("a.tif");
        im.offset = [-10, 5];
        let d = data(vec![im], 100_000_000);
        let layout = resolve_layout(&d, (100, 50), Some(Scale::new(0.1)), &[Some((20, 20))]);
        assert!(layout.errors.is_empty());
        assert_eq!(layout.bbox.x, -10);
        assert_eq!(layout.bbox.y, 0);
        assert_eq!(layout.output, (110, 50));
    }

    #[test]
    fn layout_rejects_out_of_range_ratio() {
        let mut im = image("a.tif");
        im.nm_per_px = Some(1.0);
        let d = data(vec![im], 100_000_000);
        let layout = resolve_layout(
            &d,
            (100, 100),
            Some(Scale::new(0.1)), // ratio = 10
            &[Some((20, 20))],
        );
        assert!(!layout.errors.is_empty());
        // 表示は 1:1 に落とす。
        assert_eq!(layout.images[0].ratio, 1.0);
    }

    #[test]
    fn layout_rejects_over_limit_and_too_many() {
        let mut many = Vec::new();
        for i in 0..16 {
            let mut im = image(&format!("{i}.tif"));
            im.offset = [i as i64 * 100, 0];
            many.push(im);
        }
        let d = data(many, 100_000_000);
        let dims: Vec<Option<(u32, u32)>> = (0..16).map(|_| Some((100, 100))).collect();
        let layout = resolve_layout(&d, (100, 100), None, &dims);
        assert!(!layout.errors.is_empty());
        assert!(layout.images.len() == 16);
        // 出力上限を極端に小さくすると bbox_over_limit になる。
        let mut im = image("a.tif");
        im.offset = [0, 0];
        let d = data(vec![im], 1_000_000);
        let layout = resolve_layout(&d, (2000, 2000), None, &[Some((2000, 2000))]);
        assert!(layout.bbox_over_limit);
    }

    /// 8bit 画像の縮小で CatmullRom が 255 を超えても、深度を壊さないこと。
    #[test]
    fn resize_keeps_8bit_range() {
        let img = gray(64, 64, 8, |x, y| ((x * 7 + y * 13) % 256) as u16);
        let out = resize_to_canvas(&img, 0.37);
        assert_eq!(out.depth, 8);
        assert!(out.data.iter().all(|&v| v <= 255));
    }

    #[test]
    fn compose_load_order_and_reverse() {
        let base = uniform(2, 2, 16, 100);
        let add = uniform(2, 2, 16, 200);
        let rects = [RectI::new(0, 0, 2, 2), RectI::new(1, 0, 2, 2)];
        let sources = [&base, &add];
        let load = compose(&sources, &rects, BlendMode::LoadOrder, 100).unwrap();
        assert_eq!(load.width, 3);
        assert_eq!(load.at(1, 0), 200, "後の画像が上");
        assert_eq!(load.at(0, 0), 100);
        let reverse = compose(&sources, &rects, BlendMode::ReverseLoadOrder, 100).unwrap();
        assert_eq!(reverse.at(1, 0), 100, "基準画像が最上");
        assert_eq!(reverse.at(2, 0), 200);
    }

    #[test]
    fn compose_center_weighted_full_overlap_is_average() {
        let base = uniform(1, 1, 16, 100);
        let add = uniform(1, 1, 16, 200);
        let rects = [RectI::new(0, 0, 1, 1), RectI::new(0, 0, 1, 1)];
        let sources = [&base, &add];
        let out = compose(&sources, &rects, BlendMode::CenterWeighted, 100).unwrap();
        // どちらも中心距離 0、重み 1 なので単純平均。
        assert_eq!(out.at(0, 0), 150);
    }

    #[test]
    fn compose_mixed_depth_normalizes() {
        let base = uniform(1, 1, 8, 10);
        let add = uniform(1, 1, 16, 40_000);
        let rects = [RectI::new(0, 0, 1, 1), RectI::new(1, 0, 1, 1)];
        let sources = [&base, &add];
        let out = compose(&sources, &rects, BlendMode::LoadOrder, 100).unwrap();
        assert_eq!(out.depth, 16);
        assert_eq!(out.at(0, 0), 10 * 257);
        assert_eq!(out.at(1, 0), 40_000);
    }

    #[test]
    fn compose_command_without_images_returns_input() {
        let frame = base_frame(uniform(3, 3, 16, 7));
        let d = StitchData::default();
        let mut cache = HashMap::new();
        let out = compose_command(&d, &frame, &mut cache).unwrap();
        assert!(Arc::ptr_eq(&out.image, &frame.image));
    }

    #[test]
    fn compose_command_reports_missing_file() {
        let frame = base_frame(uniform(3, 3, 16, 7));
        let mut im = image("C:/__nanomeasure_missing__/x.tif");
        im.offset = [3, 0];
        let d = data(vec![im], 100_000_000);
        let mut cache = HashMap::new();
        let err = compose_command(&d, &frame, &mut cache)
            .err()
            .expect("存在しないファイルはエラーになる");
        assert!(err.contains("x.tif"), "{err}");
    }

    #[test]
    fn preview_respects_limits() {
        let base = uniform(4000, 2000, 16, 100);
        let rects = [RectI::new(0, 0, 4000, 2000)];
        let sources = [Arc::new(base)];
        let preview = build_preview(&sources, &rects, BlendMode::LoadOrder).unwrap();
        assert!(preview.width <= PREVIEW_MAX_SIDE as u32);
        assert!((preview.width as u64) * (preview.height as u64) <= PREVIEW_MAX_PIXELS);
    }

    #[test]
    fn sanitize_snaps_values() {
        let mut d = StitchData {
            images: vec![StitchImage {
                path: "a.tif".into(),
                offset: [0, 0],
                nm_per_px: Some(f64::NAN),
            }],
            blend: BlendMode::LoadOrder,
            max_output_pixels: 150_000_000,
            snap_kind: SnapKind::Structure,
        };
        d.sanitize();
        assert_eq!(d.max_output_pixels, 100_000_000);
        assert_eq!(d.images[0].nm_per_px, None);
    }
}
