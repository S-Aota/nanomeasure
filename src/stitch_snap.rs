//! 画像連結の位置合わせ（スナップ）。
//!
//! 方式はユーザーが選ぶ（初期値は構造スナップ）。
//!
//! - 構造スナップ: 重なり領域の局所コントラスト正規化 ZNCC で構造を合わせる。
//! - 周期スナップ: 画像全体の 2 次元 FFT の位相で周期的な構造（格子縞など）を
//!   連続させる。
//!
//! どちらも選択画像の「今の位置からの移動量（canvas px）」を返す。

use std::f64::consts::TAU;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;

use crate::gray::Gray16;
use crate::stitch::{RectI, SnapKind};

/// 構造スナップの探索半径（canvas px）。
const SEARCH_RADIUS: i64 = 16;
/// 構造スナップの評価領域の一辺の目安（作業解像度）。
const STRUCTURE_EVAL_SIDE: i64 = 256;
/// 局所正規化の窓半径（作業解像度の px）。
const NORMALIZE_RADIUS: usize = 3;
/// 構造スナップを成功とみなす最低 ZNCC。
/// ユーザー要望で、弱い一致でも移動するように低めに設定している。
const STRUCTURE_MIN_SCORE: f64 = 0.05;
/// 周期スナップで使うピーク数。
const PERIODIC_PEAKS: usize = 3;
/// 周波数ピーク候補として保持する局所最大の数（上位から分離して選ぶ）。
const PERIODIC_TOP_CANDIDATES: usize = 64;
/// 周期スナップの探索半径の上限。
const PERIODIC_SEARCH_MAX: i64 = 128;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapOutcome {
    /// 選択画像の現在位置に足す移動量（canvas px、整数）。
    pub delta: [i64; 2],
    pub score: f32,
    pub kind: SnapKind,
}

/// 選択画像を基準画像に合わせる移動量を求める。
pub fn snap(
    selected: &Gray16,
    reference: &Gray16,
    selected_rect: RectI,
    reference_rect: RectI,
    kind: SnapKind,
) -> Option<SnapOutcome> {
    match kind {
        SnapKind::Structure => structure_snap(selected, reference, selected_rect, reference_rect),
        SnapKind::Periodic => periodic_snap(selected, reference, selected_rect, reference_rect),
    }
}

// ---------------------------------------------------------------- 構造スナップ

/// 構造スナップの評価領域。重なりが小さすぎて評価できない場合は `None`。
fn structure_eval_rect(selected: RectI, reference: RectI) -> Option<RectI> {
    let overlap = selected.intersection(&reference)?;
    // 候補を ±R 動かしても評価点が両画像の内側に残るよう削る。粗探索の
    // 結果 ±step をフル解像度で詰めるため、大きい重なりでは多めに削る。
    let erode = if overlap.w >= 128 && overlap.h >= 128 {
        2 * SEARCH_RADIUS + 2
    } else {
        SEARCH_RADIUS + 2
    };
    let eval = overlap.shrink(erode)?;
    (eval.w >= 16 && eval.h >= 16).then_some(eval)
}

/// 構造スナップで比較できるだけの重なりがあるか（右パネルの注意表示用）。
pub fn structure_available(selected: RectI, reference: RectI) -> bool {
    structure_eval_rect(selected, reference).is_some()
}

fn structure_snap(
    selected: &Gray16,
    reference: &Gray16,
    selected_rect: RectI,
    reference_rect: RectI,
) -> Option<SnapOutcome> {
    let eval = structure_eval_rect(selected_rect, reference_rect)?;
    // 評価領域が 256×256 程度になるように間引く。間引きすぎて探索半径が
    // 評価領域の外へはみ出さないよう、step は探索半径以下に抑える。
    let mut step = ((eval.area() as f64) / (STRUCTURE_EVAL_SIDE * STRUCTURE_EVAL_SIDE) as f64)
        .sqrt()
        .ceil() as i64;
    step = step.clamp(1, SEARCH_RADIUS);
    let mut ew = (eval.w / step) as usize;
    let mut eh = (eval.h / step) as usize;
    if ew < 16 || eh < 16 {
        // 間引きすぎたら等倍でやり直す。
        step = 1;
        ew = eval.w as usize;
        eh = eval.h as usize;
    }
    // 粗探索は step の倍数だけ動かし、最後にフル解像度で ±step を詰める。
    let coarse_radius = (SEARCH_RADIUS / step) * step;
    let coarse_steps = coarse_radius / step;

    // 基準側の評価領域（固定）。
    let ref_vals = extract_patch(reference, reference_rect, eval.x, eval.y, ew, eh, step);
    let mut ref_norm = ref_vals;
    normalize_patch(&mut ref_norm, ew, eh, NORMALIZE_RADIUS);
    let ref_norm2: f64 = ref_norm.iter().map(|&v| (v as f64) * (v as f64)).sum();
    if ref_norm2 <= 1e-9 {
        return None;
    }

    // 選択側は ±coarse_radius 動かした分まで含めて一度に正規化する。
    let exp = eval.expand(coarse_radius);
    let sel_pad = (coarse_radius / step) as usize;
    let sel_w = ew + 2 * sel_pad;
    let sel_h = eh + 2 * sel_pad;
    let mut sel_norm = extract_patch(selected, selected_rect, exp.x, exp.y, sel_w, sel_h, step);
    normalize_patch(&mut sel_norm, sel_w, sel_h, NORMALIZE_RADIUS);

    let mut best = None::<(f64, i64, i64)>;
    for ky in -coarse_steps..=coarse_steps {
        for kx in -coarse_steps..=coarse_steps {
            // dx は「選択画像を動かす量」。動かした後の画像は元の位置の
            // p - dx を参照するので、選択側パッチの添字は逆符号になる。
            let ox = sel_pad as i64 - kx;
            let oy = sel_pad as i64 - ky;
            if ox < 0 || oy < 0 || ox as usize >= sel_w || oy as usize >= sel_h {
                continue;
            }
            let score = zncc(
                &ref_norm,
                ew,
                eh,
                ref_norm2,
                &sel_norm,
                sel_w,
                ox as usize,
                oy as usize,
            );
            let dx = kx * step;
            let dy = ky * step;
            // 同じスコアなら現在位置に近い方を選ぶ。
            let scored = score - 1e-6 * ((dx * dx + dy * dy) as f64);
            if best.is_none_or(|(b, _, _)| scored > b) {
                best = Some((scored, dx, dy));
            }
        }
    }
    let (_, best_dx, best_dy) = best?;

    // フル解像度で ±step を詰める。評価領域が大きい場合は中央の
    // 256×256 程度に限る（全画素で再探索すると遅くなるため）。
    let (mut dx, mut dy) = (best_dx, best_dy);
    let mut best_score;
    if step > 1 {
        let side = STRUCTURE_EVAL_SIDE;
        let cw = eval.w.min(side);
        let ch = eval.h.min(side);
        let full = RectI::from_parts(
            eval.x + (eval.w - cw) / 2,
            eval.y + (eval.h - ch) / 2,
            cw,
            ch,
        );
        let fw = full.w as usize;
        let fh = full.h as usize;
        let mut fref = extract_patch(reference, reference_rect, full.x, full.y, fw, fh, 1);
        normalize_patch(&mut fref, fw, fh, NORMALIZE_RADIUS);
        let fref2: f64 = fref.iter().map(|&v| (v as f64) * (v as f64)).sum();
        if fref2 <= 1e-9 {
            return None;
        }
        // 粗探索の最良位置 best の周り ±step を、フル解像度で詰める。
        // 選択側パッチは full - best ± step を覆うように取る。
        let pad = step;
        let fexp = RectI::from_parts(
            full.x - best_dx - pad,
            full.y - best_dy - pad,
            (fw as i64) + 2 * pad,
            (fh as i64) + 2 * pad,
        );
        let f_sel_w = fw + 2 * pad as usize;
        let f_sel_h = fh + 2 * pad as usize;
        let mut fsel = extract_patch(selected, selected_rect, fexp.x, fexp.y, f_sel_w, f_sel_h, 1);
        normalize_patch(&mut fsel, f_sel_w, f_sel_h, NORMALIZE_RADIUS);
        let mut refined = None::<(f64, i64, i64)>;
        for yy in -step..=step {
            for xx in -step..=step {
                let cand_x = best_dx + xx;
                let cand_y = best_dy + yy;
                let ox = pad - xx;
                let oy = pad - yy;
                if ox < 0 || oy < 0 || ox as usize >= f_sel_w || oy as usize >= f_sel_h {
                    continue;
                }
                let score = zncc(
                    &fref,
                    fw,
                    fh,
                    fref2,
                    &fsel,
                    f_sel_w,
                    ox as usize,
                    oy as usize,
                );
                let scored = score - 1e-6 * ((cand_x * cand_x + cand_y * cand_y) as f64);
                if refined.is_none_or(|(b, _, _)| scored > b) {
                    refined = Some((scored, cand_x, cand_y));
                }
            }
        }
        let (scored, rx, ry) = refined?;
        best_score = scored;
        dx = rx;
        dy = ry;
    } else {
        best_score = best.map(|b| b.0).unwrap_or(0.0);
    }
    // 距離ペナルティの分を戻して、生の ZNCC を報告する。
    best_score += 1e-6 * ((dx * dx + dy * dy) as f64);
    if best_score < STRUCTURE_MIN_SCORE {
        return None;
    }
    Some(SnapOutcome {
        delta: [dx, dy],
        score: best_score as f32,
        kind: SnapKind::Structure,
    })
}

/// `img` の `rect` 上で、canvas 座標 `(ox, oy)` から `w×h` 点を `step` 間隔で
/// 取り出す。各点は `step×step` のブロック平均。行優先の f32。
fn extract_patch(
    img: &Gray16,
    rect: RectI,
    ox: i64,
    oy: i64,
    w: usize,
    h: usize,
    step: i64,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(w * h);
    let lx0 = ox - rect.x;
    let ly0 = oy - rect.y;
    for y in 0..h {
        for x in 0..w {
            let lx = lx0 + (x as i64) * step;
            let ly = ly0 + (y as i64) * step;
            out.push(sample_block(img, lx, ly, step) as f32);
        }
    }
    out
}

/// 画像の局所座標 `(x, y)` から `step×step` の平均値（範囲外は端でクランプ）。
fn sample_block(img: &Gray16, x: i64, y: i64, step: i64) -> f64 {
    if img.width == 0 || img.height == 0 {
        return 0.0;
    }
    if step <= 1 {
        let x = x.clamp(0, img.width as i64 - 1) as u32;
        let y = y.clamp(0, img.height as i64 - 1) as u32;
        return img.at(x, y) as f64;
    }
    let x0 = x.clamp(0, img.width as i64 - 1);
    let y0 = y.clamp(0, img.height as i64 - 1);
    let x1 = (x0 + step).min(img.width as i64);
    let y1 = (y0 + step).min(img.height as i64);
    let mut sum = 0u64;
    let mut n = 0u64;
    for yy in y0..y1 {
        for xx in x0..x1 {
            sum += img.at(xx as u32, yy as u32) as u64;
            n += 1;
        }
    }
    if n == 0 { 0.0 } else { sum as f64 / n as f64 }
}

/// 局所平均・局所標準偏差で正規化する（コントラスト差にロバストにする）。
fn normalize_patch(vals: &mut [f32], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let iw = w + 1;
    let ih = h + 1;
    let mut sum = vec![0f64; iw * ih];
    let mut sum2 = vec![0f64; iw * ih];
    for y in 0..h {
        for x in 0..w {
            let v = vals[y * w + x] as f64;
            sum[(y + 1) * iw + x + 1] =
                v + sum[y * iw + x + 1] + sum[(y + 1) * iw + x] - sum[y * iw + x];
            sum2[(y + 1) * iw + x + 1] =
                v * v + sum2[y * iw + x + 1] + sum2[(y + 1) * iw + x] - sum2[y * iw + x];
        }
    }
    let r = radius as i64;
    for y in 0..h {
        for x in 0..w {
            let x0 = (x as i64 - r).max(0) as usize;
            let y0 = (y as i64 - r).max(0) as usize;
            let x1 = ((x as i64 + r + 1).min(w as i64)) as usize;
            let y1 = ((y as i64 + r + 1).min(h as i64)) as usize;
            let n = ((x1 - x0) * (y1 - y0)) as f64;
            if n <= 0.0 {
                continue;
            }
            let s = rect_sum(&sum, iw, x0, y0, x1, y1);
            let s2 = rect_sum(&sum2, iw, x0, y0, x1, y1);
            let mean = s / n;
            let var = (s2 / n - mean * mean).max(0.0);
            vals[y * w + x] = ((vals[y * w + x] as f64 - mean) / (var.sqrt() + 1e-6)) as f32;
        }
    }
}

fn rect_sum(integral: &[f64], stride: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
    integral[y1 * stride + x1] + integral[y0 * stride + x0]
        - integral[y0 * stride + x1]
        - integral[y1 * stride + x0]
}

/// 固定評価領域上での ZNCC。`sel` は `(ox, oy)` から評価領域が始まる。
fn zncc(
    ref_norm: &[f32],
    rw: usize,
    rh: usize,
    ref_norm2: f64,
    sel_norm: &[f32],
    sel_w: usize,
    ox: usize,
    oy: usize,
) -> f64 {
    let mut dot = 0.0f64;
    let mut sel2 = 0.0f64;
    for y in 0..rh {
        let rrow = &ref_norm[y * rw..y * rw + rw];
        let srow = &sel_norm[(y + oy) * sel_w + ox..(y + oy) * sel_w + ox + rw];
        for (&a, &b) in rrow.iter().zip(srow) {
            let a = a as f64;
            let b = b as f64;
            dot += a * b;
            sel2 += b * b;
        }
    }
    if ref_norm2 <= 1e-9 || sel2 <= 1e-9 {
        0.0
    } else {
        dot / (ref_norm2.sqrt() * sel2.sqrt())
    }
}

// ---------------------------------------------------------------- 周期スナップ

struct Peak {
    /// cycles / canvas px。
    gx: f64,
    gy: f64,
    /// 基準側の複素係数と振幅。
    a: Complex32,
    ma: f32,
    /// 選択側の複素係数と振幅。
    b: Complex32,
    mb: f32,
}

/// 基準側のスペクトルから選んだ候補ピーク（選択側の係数は後で読む）。
struct RefPeak {
    u: usize,
    v: usize,
    /// cycles / canvas px。
    gx: f64,
    gy: f64,
    a: Complex32,
    ma: f32,
}

fn periodic_snap(
    selected: &Gray16,
    reference: &Gray16,
    selected_rect: RectI,
    reference_rect: RectI,
) -> Option<SnapOutcome> {
    if selected.width == 0 || selected.height == 0 || reference.width == 0 || reference.height == 0
    {
        return None;
    }
    // 一様な画像では Hann 窓そのものがスペクトルを作ってしまうので、
    // 画像全体に構造（分散）があることを先に確かめる。
    if image_variance(selected) < 1e-6 || image_variance(reference) < 1e-6 {
        return None;
    }

    // 画像全体を、両画像に共通の矩形 FFT サイズへセンタリングして入れる。
    // 周波数ビンと Hann 窓を共通にするため、画像サイズが違う場合は
    // 共通サイズの中央に配置し、周囲をゼロで埋める。
    let n_w = (reference.width.max(selected.width) as usize).checked_next_power_of_two()?;
    let n_h = (reference.height.max(selected.height) as usize).checked_next_power_of_two()?;
    let ref_pad = (
        (n_w as u32 - reference.width) / 2,
        (n_h as u32 - reference.height) / 2,
    );
    let sel_pad = (
        (n_w as u32 - selected.width) / 2,
        (n_h as u32 - selected.height) / 2,
    );

    let mut fa = padded_windowed(reference, n_w, n_h, ref_pad.0, ref_pad.1);
    fft2(&mut fa, n_w, n_h);
    let ref_peaks = find_reference_peaks(&fa, n_w, n_h);
    drop(fa);
    if ref_peaks.is_empty() {
        return None;
    }
    let mut fb = padded_windowed(selected, n_w, n_h, sel_pad.0, sel_pad.1);
    fft2(&mut fb, n_w, n_h);
    let peaks = make_peaks(&ref_peaks, &fb, n_w);
    drop(fb);
    if peaks.is_empty() {
        return None;
    }

    // FFT 係数の位相はパディングした配列の原点基準。画像はその内側の
    // 中央に置かれているので、パディングのぶんだけ canvas 座標をずらす。
    let p_ref = (
        reference_rect.x - ref_pad.0 as i64,
        reference_rect.y - ref_pad.1 as i64,
    );
    let p_sel = (
        selected_rect.x - sel_pad.0 as i64,
        selected_rect.y - sel_pad.1 as i64,
    );

    // 探索半径は最大周期の 2 倍程度。現在位置から近い解を選ぶ。
    let max_period = peaks
        .iter()
        .map(|p| 1.0 / (p.gx * p.gx + p.gy * p.gy).sqrt())
        .fold(0.0f64, f64::max);
    let radius = ((2.0 * max_period).ceil() as i64).clamp(16, PERIODIC_SEARCH_MAX);
    let mut best = None::<(f64, i64, i64, f64)>;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let raw = phase_score(&peaks, p_ref, p_sel, dx, dy);
            let penalty = 0.01 * ((dx * dx + dy * dy) as f64) / ((2 * radius * radius) as f64);
            let scored = raw - penalty;
            if best.is_none_or(|(b, _, _, _)| scored > b) {
                best = Some((scored, dx, dy, raw));
            }
        }
    }
    let (_, dx, dy, raw) = best?;
    if raw < 0.2 {
        return None;
    }
    Some(SnapOutcome {
        delta: [dx, dy],
        score: raw as f32,
        kind: SnapKind::Periodic,
    })
}

/// 画像全体を共通サイズの配列の中央へコピーし、画像の大きさの Hann 窓を掛ける。
/// 窓は画像の境界で 0 になるので、画像端の不連続によるスペクトル漏れを抑える。
/// はみ出したパディング部分はゼロのままにする。
fn padded_windowed(img: &Gray16, n_w: usize, n_h: usize, pad_x: u32, pad_y: u32) -> Vec<Complex32> {
    let wx = hann_window(img.width as usize);
    let wy = hann_window(img.height as usize);
    let mut buf = vec![Complex32::ZERO; n_w * n_h];
    for y in 0..img.height {
        for x in 0..img.width {
            let idx = (pad_y as usize + y as usize) * n_w + pad_x as usize + x as usize;
            let v = img.at(x, y) as f32 * wx[x as usize] * wy[y as usize];
            buf[idx] = Complex32::new(v, 0.0);
        }
    }
    buf
}

/// 画像全体の分散（実部のみ）。一様な画像の判定に使う。
fn image_variance(img: &Gray16) -> f64 {
    if img.data.is_empty() {
        return 0.0;
    }
    let n = img.data.len() as f64;
    let mean = img.data.iter().map(|&v| v as f64).sum::<f64>() / n;
    img.data
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n
}

/// 1 次元の Hann 窓。長さ 1 以下なら 1。
fn hann_window(n: usize) -> Vec<f32> {
    if n < 2 {
        return vec![1.0; n];
    }
    (0..n)
        .map(|i| 0.5 - 0.5 * (TAU * i as f64 / (n - 1) as f64).cos() as f32)
        .collect()
}

/// 2 次元 FFT（行 → 列）。`buf` は行優先の `n_w × n_h`。
fn fft2(buf: &mut [Complex32], n_w: usize, n_h: usize) {
    let mut planner = FftPlanner::<f32>::new();
    let row_fft = planner.plan_fft_forward(n_w);
    for y in 0..n_h {
        row_fft.process(&mut buf[y * n_w..(y + 1) * n_w]);
    }
    let col_fft = planner.plan_fft_forward(n_h);
    let mut col = vec![Complex32::ZERO; n_h];
    for x in 0..n_w {
        for (y, c) in col.iter_mut().enumerate() {
            *c = buf[y * n_w + x];
        }
        col_fft.process(&mut col);
        for (y, c) in col.iter().enumerate() {
            buf[y * n_w + x] = *c;
        }
    }
}

/// FFT のインデックスを符号付き周波数（cycles / canvas px）にする。
fn signed_freq(i: usize, n: usize) -> f64 {
    if i <= n / 2 {
        i as f64 / n as f64
    } else {
        (i as f64 - n as f64) / n as f64
    }
}

/// 循環方向のビン距離。
fn wrap_dist(a: usize, b: usize, n: usize) -> usize {
    let d = a.abs_diff(b);
    d.min(n.saturating_sub(d))
}

/// 基準側の振幅スペクトルから、周期スナップに使う候補ピークを
/// 振幅の大きい順に最大 `PERIODIC_PEAKS` 個選ぶ。
fn find_reference_peaks(fa: &[Complex32], n_w: usize, n_h: usize) -> Vec<RefPeak> {
    let low = 1.0 / 64.0;
    let high = 0.45;
    let mag = |u: usize, v: usize| -> f32 {
        let c = fa[v * n_w + u];
        (c.re * c.re + c.im * c.im).sqrt()
    };
    let mut mags = vec![0f32; n_w * n_h];
    let mut valid = Vec::new();
    for v in 0..n_h {
        for u in 0..n_w {
            if u == 0 && v == 0 {
                continue;
            }
            let fu = signed_freq(u, n_w);
            let fv = signed_freq(v, n_h);
            let g2 = fu * fu + fv * fv;
            if g2 < low * low || g2 > high * high {
                continue;
            }
            let ma = mag(u, v);
            mags[v * n_w + u] = ma;
            valid.push(ma);
        }
    }
    if valid.is_empty() {
        return Vec::new();
    }
    let mid = valid.len() / 2;
    let (_, med, _) = valid.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    let median = *med;

    // 局所最大を走査し、上位 PERIODIC_TOP_CANDIDATES 個だけ保持する。
    // 画像全体ではノイズ由来の局所最大が大量に出るため、全件は溜めない。
    let mut top: Vec<(usize, usize, f32)> = Vec::with_capacity(PERIODIC_TOP_CANDIDATES);
    for v in 0..n_h {
        for u in 0..n_w {
            let ma = mags[v * n_w + u];
            if ma <= 0.0 || ma < median * 3.0 {
                continue;
            }
            let mut is_max = true;
            for dv in -1i64..=1 {
                for du in -1i64..=1 {
                    if du == 0 && dv == 0 {
                        continue;
                    }
                    let uu = (u as i64 + du).rem_euclid(n_w as i64) as usize;
                    let vv = (v as i64 + dv).rem_euclid(n_h as i64) as usize;
                    if mags[vv * n_w + uu] > ma {
                        is_max = false;
                        break;
                    }
                }
                if !is_max {
                    break;
                }
            }
            if !is_max {
                continue;
            }
            if top.len() < PERIODIC_TOP_CANDIDATES {
                top.push((u, v, ma));
            } else {
                let (mut min_idx, mut min_mag) = (0usize, top[0].2);
                for (i, c) in top.iter().enumerate() {
                    if c.2 < min_mag {
                        min_idx = i;
                        min_mag = c.2;
                    }
                }
                if ma > min_mag {
                    top[min_idx] = (u, v, ma);
                }
            }
        }
    }
    top.sort_by(|a, b| b.2.total_cmp(&a.2));

    let mut chosen = Vec::new();
    let mut peaks = Vec::new();
    for (u, v, ma) in top {
        if chosen
            .iter()
            .any(|&(cu, cv)| wrap_dist(u, cu, n_w) < 3 && wrap_dist(v, cv, n_h) < 3)
        {
            continue;
        }
        chosen.push((u, v));
        peaks.push(RefPeak {
            u,
            v,
            gx: signed_freq(u, n_w),
            gy: signed_freq(v, n_h),
            a: fa[v * n_w + u],
            ma,
        });
        if peaks.len() >= PERIODIC_PEAKS {
            break;
        }
    }
    peaks
}

/// 選択側の同じビンの係数を読み、振幅が十分あるものだけを Peak にする。
fn make_peaks(ref_peaks: &[RefPeak], fb: &[Complex32], n_w: usize) -> Vec<Peak> {
    let mut peaks = Vec::new();
    for rp in ref_peaks {
        let b = fb[rp.v * n_w + rp.u];
        let mb = (b.re * b.re + b.im * b.im).sqrt();
        if mb < rp.ma * 0.1 {
            continue;
        }
        peaks.push(Peak {
            gx: rp.gx,
            gy: rp.gy,
            a: rp.a,
            ma: rp.ma,
            b,
            mb,
        });
        if peaks.len() >= PERIODIC_PEAKS {
            break;
        }
    }
    peaks
}

/// 各ピークの位相を揃える候補移動量のスコア（重み付き平均、[-1, 1]）。
fn phase_score(peaks: &[Peak], p_ref: (i64, i64), p_sel: (i64, i64), dx: i64, dy: i64) -> f64 {
    let mut sum = 0.0f64;
    let mut wsum = 0.0f64;
    for p in peaks {
        let px = (p_sel.0 - p_ref.0 + dx) as f64;
        let py = (p_sel.1 - p_ref.1 + dy) as f64;
        let phase = TAU * (p.gx * px + p.gy * py);
        let phase = phase.rem_euclid(TAU);
        let rot = Complex32::new(phase.cos() as f32, phase.sin() as f32);
        let val = (p.a * p.b.conj() * rot).re as f64;
        let weight = (p.ma as f64) * (p.mb as f64);
        sum += val;
        wsum += weight;
    }
    if wsum <= 1e-12 { 0.0 } else { sum / wsum }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(width: u32, height: u32, f: impl Fn(u32, u32) -> u16) -> Gray16 {
        let mut data = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height {
            for x in 0..width {
                data.push(f(x, y));
            }
        }
        Gray16::from_parts(width, height, 16, data)
    }

    fn rect(x: i64, y: i64, w: u32, h: u32) -> RectI {
        RectI::new(x, y, w, h)
    }

    /// 既知の平行移動を、コントラスト変換を加えた画像から復元できること。
    #[test]
    fn structure_snap_recovers_known_shift() {
        let base = |x: u32, y: u32| -> u16 {
            let v = (x * 37 + y * 91 + (x * y) % 17 * 13) % 4096;
            (v as u16) * 8
        };
        let reference = gray(128, 128, base);
        let selected = gray(80, 80, |x, y| {
            let v = base(x + 10, y + 10) as f32;
            (v * 2.5 + 300.0).clamp(0.0, 65535.0) as u16
        });
        let outcome = snap(
            &selected,
            &reference,
            rect(0, 0, 80, 80),
            rect(0, 0, 128, 128),
            SnapKind::Structure,
        )
        .expect("構造が合うこと");
        assert_eq!(outcome.kind, SnapKind::Structure);
        assert_eq!(outcome.delta, [10, 10], "既知の移動を復元する");
        assert!(outcome.score > 0.5, "score = {}", outcome.score);
    }

    /// 大きい画像で間引き＋フル解像度の詰めが働くこと。
    #[test]
    fn structure_snap_refines_at_full_resolution() {
        let base = |x: u32, y: u32| -> u16 {
            let v = (x * 53 + y * 97 + (x * y) % 23 * 11) % 4096;
            (v as u16) * 7
        };
        let reference = gray(600, 600, base);
        let selected = gray(500, 500, |x, y| base(x + 10, y + 10));
        let outcome = snap(
            &selected,
            &reference,
            rect(0, 0, 500, 500),
            rect(0, 0, 600, 600),
            SnapKind::Structure,
        )
        .expect("構造が合うこと");
        assert_eq!(outcome.delta, [10, 10]);
    }

    /// 周期格子を画像全体の位相から合わせられること。
    #[test]
    fn periodic_snap_recovers_grating_shift() {
        // 512×256 の連続した格子場。基準は x 0..256、追加は x 248..376 を
        // 切り出したもの。正しい offset は (248, 0)、初期位置 (252, 2) から
        // (-4, -2) 動かせば合う。
        let field = |x: u32, y: u32| -> u16 {
            let v = 12000.0 + 8000.0 * (TAU * (x as f64 / 16.0 + y as f64 / 32.0)).sin();
            v.clamp(0.0, 65535.0) as u16
        };
        let reference = gray(256, 256, field);
        let selected = gray(128, 128, |x, y| {
            let v = field(x + 248, y) as f32;
            (v * 1.5 + 2000.0).clamp(0.0, 65535.0) as u16
        });
        let sel_rect = rect(252, 2, 128, 128);
        let ref_rect = rect(0, 0, 256, 256);
        let outcome = snap(
            &selected,
            &reference,
            sel_rect,
            ref_rect,
            SnapKind::Periodic,
        )
        .expect("周期構造が見つかること");
        assert_eq!(outcome.kind, SnapKind::Periodic);
        // 位相は格子周期（x=16, y=32）の分だけ不定。現在位置に近い解
        // （-4, -2）が選ばれることを期待する。
        assert!(
            (outcome.delta[0] + 4).abs() <= 8,
            "dx = {}",
            outcome.delta[0]
        );
        assert!(
            (outcome.delta[1] + 2).abs() <= 8,
            "dy = {}",
            outcome.delta[1]
        );
        assert!(outcome.score > 0.4, "score = {}", outcome.score);
    }

    /// 画像サイズが2の冪でない場合（共通 FFT サイズへゼロ埋め）も、
    /// 画像全体の周期で合わせられること。
    #[test]
    fn periodic_snap_whole_images_with_odd_sizes() {
        // x 方向と y 方向の独立な周期を持たせ、2 方向の位置が決まるようにする。
        let field = |x: u32, y: u32| -> u16 {
            let v = 12000.0
                + 6000.0 * (TAU * (x as f64 / 16.0)).sin()
                + 4000.0 * (TAU * (y as f64 / 32.0)).sin();
            v.clamp(0.0, 65535.0) as u16
        };
        let reference = gray(300, 200, field);
        let selected = gray(150, 100, |x, y| field(x + 150, y));
        let outcome = snap(
            &selected,
            &reference,
            rect(154, 2, 150, 100),
            rect(0, 0, 300, 200),
            SnapKind::Periodic,
        )
        .expect("周期構造が見つかること");
        assert!(
            (outcome.delta[0] + 4).abs() <= 8,
            "dx = {}",
            outcome.delta[0]
        );
        assert!(
            (outcome.delta[1] + 2).abs() <= 8,
            "dy = {}",
            outcome.delta[1]
        );
        assert!(outcome.score > 0.4, "score = {}", outcome.score);
    }

    /// 実際のテスト画像でも、同じ内容が重なっている場合は構造スナップが
    /// 移動量 0 を返すこと（構造スナップ自体が壊れていないことの確認）。
    #[test]
    fn structure_snap_matches_real_testdata_overlap() {
        use crate::command::load_image;
        use crate::gray::Gray16;
        use std::collections::HashMap;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let mut cache = HashMap::new();
        let img = load_image(&dir.join("lattice_fringes_16bit.tif"), &mut cache).unwrap();
        let (x0, y0, w, h) = (128u32, 0u32, 384u32, 384u32);
        let mut data = Vec::new();
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                data.push(img.at(x, y));
            }
        }
        let selected = Gray16::from_parts(w, h, img.depth, data);
        let outcome = snap(
            &selected,
            &img,
            RectI::new(128, 0, 384, 384),
            RectI::new(0, 0, 512, 512),
            SnapKind::Structure,
        )
        .expect("同じ内容の重なりは構造スナップで合うこと");
        assert_eq!(outcome.kind, SnapKind::Structure);
        assert_eq!(outcome.delta, [0, 0]);
        assert!(outcome.score > 0.5, "score = {}", outcome.score);
    }

    #[test]
    fn structure_available_needs_overlap() {
        let sel = rect(0, 0, 200, 200);
        assert!(structure_available(sel, rect(0, 0, 300, 300)));
        assert!(structure_available(sel, rect(32, 0, 200, 200)));
        // 重なりが小さいと評価領域を取れない。
        assert!(!structure_available(sel, rect(180, 0, 200, 200)));
        assert!(!structure_available(sel, rect(200, 0, 200, 200)));
    }

    /// 周期的な構造が無い平坦な画像では何も返さないこと。
    #[test]
    fn periodic_snap_rejects_flat_image() {
        let reference = gray(256, 256, |_, _| 1000);
        let selected = gray(96, 96, |_, _| 2000);
        let out = snap(
            &selected,
            &reference,
            rect(200, 80, 96, 96),
            rect(0, 0, 256, 256),
            SnapKind::Periodic,
        );
        assert!(out.is_none());
    }
}
