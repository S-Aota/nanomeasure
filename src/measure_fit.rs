//! 端点位置の自動フィッティング。
//!
//! 端点を中心とする傾き付き長方形領域から画素をサンプリングし（元画像と
//! 同じ解像度、はみ出しは最外周の画素値で padding）、平均方向に平均した
//! 1 次元プロファイルへガウシアン（ピーク）またはガウス CDF（ステップ）を
//! 当てはめる。ガウス CDF は `libm` の相補誤差関数 `erfc` で計算する。
//! Levenberg-Marquardt は自前の小さな実装。
//!
//! 幅パラメータ σ が負にならないよう、フィッティングの内部では log σ を
//! 未知数として扱い、結果を σ に戻して返す。

use crate::gray::Gray16;
use crate::measure::{FitMode, FitSettings, FitSign, Pt2};

/// フィッティングのモデル。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitModel {
    /// ガウシアン分布（明るい/暗いピーク）。
    Gaussian,
    /// ガウス CDF（明暗のステップ）`B + A·Φ((x−μ)/σ)`。
    GaussianCdf,
}

/// フィッティング領域。中心 `center` に、`fit_axis`（縦 = フィッティング
/// 方向）とそれに直交する `avg_axis`（横 = 平均方向）を持つ。
/// 1 画素間隔でサンプリングし、中心行を含むよう長さは奇数が望ましい。
/// `mode` / `sign` はオーバーレイ描画で枠の色を変えるためのもの。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitRegion {
    pub center: Pt2,
    pub fit_axis: Pt2,
    pub avg_axis: Pt2,
    pub fit_len: u32,
    pub avg_len: u32,
    pub mode: FitMode,
    pub sign: FitSign,
}

impl FitRegion {
    /// `dir` をフィッティング方向、その垂直を平均方向とする領域。
    /// サイズとフィッティング設定は `settings` から取る。
    pub fn new(center: Pt2, dir: Pt2, settings: FitSettings) -> Self {
        Self {
            center,
            fit_axis: dir.normalize(),
            avg_axis: dir.perp().normalize(),
            fit_len: settings.length_px,
            avg_len: settings.width_px,
            mode: settings.mode,
            sign: settings.sign,
        }
    }

    /// 描画用の 4 頂点（fit_axis が上、avg_axis が右になる順）。
    pub fn corners(&self) -> [Pt2; 4] {
        let f = self.fit_axis;
        let a = self.avg_axis;
        let hl = (self.fit_len as f64 - 1.0) * 0.5;
        let hw = (self.avg_len as f64 - 1.0) * 0.5;
        [
            self.center - f * hl - a * hw,
            self.center - f * hl + a * hw,
            self.center + f * hl + a * hw,
            self.center + f * hl - a * hw,
        ]
    }

    /// サンプリング位置（fit 方向 k 番目、avg 方向 m 番目の点）。
    pub fn sample_point(&self, k: u32, m: u32) -> Pt2 {
        let fk = k as f64 - (self.fit_len as f64 - 1.0) * 0.5;
        let fm = m as f64 - (self.avg_len as f64 - 1.0) * 0.5;
        self.center + self.fit_axis * fk + self.avg_axis * fm
    }
}

/// 平均方向に平均した 1 次元プロファイル（長さ fit_len）。
pub fn extract_profile(img: &Gray16, region: &FitRegion) -> Vec<f64> {
    (0..region.fit_len)
        .map(|k| {
            let sum: f64 = (0..region.avg_len)
                .map(|m| {
                    let p = region.sample_point(k, m);
                    img.sample_bilinear_clamp(p.x, p.y)
                })
                .sum();
            sum / region.avg_len as f64
        })
        .collect()
}

/// ガウスフィットの結果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GaussFit {
    /// ピーク/ステップ中心（サブピクセル）。
    pub mu: f64,
    pub sigma: f64,
    /// ガウシアンのピーク高さ、または CDF のステップ高さ。
    pub amplitude: f64,
    pub baseline: f64,
    /// 当てはめたモデル（プロットで曲線を描くときに使う）。
    pub model: FitModel,
}

impl GaussFit {
    /// フィット曲線の値 f(x)。
    pub fn value(&self, x: f64) -> f64 {
        match self.model {
            FitModel::Gaussian => {
                self.baseline
                    + self.amplitude
                        * (-((x - self.mu).powi(2)) / (2.0 * self.sigma * self.sigma)).exp()
            }
            FitModel::GaussianCdf => {
                self.baseline + self.amplitude * normal_cdf((x - self.mu) / self.sigma)
            }
        }
    }
}

impl FitModel {
    /// 曲線の値 f(x)。`a` は実振幅 A。
    fn value(self, x: f64, a: f64, mu: f64, sigma: f64, b: f64) -> f64 {
        match self {
            FitModel::Gaussian => b + a * (-((x - mu).powi(2)) / (2.0 * sigma * sigma)).exp(),
            FitModel::GaussianCdf => b + a * normal_cdf((x - mu) / sigma),
        }
    }

    /// f(x) と、内部パラメータ [A, μ, log σ, B] に関する偏微分。
    /// A は実振幅（符号制約がある場合も呼び出し側で実振幅に直して渡す）。
    fn value_and_jacobian(self, x: f64, a: f64, mu: f64, sigma: f64, b: f64) -> (f64, [f64; 4]) {
        match self {
            FitModel::Gaussian => {
                let d = x - mu;
                let e = (-(d * d) / (2.0 * sigma * sigma)).exp();
                (
                    a * e + b,
                    [
                        e,                               // dA
                        a * e * d / (sigma * sigma),     // dμ
                        a * e * d * d / (sigma * sigma), // d log σ
                        1.0,                             // dB
                    ],
                )
            }
            FitModel::GaussianCdf => {
                let z = (x - mu) / sigma;
                let cdf = normal_cdf(z);
                let phi = normal_pdf(z);
                (
                    b + a * cdf,
                    [
                        cdf,              // dA
                        -a * phi / sigma, // dμ
                        -a * phi * z,     // d log σ
                        1.0,              // dB
                    ],
                )
            }
        }
    }
}

/// 標準正規分布の累積分布関数 Φ(z) = erfc(−z/√2) / 2。
fn normal_cdf(z: f64) -> f64 {
    0.5 * libm::erfc(-z * std::f64::consts::FRAC_1_SQRT_2)
}

/// 標準正規分布の確率密度関数 φ(z)。
fn normal_pdf(z: f64) -> f64 {
    (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// `f(x) = A·exp(−(x−μ)²/(2σ²)) + B` をプロファイルへ当てはめる
/// （Levenberg-Marquardt）。失敗（平坦・発散・振幅不足）なら None。
/// `sign` は振幅係数 A の符号制約（Positive なら正のピークのみ等）。
pub fn fit_gaussian(profile: &[f64], sign: FitSign) -> Option<GaussFit> {
    fit_model(profile, sign, FitModel::Gaussian)
}

/// `f(x) = B + A·Φ((x−μ)/σ)`（ガウス CDF）をプロファイルへ当てはめ、
/// 輝度のステップ位置を求める。微分してからフィッティングするのではなく、
/// プロファイルをそのまま CDF へ当てはめる。
/// `sign` は A の符号制約（Positive なら上るステップのみ等）。
pub fn fit_gaussian_cdf(profile: &[f64], sign: FitSign) -> Option<GaussFit> {
    fit_model(profile, sign, FitModel::GaussianCdf)
}

/// モデル共通のフィッティング本体。
fn fit_model(profile: &[f64], sign: FitSign, model: FitModel) -> Option<GaussFit> {
    let n = profile.len();
    if n < 3 {
        return None;
    }
    let min = profile.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = profile.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let range = max - min;
    if range < 1e-6 {
        return None;
    }

    // 内部パラメータは [A（符号制約時は c）, μ, log σ, B]。
    let mut params = match model {
        FitModel::Gaussian => gaussian_initial(profile, sign),
        FitModel::GaussianCdf => gaussian_cdf_initial(profile, sign),
    };
    if !lm_fit(profile, &mut params, model, sign_amplitude(sign)) {
        return None;
    }
    let [a, mu, sigma, b] = params;
    if ![a, mu, sigma, b].iter().all(|v| v.is_finite()) {
        return None;
    }
    // ピーク/ステップが領域外へ逃げた、幅が非現実的、振幅がノイズ程度 → 失敗。
    // ガウシアンは従来どおり σ ≥ 0.05 を要求する。CDF は理想的なステップ
    // （σ → 0）も扱うため σ > 0 であればよい（LM 側で 0.05 に下限を置く）。
    let sigma_ok = match model {
        FitModel::Gaussian => (0.05..=(n as f64)).contains(&sigma),
        FitModel::GaussianCdf => sigma > 0.0 && sigma <= n as f64 + 1e-9,
    };
    if mu < 0.0 || mu > (n - 1) as f64 || !sigma_ok {
        return None;
    }
    let min_amplitude = match model {
        FitModel::Gaussian => range * 0.1,
        // CDF の振幅はステップ高さなので、ほぼ range になる。
        FitModel::GaussianCdf => range * 0.2,
    };
    if a.abs() < min_amplitude {
        return None;
    }
    Some(GaussFit {
        mu,
        sigma,
        amplitude: a,
        baseline: b,
        model,
    })
}

/// ガウシアンの初期値 [A, μ, log σ, B]。
/// σ の初期値は従来と同じ 1.5 px なので、log σ の初期値は ln(1.5)。
fn gaussian_initial(profile: &[f64], sign: FitSign) -> [f64; 4] {
    let n = profile.len();
    let b0 = (profile[0] + profile[n - 1]) * 0.5;
    let dev: Vec<f64> = profile.iter().map(|v| v - b0).collect();
    let imax = (0..n)
        .max_by(|&i, &j| {
            let (a, b) = (signed_dev(&dev[i], sign), signed_dev(&dev[j], sign));
            a.abs().partial_cmp(&b.abs()).unwrap()
        })
        .unwrap();
    let (lo, hi) = (imax.saturating_sub(1), (imax + 2).min(n));
    let (mut num, mut den) = (0.0, 0.0);
    for (i, &d) in dev.iter().enumerate().take(hi).skip(lo) {
        num += i as f64 * signed_dev(&d, sign).abs();
        den += signed_dev(&d, sign).abs();
    }
    let mu0 = if den > 0.0 { num / den } else { imax as f64 };
    [signed_dev(&dev[imax], sign), mu0, 1.5f64.ln(), b0]
}

/// ガウス CDF の初期値 [A, μ, log σ, B]。
/// 両端の高低からステップの向きを決め、ベースラインは低い側の plateau、
/// μ は中間レベルを横切る位置（線形補間）とする。
/// σ の初期値は従来の微分ガウシアンと同じ 2.0 px なので、log σ は ln(2.0)。
fn gaussian_cdf_initial(profile: &[f64], sign: FitSign) -> [f64; 4] {
    let n = profile.len();
    let min = profile.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = profile.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let rising = profile[n - 1] >= profile[0];
    let (b0, amp0) = if rising {
        (min, max - min)
    } else {
        (max, min - max)
    };
    let a0 = signed_dev(&amp0, sign);

    // 中間レベルを横切る位置。単調でない場合も最初の交差を使う。
    let mid = (min + max) * 0.5;
    let mut mu0 = (n as f64 - 1.0) * 0.5;
    for i in 1..n {
        let crossed = if rising {
            profile[i] >= mid
        } else {
            profile[i] <= mid
        };
        if crossed {
            let (y0, y1) = (profile[i - 1], profile[i]);
            let frac = if (y1 - y0).abs() > f64::EPSILON {
                ((mid - y0) / (y1 - y0)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            mu0 = (i - 1) as f64 + frac;
            break;
        }
    }
    [a0, mu0, 2.0f64.ln(), b0]
}

/// 符号制約に沿った値。Any ならそのまま。Positive なら正の値だけ
/// （負の値は無視して 0）、Negative なら負の値だけを取り出す。
/// ピーク/ステップ初期値の選択に使う（評価は絶対値で行うため、符号を揃える）。
fn signed_dev(v: &f64, sign: FitSign) -> f64 {
    match sign {
        FitSign::Any => *v,
        FitSign::Positive => v.max(0.0),
        FitSign::Negative => v.min(0.0),
    }
}

/// 振幅の符号制約を LM へ渡す形へ直す（None = 制約なし、Some(s) = 符号 s）。
fn sign_amplitude(sign: FitSign) -> Option<f64> {
    match sign {
        FitSign::Any => None,
        FitSign::Positive => Some(1.0),
        FitSign::Negative => Some(-1.0),
    }
}

/// `region` のモードに応じたプロファイルとフィット結果。
/// プロットは常に輝度プロファイルそのものを描く。
pub fn fit_profile(img: &Gray16, region: &FitRegion) -> (Vec<f64>, Option<GaussFit>) {
    let profile = extract_profile(img, region);
    let fit = match region.mode {
        FitMode::Off => None,
        FitMode::Gaussian => fit_gaussian(&profile, region.sign),
        FitMode::GaussianCdf => fit_gaussian_cdf(&profile, region.sign),
    };
    (profile, fit)
}

/// Levenberg-Marquardt による 4 パラメータフィット。
/// 内部パラメータは [A（符号制約時は c）, μ, log σ, B] で、σ は
/// `exp(params[2])` として常に正になる。呼び出し後、params[0] は実振幅、
/// params[2] は σ に戻る。
///
/// `amp_sign` が Some(s) のとき振幅 A = s·c²（c = params[0]）と置き、
/// A の符号を s に固定する。
fn lm_fit(data: &[f64], params: &mut [f64; 4], model: FitModel, amp_sign: Option<f64>) -> bool {
    let n = data.len();
    let mut lambda = 1e-3;
    let x: Vec<f64> = (0..n).map(|i| i as f64).collect();
    // 振幅の実値と、c に関するヤコビアン。
    let amp = |p: &[f64; 4]| match amp_sign {
        Some(s) => s * p[0] * p[0],
        None => p[0],
    };
    let damp = |p: &[f64; 4], e: f64| match amp_sign {
        Some(s) => e * 2.0 * s * p[0],
        None => e,
    };
    if amp_sign.is_some() {
        // params[0] を符号付き振幅から c = √|A| へ変換する。
        params[0] = params[0].abs().sqrt();
    }
    // σ を「正で現実的な範囲」に保つための log σ の上下限。
    // ガウシアンは 0.05 未満を従来どおり呼び出し側で棄却するため、ここでは
    // 数値的に 0 にならない程度の下限に留める。CDF は理想的なステップ
    // （σ → 0）でも安定して収束するよう 0.05 を下限にする。
    let log_sigma_min = match model {
        FitModel::Gaussian => 1e-6f64.ln(),
        FitModel::GaussianCdf => 0.05f64.ln(),
    };
    // 上限は σ が数値的に破綻しないためのもので、現実的な範囲かどうかは
    // 呼び出し側の検証（σ ≤ n）で判断する。
    let log_sigma_max = 1e6f64.ln();

    let converged = (|| -> bool {
        for _ in 0..50 {
            // 残差とヤコビアン（数値微分は使わず解析的に計算する）。
            let mut r = vec![0.0; n];
            let mut j = vec![[0.0; 4]; n];
            for (i, &xi) in x.iter().enumerate() {
                let [_, mu, log_sigma, b] = *params;
                let sigma = log_sigma.exp();
                let a = amp(params);
                let (f, row) = model.value_and_jacobian(xi, a, mu, sigma, b);
                r[i] = data[i] - f;
                j[i][0] = damp(params, row[0]); // dA（符号制約時は dc）
                j[i][1] = row[1]; // dμ
                j[i][2] = row[2]; // d log σ
                j[i][3] = row[3]; // dB
            }

            // 正規方程式 (JᵀJ + λ·diag(JᵀJ)) δ = Jᵀr
            let mut jtj = [[0.0; 4]; 4];
            let mut jtr = [0.0; 4];
            for i in 0..n {
                for a in 0..4 {
                    jtr[a] += j[i][a] * r[i];
                    for b in 0..4 {
                        jtj[a][b] += j[i][a] * j[i][b];
                    }
                }
            }
            let mut diag = [1e-9; 4];
            for k in 0..4 {
                diag[k] = jtj[k][k].max(1e-9);
            }
            for _ in 0..20 {
                let mut m = jtj;
                for k in 0..4 {
                    m[k][k] += lambda * diag[k];
                }
                let Some(delta) = solve4(m, jtr) else {
                    // ステップが鋭い（σ → 0）と、μ・log σ の列が微小になり
                    // 正規方程式が数値的に特異になる。解けないときは更新を
                    // 諦めて減衰を強め、それでも駄目なら現在値を収束とみなす。
                    lambda *= 10.0;
                    if lambda > 1e10 {
                        return true;
                    }
                    continue;
                };
                let mut next = *params;
                for k in 0..4 {
                    next[k] += delta[k];
                }
                // σ は必ず正（log σ の範囲内）に保つ。
                next[2] = next[2].clamp(log_sigma_min, log_sigma_max);
                if !next.iter().all(|v| v.is_finite()) {
                    lambda *= 10.0;
                    if lambda > 1e10 {
                        return true;
                    }
                    continue;
                }
                let rss = |p: &[f64; 4]| -> f64 {
                    let [_, mu, log_sigma, b] = *p;
                    let sigma = log_sigma.exp();
                    let a = amp(p);
                    x.iter()
                        .zip(data)
                        .map(|(&xi, &y)| (y - model.value(xi, a, mu, sigma, b)).powi(2))
                        .sum()
                };
                let (old, new) = (rss(params), rss(&next));
                if new < old {
                    let step = (0..4)
                        .map(|k| (next[k] - params[k]).abs())
                        .fold(0.0, f64::max);
                    *params = next;
                    lambda *= 0.5;
                    // 更新幅が十分小さくなったら収束。
                    let scale = params.iter().map(|v| v.abs()).fold(0.0, f64::max);
                    if step < 1e-8 * (scale + 1.0) {
                        return true;
                    }
                    break;
                }
                lambda *= 10.0;
                // 減衰が強すぎて更新できないなら、これ以上動かないので収束とみなす
                // （解の妥当性は呼び出し側の検証で判断する）。
                if lambda > 1e10 {
                    return true;
                }
            }
        }
        true
    })();

    if converged {
        params[0] = amp(params);
        params[2] = params[2].exp();
    }
    converged
}

/// 4x4 の連立一次方程式をガウスの消去法（Gauss-Jordan）で解く。
fn solve4(m: [[f64; 4]; 4], v: [f64; 4]) -> Option<[f64; 4]> {
    let mut m = m;
    let mut v = v;
    for col in 0..4 {
        let pivot = (col..4)
            .max_by(|&i, &j| m[i][col].abs().partial_cmp(&m[j][col].abs()).unwrap())
            .unwrap();
        if m[pivot][col].abs() < 1e-12 {
            return None;
        }
        m.swap(col, pivot);
        v.swap(col, pivot);
        // ピボット行を正規化してから、他の行からこの列を消去する。
        let inv = 1.0 / m[col][col];
        for k in col..4 {
            m[col][k] *= inv;
        }
        v[col] *= inv;
        for row in 0..4 {
            if row == col {
                continue;
            }
            let factor = m[row][col];
            if factor == 0.0 {
                continue;
            }
            for k in col..4 {
                m[row][k] -= factor * m[col][k];
            }
            v[row] -= factor * v[col];
        }
    }
    Some(v)
}

/// 端点をフィッティングする。成功したら新しい端点位置（サブピクセル）、
/// 失敗したら None（呼び出し側は元の位置のまま扱う）。
pub fn fit_endpoint(img: &Gray16, region: &FitRegion) -> Option<Pt2> {
    let (_, fit) = fit_profile(img, region);
    let fit = fit?;
    let offset = fit.mu - (region.fit_len as f64 - 1.0) * 0.5;
    Some(region.center + region.fit_axis * offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 符号 any で領域を作るテスト用ヘルパー。
    fn region(center: Pt2, dir: Pt2, fit_len: u32, avg_len: u32, mode: FitMode) -> FitRegion {
        FitRegion::new(
            center,
            dir,
            FitSettings {
                mode,
                sign: FitSign::Any,
                width_px: avg_len,
                length_px: fit_len,
            },
        )
    }

    /// x = edge で輝度が lo → hi に切り替わるステップエッジ画像。
    fn step_image(w: u32, h: u32, edge: f64, lo: u16, hi: u16) -> Gray16 {
        let mut img = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                img.data[(y * w + x) as usize] = if (x as f64) < edge { lo } else { hi };
            }
        }
        img
    }

    #[test]
    fn profile_extraction_averages_along_avg_axis() {
        // 垂直エッジ（x = 10）。fit_axis = x 方向、avg_axis = y 方向。
        let img = step_image(40, 40, 10.0, 0, 1000);
        let region = region(
            Pt2::new(10.0, 20.0),
            Pt2::new(1.0, 0.0),
            21,
            11,
            FitMode::Gaussian,
        );
        let profile = extract_profile(&img, &region);
        assert_eq!(profile.len(), 21);
        assert!(profile[0] < 1e-9);
        assert!((profile[20] - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn gaussian_cdf_finds_step_position() {
        let img = step_image(60, 60, 30.0, 200, 3000);
        let region = region(
            Pt2::new(30.0, 30.0),
            Pt2::new(1.0, 0.0),
            41,
            15,
            FitMode::GaussianCdf,
        );
        let profile = extract_profile(&img, &region);
        let fit = fit_gaussian_cdf(&profile, FitSign::Any).expect("ステップがあるので成功する");
        // ステップは x=29 と x=30 の間なので、位置は 19.5 が正解。
        assert!((fit.mu - 19.5).abs() < 0.05, "{}", fit.mu);
        assert!(fit.sigma > 0.0, "sigma は正: {}", fit.sigma);
        let pos = fit_endpoint(&img, &region).unwrap();
        assert!((pos.x - 29.5).abs() < 0.05, "{}", pos.x);
        assert!((pos.y - 30.0).abs() < 1e-9);
    }

    /// ぼかしたステップ（既知の μ・σ）から CDF のパラメータを復元できること。
    #[test]
    fn gaussian_cdf_recovers_blurred_step() {
        let (n, mu, sigma, a, b) = (41, 18.5, 2.5, 900.0, 100.0);
        let profile: Vec<f64> = (0..n)
            .map(|i| b + a * normal_cdf((i as f64 - mu) / sigma))
            .collect();
        let fit = fit_gaussian_cdf(&profile, FitSign::Any).expect("CDF にフィット");
        assert!((fit.mu - mu).abs() < 0.1, "mu = {}", fit.mu);
        assert!((fit.sigma - sigma).abs() < 0.2, "sigma = {}", fit.sigma);
        assert!((fit.amplitude - a).abs() < 5.0, "A = {}", fit.amplitude);
        assert!((fit.baseline - b).abs() < 5.0, "B = {}", fit.baseline);
    }

    #[test]
    fn gaussian_finds_bright_band_center() {
        // 中央に幅 4 px の明るいバンド（ガウシアン状）を置く。
        let (w, h) = (80, 80);
        let mut img = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = 500.0 * (-((x as f64 - 40.0).powi(2)) / 18.0).exp() + 100.0;
                img.data[(y * w + x) as usize] = v.round() as u16;
            }
        }
        let region = region(
            Pt2::new(40.0, 40.0),
            Pt2::new(1.0, 0.0),
            31,
            9,
            FitMode::Gaussian,
        );
        let profile = extract_profile(&img, &region);
        let fit = fit_gaussian(&profile, FitSign::Any).expect("バンドがあるので成功する");
        assert!((fit.mu - 15.0).abs() < 0.1, "中心行 15: {}", fit.mu);
        assert!(fit.sigma > 0.0, "sigma は正: {}", fit.sigma);
        let pos = fit_endpoint(&img, &region).unwrap();
        assert!((pos.x - 40.0).abs() < 0.1, "{}", pos.x);
    }

    #[test]
    fn flat_profile_fails() {
        let mut img = Gray16::black(30, 30);
        for v in img.data.iter_mut() {
            *v = 500;
        }
        let region = region(
            Pt2::new(15.0, 15.0),
            Pt2::new(1.0, 0.0),
            21,
            5,
            FitMode::Gaussian,
        );
        let profile = extract_profile(&img, &region);
        assert!(fit_gaussian(&profile, FitSign::Any).is_none());
        assert!(fit_gaussian_cdf(&profile, FitSign::Any).is_none());
    }

    /// 符号固定ガウシアン: 明るいバンドには正のみ、暗いバンドには負のみが
    /// フィットし、振幅の符号が制約に従うこと。
    #[test]
    fn sign_constrained_gaussian_picks_matching_peak() {
        let (w, h) = (80, 80);
        let mut bright = Gray16::black(w, h);
        let mut dark = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                let g = (-((x as f64 - 40.0).powi(2)) / 18.0).exp();
                bright.data[(y * w + x) as usize] = (500.0 * g + 200.0).round() as u16;
                dark.data[(y * w + x) as usize] = (200.0 - 500.0 * g).round() as u16;
            }
        }
        let bright_region = region(
            Pt2::new(40.0, 40.0),
            Pt2::new(1.0, 0.0),
            31,
            9,
            FitMode::Gaussian,
        );
        let dark_region = region(
            Pt2::new(40.0, 40.0),
            Pt2::new(1.0, 0.0),
            31,
            9,
            FitMode::Gaussian,
        );
        let bp = extract_profile(&bright, &bright_region);
        let dp = extract_profile(&dark, &dark_region);

        // 明バンド: Positive は成功し振幅 > 0。Negative は正のピークが
        // 無いので失敗する。
        let pos = fit_gaussian(&bp, FitSign::Positive).expect("明バンドに正フィット");
        assert!(pos.amplitude > 0.0);
        assert!((pos.mu - 15.0).abs() < 0.1);
        assert!(
            fit_gaussian(&bp, FitSign::Negative).is_none(),
            "明バンドに負ピークは無い"
        );

        // 暗バンド: Negative は成功し振幅 < 0。Positive は失敗する。
        let neg = fit_gaussian(&dp, FitSign::Negative).expect("暗バンドに負フィット");
        assert!(neg.amplitude < 0.0);
        assert!((neg.mu - 15.0).abs() < 0.1);
        assert!(
            fit_gaussian(&dp, FitSign::Positive).is_none(),
            "暗バンドに正ピークは無い"
        );
    }

    /// region 経由でも符号制約が効くこと（UI 設定 → FitRegion → fit_profile
    /// の経路。符号固定モードを独立モードから分離したため確認）。
    #[test]
    fn fit_profile_uses_region_sign() {
        let (w, h) = (80, 80);
        let mut img = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                let g = (-((x as f64 - 40.0).powi(2)) / 18.0).exp();
                img.data[(y * w + x) as usize] = (500.0 * g + 200.0).round() as u16;
            }
        }
        let settings = |sign| FitSettings {
            mode: FitMode::Gaussian,
            sign,
            width_px: 9,
            length_px: 31,
        };
        let pos = FitRegion::new(
            Pt2::new(40.0, 40.0),
            Pt2::new(1.0, 0.0),
            settings(FitSign::Positive),
        );
        let neg = FitRegion::new(
            Pt2::new(40.0, 40.0),
            Pt2::new(1.0, 0.0),
            settings(FitSign::Negative),
        );
        let (_, fit) = fit_profile(&img, &pos);
        assert!(
            fit.is_some_and(|f| f.amplitude > 0.0),
            "明バンドに正フィット"
        );
        assert!(
            fit_profile(&img, &neg).1.is_none(),
            "明バンドに負ピークは無い"
        );
    }

    /// 符号固定 CDF: 上がるステップには正のみがフィットし、
    /// 下がるステップでは負のみがフィットする。
    #[test]
    fn sign_constrained_gaussian_cdf_picks_matching_step() {
        let rising = step_image(60, 60, 30.0, 200, 3000);
        let falling = step_image(60, 60, 30.0, 3000, 200);
        let region = region(
            Pt2::new(30.0, 30.0),
            Pt2::new(1.0, 0.0),
            41,
            15,
            FitMode::GaussianCdf,
        );
        let rp = extract_profile(&rising, &region);
        let fp = extract_profile(&falling, &region);

        let pos = fit_gaussian_cdf(&rp, FitSign::Positive).expect("上がるステップ");
        assert!(pos.amplitude > 0.0);
        assert!((pos.mu - 19.5).abs() < 0.05);
        assert!(fit_gaussian_cdf(&rp, FitSign::Negative).is_none());

        let neg = fit_gaussian_cdf(&fp, FitSign::Negative).expect("下がるステップ");
        assert!(neg.amplitude < 0.0);
        assert!((neg.mu - 19.5).abs() < 0.05);
        assert!(fit_gaussian_cdf(&fp, FitSign::Positive).is_none());
    }

    #[test]
    fn region_corners_form_rotated_rectangle() {
        let region = region(
            Pt2::new(10.0, 10.0),
            Pt2::new(1.0, 1.0),
            11,
            5,
            FitMode::Gaussian,
        );
        let c = region.corners();
        // 中心は 4 頂点の平均。
        let center = c.iter().fold(Pt2::new(0.0, 0.0), |a, &b| a + b) / 4.0;
        assert!((center.x - 10.0).abs() < 1e-9);
        assert!((center.y - 10.0).abs() < 1e-9);
        // fit 方向の長さ（サンプル数-1）は頂点間の距離と一致する（c[0]→c[3] は
        // fit 方向の辺、c[0]→c[2] は対角線）。
        assert!(((c[3] - c[0]).length() - 10.0).abs() < 1e-9);
        assert!(((c[1] - c[0]).length() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn clamp_sampling_uses_outermost_pixel() {
        // 全画像が 700 で、その画像の外側へはみ出す領域でも 700 が返る。
        let img = Gray16 {
            width: 20,
            height: 20,
            depth: 16,
            data: vec![700; 400],
        };
        let region = region(
            Pt2::new(-5.0, -5.0),
            Pt2::new(1.0, 0.0),
            11,
            5,
            FitMode::Gaussian,
        );
        let profile = extract_profile(&img, &region);
        assert!(profile.iter().all(|&v| (v - 700.0).abs() < 1e-9));
    }
}
