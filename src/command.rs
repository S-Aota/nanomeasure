//! 画像に対する処理（コマンド）の定義と、その履歴の JSON 表現。

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use rust_i18n::t;

use crate::frame::{Frame, LengthUnit, Scale};
use crate::gray::Gray16;
use crate::measure::MeasureData;
use crate::stitch::StitchData;

/// 画像として開ける拡張子。挿入ダイアログと画像連結の追加で共有する。
pub const IMAGE_EXTENSIONS: &[&str] = &["tif", "tiff", "png", "jpg", "jpeg", "bmp"];

/// コマンドのカテゴリ。処理は `ALL` の並び（入力 → 前処理 → 解析 → 出力）
/// の順に実行される。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommandCategory {
    /// 画像を用意する（画像の挿入、スケール設定、画像連結）。
    Input,
    /// 画像を整える（回転・レベル補正・フィルタなど）。
    Preprocess,
    /// 解析（測長など）。画像は変えない。
    Analysis,
    /// 出力（画像出力など）。画像は変えない。
    Output,
}

impl CommandCategory {
    /// 処理順のカテゴリ列。
    pub const ALL: [Self; 4] = [Self::Input, Self::Preprocess, Self::Analysis, Self::Output];

    /// コマンドリストの見出し。
    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Input => t!("cmd.category.input"),
            Self::Preprocess => t!("cmd.category.preprocess"),
            Self::Analysis => t!("cmd.category.analysis"),
            Self::Output => t!("cmd.category.output"),
        }
    }
}

/// 前処理フィルタの種類とパラメータ。UI の切り替えボタンは [`FilterKind`]
/// を選び、切り替えた種類の既定値で作り直す。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Filter {
    /// ガウシアンぼかし。`sigma` は画素単位の標準偏差。
    GaussianBlur { sigma: f32 },
    /// メディアンフィルタ。一辺 2r+1 の正方形窓の中央値を取る。
    Median { radius: u32 },
    /// アンシャープマスク。`sigma` のぼかしとの差に `amount` を掛けて足し戻す。
    UnsharpMask { sigma: f32, amount: f32 },
}

/// パラメータを除いたフィルタの種類（UI の切り替え用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    GaussianBlur,
    Median,
    UnsharpMask,
}

impl Default for Filter {
    fn default() -> Self {
        Self::GaussianBlur { sigma: 1.0 }
    }
}

impl Filter {
    pub fn kind(&self) -> FilterKind {
        match self {
            Self::GaussianBlur { .. } => FilterKind::GaussianBlur,
            Self::Median { .. } => FilterKind::Median,
            Self::UnsharpMask { .. } => FilterKind::UnsharpMask,
        }
    }

    /// 種類を切り替えたときの既定値。
    pub fn default_of(kind: FilterKind) -> Self {
        match kind {
            FilterKind::GaussianBlur => Self::GaussianBlur { sigma: 1.0 },
            FilterKind::Median => Self::Median { radius: 1 },
            FilterKind::UnsharpMask => Self::UnsharpMask {
                sigma: 2.0,
                amount: 1.5,
            },
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::GaussianBlur { sigma } => {
                t!("cmd.filter_gaussian", sigma = format!("{sigma:.2}")).into_owned()
            }
            Self::Median { radius } => t!("cmd.filter_median", radius = radius).into_owned(),
            Self::UnsharpMask { sigma, amount } => t!(
                "cmd.filter_unsharp",
                sigma = format!("{sigma:.2}"),
                amount = format!("{amount:.2}")
            )
            .into_owned(),
        }
    }

    pub fn apply(&self, img: &Gray16) -> Gray16 {
        match self {
            Self::GaussianBlur { sigma } => img.gaussian_blur(*sigma),
            Self::Median { radius } => img.median_filter(*radius),
            Self::UnsharpMask { sigma, amount } => img.unsharp_mask(*sigma, *amount),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    /// 画像の読み込み。これ自体もコマンド履歴の 1 要素として扱う。
    InsertImage { path: PathBuf },
    /// 画素と実寸法の対応。`pixels` 画素が `length` `unit` に相当する。
    SetScale {
        pixels: f64,
        length: f64,
        unit: LengthUnit,
    },
    /// 画像サイズ固定・等倍のまま中心まわりに回転（時計回り）。
    Rotate { angle_deg: f32 },
    /// in_min..in_max の輝度を 0..65535 へ線形に引き伸ばす。
    Levels { in_min: u16, in_max: u16 },
    /// 前処理フィルタ（ぼかし・メディアン・アンシャープマスク）。
    Filter { filter: Filter },
    /// 測長。画像は変えず、ツール・グループ・フィッティング設定を保持する。
    /// フィッティングと測定値は再計算のたびに（データか入力画像が変わったときだけ）計算し直す。
    Measure { data: MeasureData },
    /// 画像連結。入力フレームを基準に、追加画像を実寸が揃うように拡大縮小して
    /// 1 枚の画像へ合成する。追加画像のスケールは追加時に取得して保持する。
    Stitch { data: StitchData },
    /// アノテーション付き画像の書き出し。画像は変えず、出力先テンプレートと
    /// アノテーション倍率を保持する。ファイル保存は「出力」(F5) のときに
    /// アプリ側で行う。
    ExportImage {
        /// 出力先テンプレート。`{dir}` / `{filename}` は保存時に画像パスから解決。
        output: String,
        /// アノテーションの倍率（解像度による自動調整に掛ける係数）。
        #[serde(default = "default_annotation_scale")]
        annotation_scale: f32,
        /// カラー（RGB 8bit）で保存するか。既定は 16bit グレースケール
        /// （アノテーションの色は輝度へ落ちる）。
        #[serde(default)]
        color: bool,
    },
    /// 測定結果の書き出し。画像は変えず、出力先テンプレートと形式を保持する。
    /// ファイル保存は「出力」(F5) のときにアプリ側で行う（画像出力コマンドと同じ）。
    ExportResult {
        /// 出力先テンプレート。`{dir}` / `{filename}` は保存時に画像パスから解決。
        output: String,
        /// 出力形式。旧データ（キーなし）は JSON 扱い。
        #[serde(default)]
        format: ResultFormat,
    },
}

/// 測定結果の出力形式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultFormat {
    /// グループごとにまとめた JSON。
    #[default]
    Json,
    /// 先頭にメタデータ行を持つ CSV。
    Csv,
}

impl ResultFormat {
    /// コマンドラベルなどに出す短い名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Csv => "CSV",
        }
    }
}

fn default_annotation_scale() -> f32 {
    1.0
}

impl Command {
    /// メタデータから読んだ画素サイズを、そのままスケール設定コマンドにする。
    pub fn scale_from(scale: Scale) -> Self {
        Self::SetScale {
            pixels: 1.0,
            length: scale.per_px(),
            unit: scale.unit,
        }
    }

    pub fn label(&self, digits: u8) -> String {
        match self {
            Self::InsertImage { path } => {
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                t!("cmd.insert_image", name = name).into_owned()
            }
            Self::SetScale { .. } => match self.scale() {
                Some(scale) => {
                    t!("cmd.scale_settings", scale = scale.describe(digits)).into_owned()
                }
                None => t!("cmd.scale_invalid").into_owned(),
            },
            Self::Rotate { angle_deg } => {
                t!("cmd.rotate", angle = format!("{angle_deg:.2}")).into_owned()
            }
            Self::Levels { in_min, in_max } => {
                t!("cmd.levels", min = in_min, max = in_max).into_owned()
            }
            Self::Filter { filter } => t!("cmd.filter", name = filter.label()).into_owned(),
            Self::Measure { data } => {
                let measurements = data.tools.iter().filter(|t| t.is_measurement()).count();
                t!(
                    "cmd.measure",
                    groups = data.groups.len(),
                    count = measurements
                )
                .into_owned()
            }
            Self::Stitch { data } => t!(
                "cmd.stitch",
                count = data.images.len(),
                blend = data.blend.label()
            )
            .into_owned(),
            Self::ExportImage { output, color, .. } => {
                let mode = if *color {
                    t!("cmd.color_suffix")
                } else {
                    Cow::Borrowed("")
                };
                t!("cmd.export_image", output = output, mode = mode).into_owned()
            }
            Self::ExportResult { output, format } => t!(
                "cmd.export_result",
                output = output,
                format = format.label()
            )
            .into_owned(),
        }
    }

    /// スケール設定コマンドなら、その内容を画素の実寸法に直したもの。
    /// 画素数が 0 や負のときなど、値として成り立たない場合は `None`。
    /// 単位はコマンドのものがそのまま保持され、表示・測長に使われる。
    pub fn scale(&self) -> Option<Scale> {
        let Self::SetScale {
            pixels,
            length,
            unit,
        } = self
        else {
            return None;
        };
        let nm = length * unit.nm() / pixels;
        (nm.is_finite() && nm > 0.0).then_some(Scale {
            nm_per_px: nm,
            unit: *unit,
        })
    }

    /// このコマンドが属するカテゴリ（処理順を決める）。
    pub fn category(&self) -> CommandCategory {
        match self {
            Self::InsertImage { .. } | Self::SetScale { .. } | Self::Stitch { .. } => {
                CommandCategory::Input
            }
            Self::Rotate { .. } | Self::Levels { .. } | Self::Filter { .. } => {
                CommandCategory::Preprocess
            }
            Self::Measure { .. } => CommandCategory::Analysis,
            Self::ExportImage { .. } | Self::ExportResult { .. } => CommandCategory::Output,
        }
    }

    /// このコマンドを適用する。`cache` は同じファイルの再デコードを避けるためのもの。
    pub fn apply(
        &self,
        input: Option<&Frame>,
        cache: &mut HashMap<PathBuf, Arc<Gray16>>,
    ) -> Result<Frame, String> {
        match self {
            Self::InsertImage { path } => Ok(Frame::new(load_image(path, cache)?)),
            Self::SetScale { .. } => {
                let frame = require_input(input)?;
                let scale = self
                    .scale()
                    .ok_or_else(|| t!("cmd.scale_positive").into_owned())?;
                Ok(frame.with_scale(scale))
            }
            Self::Rotate { angle_deg } => {
                Ok(require_input(input)?.map_image(|img| img.rotate(*angle_deg)))
            }
            Self::Levels { in_min, in_max } => {
                Ok(require_input(input)?.map_image(|img| img.apply_levels(*in_min, *in_max)))
            }
            Self::Filter { filter } => Ok(require_input(input)?.map_image(|img| filter.apply(img))),
            Self::Stitch { data } => {
                crate::stitch::compose_command(data, require_input(input)?, cache)
            }
            // 測長・画像出力・結果出力は画像を変えない素通しコマンド。
            // 測長の計算結果は Document の段に保持され、初めて参照された
            // ときに一度だけ計算される。
            Self::Measure { .. } | Self::ExportImage { .. } | Self::ExportResult { .. } => {
                Ok(require_input(input)?.clone())
            }
        }
    }
}

fn require_input(input: Option<&Frame>) -> Result<&Frame, String> {
    input.ok_or_else(|| t!("cmd.no_input").into_owned())
}

pub fn load_image(
    path: &Path,
    cache: &mut HashMap<PathBuf, Arc<Gray16>>,
) -> Result<Arc<Gray16>, String> {
    if let Some(img) = cache.get(path) {
        return Ok(img.clone());
    }
    let dynamic = image::open(path).map_err(|e| {
        t!(
            "cmd.cannot_read",
            path = path.to_string_lossy(),
            error = format!("{e}")
        )
        .into_owned()
    })?;
    let img = Arc::new(Gray16::from_dynamic(&dynamic));
    cache.insert(path.to_path_buf(), img.clone());
    Ok(img)
}

/// リスト 1 行分。`enabled` を外すとパイプラインから一時的に除外される。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandItem {
    pub enabled: bool,
    pub command: Command,
}

impl CommandItem {
    pub fn new(command: Command) -> Self {
        Self {
            enabled: true,
            command,
        }
    }
}

/// `.nmjson`（中身は JSON）に書き出すコマンド履歴。
///
/// # 互換性の約束
///
/// このファイルはバージョン番号を持たない（`version` はリリース前に廃止した。
/// 付いていても未知キーとして無視される）。互換性はバージョンで分岐せず、
/// serde の緩さと「新しいフィールドの既定値が旧バージョンの挙動を再現する」
/// ことで保つ（AGENTS.md）。`app` は書き出すだけで、読み込み時には検証しない。
///
/// - 未知のフィールドは、トップレベルでもコマンド・測長データの内側でも
///   無視される。よって新しいバージョンが足したフィールドがあっても
///   旧バージョンで開ける。ただし旧バージョンで保存し直すとその値は落ちる。
/// - 逆に、旧バージョンが必須にしているフィールドを削ると、旧バージョンは
///   ファイル全体を `missing field` で開けなくなる（部分的には読まない）。
///   削ってよいのは `#[serde(default)]` か `Option` のフィールドだけ。
///   実例: `MeasurePreferences::new_measure`（既定値なし）を削除したので、
///   そのキーを書かない新しいファイルは、旧バージョンでは
///   `missing field \`new_measure\`` となり開けない。
/// - 新しいフィールドは `#[serde(default)]`（または `Option<_>`）にし、
///   既定値は旧バージョンの挙動を再現する。`Default::default()` と serde の
///   既定値が一致しない例（`MeasureData::link_fit` = false、
///   `MeasurePreferences::duplicate` = Keep）があるので、必要なら専用の
///   既定値関数を書く。
/// - 未知の列挙値（`Command.type`、`MeasureTool.kind`、`Filter.kind`、
///   `FitMode`、`FitSign`、`LengthUnit` など）と、フィールドの改名・型変更は
///   `unknown variant` / `invalid type` となりファイル全体が開けなくなる。
///   列挙値の追加は一方向の非互換になる点に注意する。画像連結コマンド
///   （`Stitch`）も後から追加したバリアントなので、これを含むファイルは
///   旧バージョンでは開けない（新バージョンは旧ファイルを開ける）。
/// - 値の範囲（フィッティング領域の幅・高さ）とグループ参照は、読み込み時に
///   UI の範囲・既存グループへ補正する（[`HistoryFile::sanitized`]）。
///   範囲外の値でもファイルは開けるが、保存し直すと補正後の値になる。
///
/// この挙動は `mod tests` の `history_*` / `measure_*` テストで固定している。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryFile {
    pub app: String,
    pub commands: Vec<CommandItem>,
}

impl HistoryFile {
    pub fn new(commands: Vec<CommandItem>) -> Self {
        Self {
            app: "nanomeasure".to_owned(),
            commands,
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, json).map_err(|e| {
            t!(
                "cmd.cannot_save",
                path = path.to_string_lossy(),
                error = format!("{e}")
            )
            .into_owned()
        })
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            t!(
                "cmd.cannot_read",
                path = path.to_string_lossy(),
                error = format!("{e}")
            )
            .into_owned()
        })?;
        let file: Self = serde_json::from_str(&text).map_err(|e| {
            t!(
                "cmd.parse_failed",
                path = path.to_string_lossy(),
                error = format!("{e}")
            )
            .into_owned()
        })?;
        Ok(file.sanitized())
    }

    /// 読み込んだ履歴を、そのまま実行できる状態に直す。測長データの
    /// フィッティング領域（UI の範囲）とグループ参照を補正する。
    /// 古い・手で編集されたファイルでも計算が壊れないようにするため。
    pub fn sanitized(mut self) -> Self {
        for item in &mut self.commands {
            match &mut item.command {
                Command::Measure { data } => data.sanitize(),
                Command::Stitch { data } => data.sanitize(),
                _ => {}
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::{FIT_LENGTH_MAX, FIT_WIDTH_MIN, ToolKind};

    #[test]
    fn scale_command_converts_pixel_length_pair() {
        // 512 px = 47.9 nm というスケールバー読み取り相当の入力。
        let cmd = Command::SetScale {
            pixels: 512.0,
            length: 47.9,
            unit: LengthUnit::Nanometer,
        };
        let scale = cmd.scale().expect("正の値なので換算できること");
        assert!((scale.nm_per_px - 47.9 / 512.0).abs() < 1e-12);
        assert_eq!(scale.unit, LengthUnit::Nanometer);
    }

    #[test]
    fn scale_command_rejects_zero_pixels() {
        let cmd = Command::SetScale {
            pixels: 0.0,
            length: 1.0,
            unit: LengthUnit::Nanometer,
        };
        assert!(cmd.scale().is_none());
    }

    #[test]
    fn commands_map_to_categories() {
        let insert = Command::InsertImage {
            path: "a.tif".into(),
        };
        assert_eq!(insert.category(), CommandCategory::Input);
        let scale = Command::SetScale {
            pixels: 1.0,
            length: 2.0,
            unit: LengthUnit::Nanometer,
        };
        assert_eq!(scale.category(), CommandCategory::Input);
        let rotate = Command::Rotate { angle_deg: 90.0 };
        assert_eq!(rotate.category(), CommandCategory::Preprocess);
        let levels = Command::Levels {
            in_min: 0,
            in_max: 100,
        };
        assert_eq!(levels.category(), CommandCategory::Preprocess);
        let measure = Command::Measure {
            data: MeasureData::default(),
        };
        assert_eq!(measure.category(), CommandCategory::Analysis);
        let stitch = Command::Stitch {
            data: crate::stitch::StitchData::default(),
        };
        assert_eq!(stitch.category(), CommandCategory::Input);
        let export = Command::ExportImage {
            output: "a.png".into(),
            annotation_scale: 1.0,
            color: false,
        };
        assert_eq!(export.category(), CommandCategory::Output);
        let result = Command::ExportResult {
            output: "a.json".into(),
            format: ResultFormat::Json,
        };
        assert_eq!(result.category(), CommandCategory::Output);
        let filter = Command::Filter {
            filter: Filter::GaussianBlur { sigma: 1.0 },
        };
        assert_eq!(filter.category(), CommandCategory::Preprocess);
    }

    /// フィルタコマンドの JSON ラウンドトリップ（種類のタグが付くこと）。
    #[test]
    fn filter_command_round_trips() {
        for filter in [
            Filter::GaussianBlur { sigma: 1.5 },
            Filter::Median { radius: 2 },
            Filter::UnsharpMask {
                sigma: 2.0,
                amount: 1.5,
            },
        ] {
            let cmd = Command::Filter { filter };
            let json = serde_json::to_string(&cmd).unwrap();
            let back: Command = serde_json::from_str(&json).unwrap();
            assert_eq!(back, cmd, "JSON: {json}");
        }
    }

    /// メタデータ由来のスケールが、そのまま読める単位のコマンドになること。
    #[test]
    fn scale_from_metadata_round_trips() {
        let scale = Scale::new(0.093517);
        let cmd = Command::scale_from(scale);
        let back = cmd.scale().expect("換算できること");
        assert!((back.nm_per_px - scale.nm_per_px).abs() < 1e-12);
        // ラベルはロケールで変わるので、単位の部分だけ見る。
        assert!(cmd.label(5).contains("1 px = 0.09352 nm"));
    }

    /// 測長コマンドの無い古い履歴はそのまま読めること。version キーは
    /// リリース前に廃止したので、あっても未知のキーとして無視される。
    #[test]
    fn history_without_measure_commands_still_loads() {
        let json = r#"{
            "app": "nanomeasure",
            "version": 3,
            "commands": [
                {"enabled": true, "command": {"type": "InsertImage", "path": "a.tif"}},
                {"enabled": true, "command": {"type": "SetScale", "pixels": 1.0, "length": 0.093517, "unit": "nm"}}
            ]
        }"#;
        let file: HistoryFile = serde_json::from_str(json).expect("version キー付きでも読める");
        assert_eq!(file.commands.len(), 2);
    }

    /// 測長コマンドを含む履歴の JSON ラウンドトリップ。
    #[test]
    fn measure_command_round_trips() {
        let mut data = MeasureData::default();
        data.group_for_new_measurement(ToolKind::Distance);
        let cmd = Command::Measure { data: data.clone() };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cmd);
        let Command::Measure { data: d } = back else {
            panic!("Measure に戻る");
        };
        assert_eq!(d, data);
    }

    /// 画像連結コマンドの JSON ラウンドトリップと、既定値の補完。
    #[test]
    fn stitch_command_round_trips() {
        let data = crate::stitch::StitchData {
            images: vec![crate::stitch::StitchImage {
                path: "b.tif".into(),
                offset: [-10, 20],
                nm_per_px: Some(0.027),
            }],
            blend: crate::stitch::BlendMode::CenterWeighted,
            max_output_pixels: 200_000_000,
            snap_kind: crate::stitch::SnapKind::Periodic,
        };
        let cmd = Command::Stitch { data };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cmd);

        let missing: Command = serde_json::from_str(
            r#"{"type":"Stitch","data":{"images":[{"path":"b.tif","offset":[1,2]}]}}"#,
        )
        .unwrap();
        let Command::Stitch { data } = missing else {
            panic!("Stitch に戻る");
        };
        assert_eq!(data.blend, crate::stitch::BlendMode::LoadOrder);
        assert_eq!(
            data.max_output_pixels,
            crate::stitch::DEFAULT_MAX_OUTPUT_PIXELS
        );
        assert_eq!(data.snap_kind, crate::stitch::SnapKind::Structure);
        assert_eq!(data.images[0].nm_per_px, None);
    }

    /// 画像出力コマンドの JSON ラウンドトリップ。annotation_scale / color が
    /// 無い JSON は既定値（1.0 / グレー）で読めること。
    #[test]
    fn export_command_round_trips() {
        let cmd = Command::ExportImage {
            output: "{dir}/{filename}_result.jpg".to_owned(),
            annotation_scale: 2.0,
            color: true,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cmd);
        let missing: Command =
            serde_json::from_str(r#"{"type":"ExportImage","output":"a.png"}"#).unwrap();
        assert_eq!(
            missing,
            Command::ExportImage {
                output: "a.png".to_owned(),
                annotation_scale: 1.0,
                color: false,
            }
        );
    }

    /// 結果出力コマンドの JSON ラウンドトリップ。format が無い JSON は
    /// 既定値（JSON）で読めること。
    #[test]
    fn export_result_command_round_trips() {
        for format in [ResultFormat::Json, ResultFormat::Csv] {
            let cmd = Command::ExportResult {
                output: "{dir}/{filename}_result.json".to_owned(),
                format,
            };
            let json = serde_json::to_string(&cmd).unwrap();
            let back: Command = serde_json::from_str(&json).unwrap();
            assert_eq!(back, cmd);
        }
        let missing: Command =
            serde_json::from_str(r#"{"type":"ExportResult","output":"a.json"}"#).unwrap();
        assert_eq!(
            missing,
            Command::ExportResult {
                output: "a.json".to_owned(),
                format: ResultFormat::Json,
            }
        );
    }

    /// 8bit の入力画像は 16bit へ拡張されず、8bit のまま読み込まれること。
    #[test]
    fn load_image_keeps_8bit_depth() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/carbon_support_8bit.tif");
        let mut cache = HashMap::new();
        let img = load_image(&path, &mut cache).expect("testdata が読める");
        assert_eq!(img.depth, 8);
        assert!(img.data.iter().all(|&v| v <= 255));
    }

    // ------------------------------------------------ .nmjson の互換性
    //
    // v1.01 以降でフィールドを足す／削るときの前提をここで固定する。
    // 足したフィールドは「未知キー」として旧バージョンでも無視されるが、
    // 旧バージョンで保存し直すと値は落ちる。逆に旧バージョンが必須に
    // しているキーを削ると、旧バージョンはファイル全体を開けなくなる。

    /// 未知のフィールドはトップレベルでもコマンドや測長データの内側でも
    /// 無視され、既定値を持つフィールドはキーが無くても既定値で読めること。
    #[test]
    fn history_ignores_unknown_fields_at_every_level() {
        let json = r##"{
            "app": "nanomeasure",
            "version": 4,
            "settings": {"theme": "dark"},
            "commands": [
                {"enabled": true, "note": "extra", "command": {"type": "InsertImage", "path": "a.tif"}},
                {"enabled": true, "command": {"type": "Rotate", "angle_deg": 90.0, "interpolation": "bicubic"}},
                {"enabled": true, "command": {
                    "type": "Measure",
                    "data": {
                        "prefs": {"angle": "four_dir", "snap": false, "new_measure": "new_group", "zoom_to_fit": true},
                        "groups": [{"id": 1, "name": "group 1", "kind": "distance", "tint": "#ff0000"}],
                        "active_group": 1,
                        "dist_fit1": {"mode": "gaussian", "sign": "positive", "width_px": 11, "length_px": 31, "sigma0": 1.5},
                        "dist_fit2": {"mode": "off", "sign": "any", "width_px": 11, "length_px": 31},
                        "boundary_fit": {"mode": "off", "sign": "any", "width_px": 11, "length_px": 31},
                        "tools": [{
                            "kind": "distance", "id": 1,
                            "p1": {"x": 1.0, "y": 2.0}, "p2": {"x": 3.0, "y": 4.0},
                            "group": 1, "label": "d1",
                            "fit1": {"mode": "off", "sign": "any", "width_px": 11, "length_px": 31},
                            "fit2": {"mode": "off", "sign": "any", "width_px": 11, "length_px": 31}
                        }]
                    }
                }},
                {"enabled": true, "command": {"type": "ExportImage", "output": "{dir}/{filename}.png", "dpi": 300}}
            ]
        }"##;
        let file: HistoryFile =
            serde_json::from_str(json).expect("未知のフィールドがあっても読める");
        assert_eq!(file.commands.len(), 4);
        // 既定値を持つフィールドは、キーが無ければ既定値で読める。
        let Command::ExportImage {
            annotation_scale,
            color,
            ..
        } = &file.commands[3].command
        else {
            panic!("ExportImage に戻る");
        };
        assert_eq!(*annotation_scale, 1.0);
        assert!(!*color);
        // 未知のフィールドは保持されない（旧バージョンで保存し直すと落ちる）。
        let saved = serde_json::to_string(&file).unwrap();
        for gone in [
            "version",
            "settings",
            "note",
            "interpolation",
            "zoom_to_fit",
            "new_measure",
            "sigma0",
            "tint",
            "label",
            "dpi",
        ] {
            assert!(
                !saved.contains(gone),
                "未知のフィールド {gone} が残っている: {saved}"
            );
        }
    }

    /// 必須のトップレベル キー（`app` / `commands`）が欠けると、ファイル
    /// 全体が読めないこと。旧バージョンが必須にしているキーは削れない。
    #[test]
    fn history_rejects_missing_required_top_level_fields() {
        let err = serde_json::from_str::<HistoryFile>(r#"{}"#).expect_err("app が無い");
        assert!(err.to_string().contains("missing field `app`"), "{err}");
        let err = serde_json::from_str::<HistoryFile>(r#"{"app": "nanomeasure"}"#)
            .expect_err("commands が無い");
        assert!(
            err.to_string().contains("missing field `commands`"),
            "{err}"
        );
    }

    /// コマンド行の必須キー（`enabled` / `command`）が欠けると読めないこと。
    #[test]
    fn history_rejects_missing_required_command_item_fields() {
        let no_enabled = r#"{"app": "nanomeasure", "commands": [{"command": {"type": "Rotate", "angle_deg": 1.0}}]}"#;
        let err = serde_json::from_str::<HistoryFile>(no_enabled).expect_err("enabled が無い");
        assert!(err.to_string().contains("missing field `enabled`"), "{err}");
        let no_command = r#"{"app": "nanomeasure", "commands": [{"enabled": true}]}"#;
        let err = serde_json::from_str::<HistoryFile>(no_command).expect_err("command が無い");
        assert!(err.to_string().contains("missing field `command`"), "{err}");
    }

    /// 未知のコマンド種類は無視できず、ファイル全体が読めなくなること。
    #[test]
    fn history_rejects_unknown_command_variant() {
        let json = r#"{"app": "nanomeasure", "commands": [{"enabled": true, "command": {"type": "Crop", "x": 1.0}}]}"#;
        let err = serde_json::from_str::<HistoryFile>(json).expect_err("未知の種類は読めない");
        assert!(err.to_string().contains("unknown variant `Crop`"), "{err}");
    }

    /// 未知の列挙値（単位・フィルタ種類）も同様にファイル全体を落とすこと。
    #[test]
    fn history_rejects_unknown_enum_values() {
        let json = r#"{"app": "nanomeasure", "commands": [{"enabled": true, "command": {"type": "SetScale", "pixels": 1.0, "length": 1.0, "unit": "in"}}]}"#;
        let err = serde_json::from_str::<HistoryFile>(json).expect_err("未知の単位は読めない");
        assert!(err.to_string().contains("unknown variant `in`"), "{err}");
        let err = serde_json::from_str::<Filter>(r#"{"kind": "lorentzian", "sigma": 1.0}"#)
            .expect_err("未知のフィルタは読めない");
        assert!(
            err.to_string().contains("unknown variant `lorentzian`"),
            "{err}"
        );
        let err = serde_json::from_str::<LengthUnit>(r#""in""#).expect_err("未知の単位は読めない");
        assert!(err.to_string().contains("unknown variant `in`"), "{err}");
    }

    /// 読めないパスはパニックせず、パスを含むエラー文字列になること
    /// （アプリはこれをステータスバーへ出す）。
    #[test]
    fn history_load_reports_message_for_unreadable_path() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("nanomeasure_missing_{stamp}.nmjson"));
        let err = HistoryFile::load(&path).expect_err("存在しないパスは読めない");
        assert!(
            err.contains("nanomeasure_missing_"),
            "パスが含まれる: {err}"
        );
    }

    /// 読み込んだ履歴は、フィッティング領域を UI の範囲へ丸め、存在しない
    /// グループ参照を直してから返ること（`HistoryFile::sanitized`）。
    #[test]
    fn history_load_sanitizes_values_and_group_refs() {
        let mut data = MeasureData::default();
        data.dist_fit1.width_px = 0;
        data.dist_fit1.length_px = 500;
        data.active_group = Some(42);
        let file = HistoryFile::new(vec![CommandItem::new(Command::Measure { data })]);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("nanomeasure_sanitize_{stamp}.nmjson"));
        file.save(&path).expect("保存できる");
        let loaded = HistoryFile::load(&path).expect("読み込める");
        std::fs::remove_file(&path).expect("後始末できる");
        let Command::Measure { data } = &loaded.commands[0].command else {
            panic!("Measure に戻る");
        };
        assert_eq!(data.dist_fit1.width_px, FIT_WIDTH_MIN, "UI の最小へ丸める");
        assert_eq!(
            data.dist_fit1.length_px, FIT_LENGTH_MAX,
            "UI の最大（100）へ丸める"
        );
        assert_eq!(data.active_group, None, "存在しないグループの参照は消える");
    }
}
