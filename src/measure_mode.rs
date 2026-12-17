//! 測長モード。右の command_panel の位置に測長ツール UI を表示し、
//! 画像上のクリックでツールを作成する。
//!
//! データは `Command::Measure` へ常にライブ反映される（既存ダイアログと
//! 同じ方式）。そのため、モードを閉じるだけなら変更はそのまま残る。
//! 明示的にキャンセルしたときだけ、確認を経て編集前の状態へ戻す。
//! ツール操作は Ctrl+Z / Ctrl+Shift+Z で undo / redo できる。

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

use egui::{
    Align2, Color32, Context, CursorIcon, FontId, Painter, Pos2, Rect, Sense, Stroke, Ui, Vec2,
};

use rust_i18n::t;

use crate::command::Command;
use crate::dialogs::set_command;
use crate::document::Document;
use crate::frame::Scale;
use crate::gray::Gray16;
use crate::measure::{
    AngleMode, ComputedMeasure, ComputedTool, FIT_LENGTH_MAX, FIT_LENGTH_MIN, FIT_WIDTH_MAX,
    FIT_WIDTH_MIN, FitMode, FitSettings, FitSign, GroupMode, MeasureData, MeasureTool, Pt2,
    SnapLine, ToolKind, angle_deg_between, format_angle, format_measurement, snap_angle_four,
    snap_distance,
};
use crate::measure_fit::{self, FitRegion, GaussFit};
use crate::settings::{AnnotationStyle, format_length};
use crate::view::ViewInfo;

/// undo / redo スタックの深さ上限。
const UNDO_LIMIT: usize = 100;

/// スナップ判定のしきい値（画面 px）。ズームによらず操作感を一定にする。
const SNAP_PX: f32 = 10.0;

/// 配置済みツールの選択判定のしきい値（画面 px）。端点・線分の両方に使う。
/// 画面 px 基準なので表示倍率を考慮した扱いになり、拡大しても画面上の
/// 判定半径は変わらない。
const PICK_PX: f32 = 20.0;

/// 範囲選択枠の辺の判定幅（画面 px）。
const RANGE_EDGE_PX: f32 = 6.0;

/// 範囲複製で「開始位置と同じクリック」とみなす距離（画面 px）。
/// これ未満の移動では複製せず、複製状態を維持する。
const RANGE_DUP_MIN_PX: f64 = 3.0;

/// 二点間測長（赤）。
pub(crate) const COLOR_DISTANCE: Color32 = Color32::from_rgb(235, 70, 70);
/// 境界線・オフセット線（紫）。
pub(crate) const COLOR_GUIDE: Color32 = Color32::from_rgb(175, 90, 235);
/// フィッティング領域の枠。フィッティング設定 1〜3 に合わせて色を変える。
pub(crate) const COLOR_REGION_OFF: Color32 = Color32::from_rgb(240, 160, 60); // 1: オレンジ
pub(crate) const COLOR_REGION_GAUSSIAN: Color32 = Color32::from_rgb(90, 180, 240); // 2: 水色
pub(crate) const COLOR_REGION_CDF: Color32 = Color32::from_rgb(150, 220, 90); // 3: 黄緑
/// 作成中・選択中の一時表示（橙）。
const COLOR_IN_PROGRESS: Color32 = Color32::from_rgb(255, 150, 60);
/// 範囲選択の枠線（水色）。
const COLOR_RANGE_FRAME: Color32 = Color32::from_rgb(110, 195, 255);

/// 測定値ラベルの文字サイズ（画面 px）。画像出力でも同じ見た目になるよう、
/// 出力倍率を掛けて使う。
pub(crate) const LABEL_FONT_PX: f32 = 12.0;
/// 二点間測長のラベルを線から離す距離（画面 px）。
pub(crate) const VALUE_LABEL_OFFSET_PX: f32 = 4.0;
/// 二点間測長の端点の y 差がこの値（画面 px）以上なら、ラベルを中点の
/// 中心に重ねて表示する（急な線でラベルが線から離れて見えるのを防ぐ）。
pub(crate) const VALUE_LABEL_CENTER_MIN_DY_PX: f32 = 24.0;
/// 角度ラベルを頂点から離す距離（画面 px）。
pub(crate) const ANGLE_LABEL_OFFSET_PX: f32 = 32.0;
/// ラベル背景の余白（画面 px）。
pub(crate) const LABEL_BG_PAD_PX: f32 = 2.0;
/// ラベル背景の角の丸み（画面 px）。
const LABEL_BG_RADIUS_PX: f32 = 2.0;

pub(crate) fn region_color(mode: FitMode) -> Color32 {
    match mode {
        FitMode::Off => COLOR_REGION_OFF,
        FitMode::Gaussian => COLOR_REGION_GAUSSIAN,
        FitMode::GaussianCdf => COLOR_REGION_CDF,
    }
}

/// フィッティング枠の 4 辺それぞれの色。添字は `corners()` の辺の順
/// （0: -fit 側の辺, 1: +avg 側, 2: +fit 側, 3: -avg 側。辺 1/3 が
/// フィッティング方向に走る）。
/// ガウシアン系はフィッティング方向に走る辺を符号で明/暗にし、
/// CDF 系は輝度が高くなる側の辺を明るく、逆の辺を暗くする。
pub(crate) fn region_edge_colors(mode: FitMode, sign: FitSign) -> [Color32; 4] {
    let base = region_color(mode);
    let bright = base.gamma_multiply(1.6);
    let dark = base.gamma_multiply(0.55);
    match (mode, sign) {
        (FitMode::Off, _) | (_, FitSign::Any) => [base; 4],
        (FitMode::Gaussian, FitSign::Positive) => [base, bright, base, bright],
        (FitMode::Gaussian, FitSign::Negative) => [base, dark, base, dark],
        // CDF の正 = fit 方向に輝度が上がる = +fit 側の辺（2）が明るい。
        (FitMode::GaussianCdf, FitSign::Positive) => [dark, base, bright, base],
        (FitMode::GaussianCdf, FitSign::Negative) => [bright, base, dark, base],
    }
}

/// 作成中のツールの状態（未確定なので data.tools には入っていない）。
#[derive(Clone, Debug, PartialEq)]
enum InProgress {
    /// 端点 1 を置いた後の二点間測長。p1_line はスナップ中の直線。
    Distance { p1: Pt2, p1_line: Option<SnapLine> },
    /// 端点 1 を置いた後の境界線。
    Boundary { p1: Pt2 },
    /// オフセット線: 選択した境界線と現在の距離（符号付き px）。
    OffsetPick { source: u64, distance: f64 },
    /// Array ツール: 複製元（クリックで 1 つ、または範囲ドラッグで選んだ
    /// 測長）と、ドラッグ開始位置・現在位置、複製数。ドラッグ中は方向と
    /// 距離のプレビューを描き、クリックで確定する。
    Array {
        srcs: Vec<u64>,
        start: Pt2,
        current: Pt2,
        count: usize,
    },
    /// 削除ツールの矩形ドラッグ中（この矩形内のツールを一括削除する）。
    DeleteRect { start: Pt2, current: Pt2 },
    /// Array ツールの範囲ドラッグ中（この矩形内の測長を複製対象にする）。
    /// 削除ツールの矩形ドラッグと同じ仕組み。
    ArrayRect { start: Pt2, current: Pt2 },
    /// 角度測定: 1 点目を置いた状態。
    Angle { p1: Pt2 },
    /// 角度測定: 2 点目（共有頂点）まで置いた状態。
    AngleSecond { p1: Pt2, p2: Pt2 },
}

/// ツールボタンの選択。None は非選択状態（Esc で解除、パンが使える）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolButton {
    #[default]
    Distance,
    Angle,
    Boundary,
    Offset,
    /// クリックで 1 つ（境界線も可）、ドラッグで範囲内の測長を選び、
    /// 方向と距離を指定して等間隔に複製（配列）する。
    Array,
    /// 四角形で測長をまとめて選択し、一括移動する。
    Select,
    /// クリックで 1 つ、ドラッグで矩形内のツールをまとめて削除する。
    Delete,
}

impl ToolButton {
    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Distance => t!("mm.tool.distance"),
            Self::Angle => t!("mm.tool.angle"),
            Self::Boundary => t!("mm.tool.boundary"),
            Self::Offset => t!("mm.tool.offset"),
            Self::Array => t!("mm.tool.array"),
            Self::Select => t!("mm.tool.select"),
            Self::Delete => t!("mm.tool.delete"),
        }
    }

    /// ツールボタンに表示するショートカットキー（単キー）。
    pub fn key_hint(self) -> &'static str {
        match self {
            Self::Distance => "D",
            Self::Angle => "A",
            Self::Boundary => "B",
            Self::Offset => "O",
            Self::Array => "L",
            Self::Select => "S",
            Self::Delete => "X",
        }
    }
}

/// 範囲選択で選ばれた測長と選択枠（画像座標の軸平行矩形）。
#[derive(Clone, Debug, PartialEq)]
struct RangeSelection {
    ids: Vec<u64>,
    min: Pt2,
    max: Pt2,
}

/// undo / redo 1 段分。測長データと範囲選択（枠）をまとめて記録する。
/// 範囲選択の移動・変形は測長と同じ操作として戻す必要があるため。
#[derive(Clone)]
struct Snapshot {
    data: MeasureData,
    range_selection: Option<RangeSelection>,
}

/// 範囲選択ツールのドラッグ状態。
#[derive(Clone, Debug, PartialEq)]
enum RangeState {
    /// 枠を作成中（対角をドラッグ）。
    Drawing { start: Pt2, current: Pt2 },
    /// 枠の中をドラッグして選択測長をまとめて平行移動中。
    /// `orig` はドラッグ開始時の各測長の端点（角度は 3 点目も持つ）。
    Moving {
        start: Pt2,
        orig_min: Pt2,
        orig_max: Pt2,
        orig: Vec<(u64, Pt2, Pt2, Option<Pt2>)>,
    },
    /// Ctrl+クリックで選択測長の複製中（プレビューはカーソル位置に描く）。
    /// 2 回目のクリックで位置を決定し、`count`（ホイールで 1..=20 に調整）
    /// に分割した位置へコピーをまとめて配置する。
    Duplicating {
        start: Pt2,
        current: Pt2,
        count: usize,
        orig: Vec<(u64, Pt2, Pt2, Option<Pt2>)>,
    },
    /// 枠の辺・角をドラッグして拡大縮小中。反対側の辺を基準に、選択された
    /// 測長の端点も枠と同じ線形写像で動かす。`orig` はドラッグ開始時の
    /// 各測長の端点（角度は 3 点目も持つ）。
    Resizing {
        orig_min: Pt2,
        orig_max: Pt2,
        /// どの辺がドラッグに追従するか（x/y それぞれ min/max 側）。
        min_x: bool,
        max_x: bool,
        min_y: bool,
        max_y: bool,
        orig: Vec<(u64, Pt2, Pt2, Option<Pt2>)>,
    },
}

/// 枠への当たり判定の結果。
enum RangeHit {
    None,
    Move,
    Resize {
        min_x: bool,
        max_x: bool,
        min_y: bool,
        max_y: bool,
    },
}

/// 移動する端点の側。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndpointWhich {
    P1,
    P2,
    /// 角度測定の 3 点目（頂点 p2 の反対側）。
    P3,
}

/// 非選択状態で選択したツールのドラッグ移動の状態。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// 端点だけを動かす（もう片方の端点は固定）。
    Endpoint { id: u64, which: EndpointWhich },
    /// ツール全体を平行移動する。
    Whole {
        id: u64,
        start: Pt2,
        orig_p1: Pt2,
        orig_p2: Pt2,
        /// 角度測定のみ。3 点目も同じ差分で動かす。
        orig_p3: Option<Pt2>,
    },
}

/// フィッティング設定ポップアップの編集対象（ツールごとの設定を持つ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FitPopupTarget {
    /// 二点間測長の端点 1 / 端点 2。
    Dist1 {
        tool: u64,
    },
    Dist2 {
        tool: u64,
    },
    /// 境界線。
    Boundary {
        tool: u64,
    },
}

/// 結果リストの UI から集めた操作（描画中は data を借りているため後処理する）。
enum ResultAction {
    SelectNewGroup,
    /// "new group" のダブルクリック: 空のグループを作成して名前編集を始める。
    NewGroupAndRename,
    SelectGroup(u64),
    BeginRename(u64),
    Rename(u64, String),
    DeleteTool(u64),
    /// グループと、そのグループに属するツールをまとめて削除。
    DeleteGroup(u64),
    /// グループ内で測定結果を上下に動かす（番号は表示時に振り直す）。
    MoveTool {
        gid: u64,
        id: u64,
        delta: isize,
    },
    /// 測定を別のグループの末尾へ移動する（同じ種類のグループのみ）。
    MoveToolToGroup {
        id: u64,
        dst: u64,
    },
    /// グループ内を代表座標（anchor_point）の x / y で昇順に並べ替える。
    SortGroup {
        gid: u64,
        key: SortKey,
    },
    /// グループを結果リストの並びで上下に動かす。
    MoveGroup {
        gid: u64,
        delta: isize,
    },
    /// src グループを dst グループへ結合する（src は削除される）。
    MergeGroup {
        src: u64,
        dst: u64,
    },
    /// 全グループの統計データをクリップボードへコピー。
    CopyStats,
    /// 1 グループの測長結果一覧をクリップボードへコピー。
    CopyGroupData(u64),
}

/// グループ内ソートのキー。代表座標のどちらの軸で比較するか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortKey {
    X,
    Y,
}

#[derive(Default)]
pub struct MeasureMode {
    pub open: bool,
    /// 編集対象のタブとコマンド行。
    pub(crate) tab: usize,
    pub(crate) index: usize,
    created: bool,
    original: Option<Command>,
    /// 作業コピー。変更は常に doc 側のコマンドへライブ反映する。
    data: MeasureData,
    /// 選択中のツールボタン。None = 非選択（Esc で解除。パンは右ドラッグ）。
    tool: Option<ToolButton>,
    /// 二点間測長のフィッティング設定 UI で端点 1/2 のどちらを表示するか。
    ep_tab: bool,
    /// 非選択状態で選択した配置済みツール。
    selected: Option<u64>,
    /// 選択ツールのドラッグ移動中。
    drag: Option<Drag>,
    /// ドラッグ開始時のフィッティング済み計算結果。ドラッグ中は選択ツール
    /// だけ生の位置で描き、他のツールはこのキャッシュで描く（毎フレームの
    /// フィッティング再計算を避けつつ、二重線の重なりも出さない）。
    drag_fitted: Option<Arc<ComputedMeasure>>,
    /// 作業コピーのフィッティング込み計算結果（[`Self::computed`] 参照）。
    session: RefCell<Option<SessionCompute>>,
    /// フィッティング設定ポップアップの編集対象。
    popup: Option<FitPopupTarget>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// キャンセルの確認モーダルを表示中か。
    confirm_cancel: bool,
    /// 名前編集中のグループ（id）。
    rename: Option<u64>,
    rename_text: String,
    /// 作成中のツール（端点 1 だけ置かれたものや、選択中の元ツール）。
    in_progress: Option<InProgress>,
    /// Array / 範囲複製のホイール入力の累積（20.0 たまるごとに複製数を 1 増減）。
    scroll_accum: f32,
    /// 範囲選択で選ばれた測長と枠。
    range_selection: Option<RangeSelection>,
    /// 範囲選択ツールのドラッグ状態（枠の作成・移動・リサイズ）。
    range_state: Option<RangeState>,
}

/// 編集セッションの計算結果と、その計算に使った入力。
struct SessionCompute {
    data: MeasureData,
    image: Arc<Gray16>,
    scale: Option<Scale>,
    computed: Arc<ComputedMeasure>,
}

impl MeasureMode {
    /// 作業コピーのフィッティング込み計算結果。描画・結果リスト・クリック
    /// 判定が同じフレームで何度も参照するので、データ・画像・スケールが
    /// 前回と同じなら計算し直さずに使い回す（フィッティングは編集で
    /// データが変わったときだけ走る）。
    fn computed(&self, img: &Arc<Gray16>, scale: Option<Scale>) -> Arc<ComputedMeasure> {
        let mut cache = self.session.borrow_mut();
        if let Some(c) = cache.as_ref()
            && c.data == self.data
            && Arc::ptr_eq(&c.image, img)
            && c.scale == scale
        {
            return c.computed.clone();
        }
        let computed = Arc::new(self.data.compute(img, scale));
        *cache = Some(SessionCompute {
            data: self.data.clone(),
            image: img.clone(),
            scale,
            computed: computed.clone(),
        });
        computed
    }

    /// 表示・判定に使う計算結果。ドラッグ中はドラッグ開始時の結果を使い、
    /// ドラッグの毎フレームでフィッティングし直さない（離した時点で再計算）。
    fn computed_or_drag(&self, img: &Arc<Gray16>, scale: Option<Scale>) -> Arc<ComputedMeasure> {
        match &self.drag_fitted {
            Some(fitted) => fitted.clone(),
            None => self.computed(img, scale),
        }
    }

    /// スナップ対象の直線。ドラッグ中はドラッグ開始時の位置を使う。
    fn snap_lines(&self, img: &Arc<Gray16>, scale: Option<Scale>) -> Vec<SnapLine> {
        self.data
            .snap_lines_from(&self.computed_or_drag(img, scale))
    }

    /// 新しい測長コマンドを追加してモードに入る。
    pub fn open_new(&mut self, doc: &mut Document, tab: usize) {
        let index = doc.push_command(Command::Measure {
            data: MeasureData::default(),
        });
        self.start(doc, tab, index, true);
    }

    /// 既存の測長コマンドを編集する。
    pub fn open_edit(&mut self, doc: &mut Document, tab: usize, index: usize) {
        self.start(doc, tab, index, false);
    }

    fn start(&mut self, doc: &Document, tab: usize, index: usize, created: bool) {
        let original = doc.commands.get(index).map(|c| c.command.clone());
        self.data = match &original {
            Some(Command::Measure { data }) => data.clone(),
            _ => MeasureData::default(),
        };
        self.tab = tab;
        self.index = index;
        self.created = created;
        self.original = original;
        self.open = true;
        self.tool = None;
        self.ep_tab = false;
        self.selected = None;
        self.drag = None;
        self.drag_fitted = None;
        *self.session.get_mut() = None;
        self.popup = None;
        self.undo.clear();
        self.redo.clear();
        self.confirm_cancel = false;
        self.rename = None;
        self.rename_text.clear();
        self.in_progress = None;
        self.scroll_accum = 0.0;
        self.range_selection = None;
        self.range_state = None;
    }

    /// 編集を破棄してモードを閉じる（新規分のコマンドは取り除く）。
    pub fn revert(&mut self, doc: &mut Document) {
        if !self.open {
            return;
        }
        if matches!(
            doc.commands.get(self.index).map(|c| &c.command),
            Some(Command::Measure { .. })
        ) {
            if self.created {
                doc.remove_command(self.index);
            } else if let Some(original) = self.original.take() {
                set_command(doc, self.index, original);
            }
        }
        self.open = false;
        self.undo.clear();
        self.redo.clear();
        *self.session.get_mut() = None;
    }

    /// 変更を反映したままモードを終了する。データは既に doc へライブ反映
    /// されているので、ここではセッションの後片付けだけを行う。
    pub fn commit(&mut self) {
        if !self.open {
            return;
        }
        self.original = None;
        self.open = false;
        self.undo.clear();
        self.redo.clear();
        *self.session.get_mut() = None;
    }

    // -------------------------------------------------- undo / redo

    /// 1 論理操作の記録を開始する（スライダーのドラッグ開始時などに呼ぶ）。
    fn begin_change(&mut self) {
        self.undo.push(Snapshot {
            data: self.data.clone(),
            range_selection: self.range_selection.clone(),
        });
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// 現状をスナップショットへまとめる。
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            data: self.data.clone(),
            range_selection: self.range_selection.clone(),
        }
    }

    /// 記録済みの変更を doc 側へ反映する。
    fn apply_change(&mut self, doc: &mut Document) {
        // リンク中は端点 2 の設定を端点 1 に追従させる（doc と self.data を
        // 常に一致させるため、反映のたびに同期する）。
        if self.data.link_fit {
            self.data.dist_fit2 = self.data.dist_fit1;
        }
        set_command(
            doc,
            self.index,
            Command::Measure {
                data: self.data.clone(),
            },
        );
    }

    /// クリック 1 回で完結する変更（ラジオ選択など）。
    fn change_once(&mut self, doc: &mut Document) {
        self.begin_change();
        self.apply_change(doc);
    }

    /// 現状を undo に積んでから変更を適用する（ツール追加・削除など）。
    fn mutate(&mut self, doc: &mut Document, f: impl FnOnce(&mut MeasureData)) {
        self.begin_change();
        f(&mut self.data);
        self.apply_change(doc);
    }

    pub fn handle_shortcuts(&mut self, ctx: &Context, doc: &mut Document) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let undo = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
        let redo = egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::Z,
        );
        if ctx.input_mut(|i| i.consume_shortcut(&undo)) {
            self.undo(doc);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&redo)) {
            self.redo(doc);
        }
        // ツール選択の単キーショートカット（ツール名の頭文字）。
        // 同じキーを再び押すと選択解除（Esc と同じ）。
        const TOOL_KEYS: &[(egui::Key, ToolButton)] = &[
            (egui::Key::D, ToolButton::Distance),
            (egui::Key::A, ToolButton::Angle),
            (egui::Key::B, ToolButton::Boundary),
            (egui::Key::O, ToolButton::Offset),
            (egui::Key::L, ToolButton::Array),
            (egui::Key::S, ToolButton::Select),
            (egui::Key::X, ToolButton::Delete),
        ];
        for (key, tool) in TOOL_KEYS {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, *key)) {
                self.select_tool(*tool);
            }
        }
    }

    /// ツールを選択する。同じツールが選択中なら解除（Esc と同じ）。
    /// 作成中のツール・選択・範囲選択はツール切替でクリアする。
    fn select_tool(&mut self, tool: ToolButton) {
        self.tool = if self.tool == Some(tool) {
            None
        } else {
            Some(tool)
        };
        self.in_progress = None;
        self.selected = None;
        self.drag = None;
        self.drag_fitted = None;
        self.range_selection = None;
        self.range_state = None;
    }

    fn undo(&mut self, doc: &mut Document) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(self.snapshot());
            if self.redo.len() > UNDO_LIMIT {
                self.redo.remove(0);
            }
            self.restore_snapshot(prev, doc);
        }
    }

    fn redo(&mut self, doc: &mut Document) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(self.snapshot());
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
            self.restore_snapshot(next, doc);
        }
    }

    /// スナップショットの内容（測長データ + 範囲選択の枠）を復元する。
    /// ドラッグ途中の状態は復元対象にしない。
    fn restore_snapshot(&mut self, snap: Snapshot, doc: &mut Document) {
        self.data = snap.data;
        self.range_selection = snap.range_selection;
        self.range_state = None;
        // undo / redo で名前編集中のグループが消えたら、編集状態も解除する。
        if self.rename.is_some_and(|gid| !self.data.has_group(gid)) {
            self.rename = None;
            self.rename_text.clear();
        }
        self.apply_change(doc);
    }

    // ------------------------------------------------------ パネル UI

    /// 右パネル（command_panel と同じ場所）に測長 UI を表示する。
    pub fn show_panel(&mut self, ui: &mut Ui, doc: &mut Document, digits: u8) {
        if !self.open {
            return;
        }
        // 編集中にコマンド行が消えたり差し替わったら閉じる。
        if !matches!(
            doc.commands.get(self.index).map(|c| &c.command),
            Some(Command::Measure { .. })
        ) {
            self.open = false;
            return;
        }

        let mut confirmed = false;
        let mut cancel_requested = false;

        egui::Panel::right("command_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .show(ui, |ui| {
                // 決定・キャンセルは常に見えるよう最下部に固定する。
                egui::Panel::bottom("measure_confirm_buttons").show(ui, |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        // 変更は常に反映済みなので、OK は「反映したまま閉じる」。
                        if ui.button(t!("dlg.ok").as_ref()).clicked() {
                            confirmed = true;
                        }
                        if ui.button(t!("dlg.cancel").as_ref()).clicked() {
                            cancel_requested = true;
                        }
                    });
                    ui.weak(t!("mm.live_hint").as_ref());
                    ui.add_space(2.0);
                });

                // 残りは 1 つのスクロール領域にまとめる。ウィンドウが低くても
                // 設定・ツール・結果を見切れずにスクロールできる。
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.strong(t!("mm.panel_title").as_ref());
                        ui.separator();

                        self.settings_ui(ui, doc);
                        ui.separator();
                        self.tools_ui(ui, doc, digits);
                        ui.separator();
                        self.results_ui(ui, doc, digits);
                    });
            });

        if confirmed {
            self.commit();
        } else if cancel_requested {
            // 変更の有無にかかわらず、破棄してよいかを必ず確認する。
            self.popup = None;
            self.confirm_cancel = true;
        }
    }

    /// フィッティング領域をダブルクリック/右クリックしたときに開く
    /// 設定ポップアップ。
    pub fn show_fit_popup(&mut self, ctx: &Context, doc: &mut Document) {
        let Some(target) = self.popup else {
            return;
        };
        let mut open = true;
        let mut outcome = FitUiOutcome::default();
        let mut target_gone = false;
        egui::Window::new(t!("mm.fit_title").as_ref())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(t!("mm.fit_intro").as_ref());
                ui.add_space(4.0);
                // ツールごとの設定を直接編集する（この測長だけに効く）。
                let fit = match target {
                    FitPopupTarget::Dist1 { tool } => self
                        .data
                        .tools
                        .iter_mut()
                        .find(|t| t.id() == tool)
                        .and_then(|t| match t {
                            MeasureTool::Distance { fit1, .. } => Some(fit1),
                            _ => None,
                        }),
                    FitPopupTarget::Dist2 { tool } => self
                        .data
                        .tools
                        .iter_mut()
                        .find(|t| t.id() == tool)
                        .and_then(|t| match t {
                            MeasureTool::Distance { fit2, .. } => Some(fit2),
                            _ => None,
                        }),
                    FitPopupTarget::Boundary { tool } => self
                        .data
                        .tools
                        .iter_mut()
                        .find(|t| t.id() == tool)
                        .and_then(|t| match t {
                            MeasureTool::Boundary { fit, .. } => Some(fit),
                            _ => None,
                        }),
                };
                match fit {
                    Some(fit) => outcome = fit_settings_ui(ui, fit),
                    // 対象のツールが消えていたら閉じる。
                    None => target_gone = true,
                }
                ui.separator();
                // フィッティングの確認用プロット（輝度とフィット曲線）。
                self.fit_plot_ui(ui, doc, target);
            });
        if !open || target_gone {
            self.popup = None;
        }
        self.handle_fit_outcome(doc, outcome);
    }

    /// ポップアップ下部のフィッティング確認プロット。輝度プロファイルを
    /// 灰線、フィット曲線を橙線で描く。
    /// フィッティングなしのモードではクリック位置（領域の中心）に縦線を引く。
    fn fit_plot_ui(&self, ui: &mut Ui, doc: &Document, target: FitPopupTarget) {
        let Some(img) = doc.input_to(self.index).map(|f| f.image.clone()) else {
            return;
        };
        let scale = doc.input_to(self.index).and_then(|f| f.scale);
        let computed = self.computed(&img, scale);
        let tool_id = match target {
            FitPopupTarget::Dist1 { tool }
            | FitPopupTarget::Dist2 { tool }
            | FitPopupTarget::Boundary { tool } => tool,
        };
        let Some(t) = computed.by_id(tool_id) else {
            return;
        };
        let region_index = match target {
            FitPopupTarget::Dist1 { .. } => 0,
            FitPopupTarget::Dist2 { .. } => 1,
            FitPopupTarget::Boundary { .. } => 0,
        };
        let Some(region) = t.fit_regions.get(region_index) else {
            return;
        };
        let (profile, fit) = measure_fit::fit_profile(&img, region);
        draw_profile_plot(ui, &profile, fit, region);
    }

    /// キャンセルの確認モーダル。変更を破棄してよいかを必ず選ばせる
    /// （背景の操作はモーダルがブロックする）。
    pub fn show_confirm_modal(&mut self, ctx: &Context, doc: &mut Document) {
        if !self.confirm_cancel || !self.open {
            return;
        }
        let mut confirmed = false;
        let mut keep_editing = false;
        egui::Modal::new(egui::Id::new("measure_cancel_confirm")).show(ctx, |ui| {
            ui.strong(t!("mm.cancel_title").as_ref());
            ui.add_space(4.0);
            ui.label(t!("mm.cancel_confirm").as_ref());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(t!("mm.yes").as_ref()).clicked() {
                    confirmed = true;
                }
                if ui.button(t!("mm.no").as_ref()).clicked() {
                    keep_editing = true;
                }
            });
        });
        if confirmed || keep_editing {
            self.confirm_cancel = false;
        }
        if confirmed {
            self.revert(doc);
        }
    }

    /// 設定 UI。
    fn settings_ui(&mut self, ui: &mut Ui, doc: &mut Document) {
        ui.strong(t!("mm.settings").as_ref());
        ui.horizontal(|ui| {
            ui.label(t!("mm.angle_label").as_ref());
            if ui
                .radio_value(
                    &mut self.data.prefs.angle,
                    AngleMode::FourDir,
                    t!("mm.angle_four").as_ref(),
                )
                .changed()
                || ui
                    .radio_value(
                        &mut self.data.prefs.angle,
                        AngleMode::Free,
                        t!("mm.angle_free").as_ref(),
                    )
                    .changed()
            {
                self.change_once(doc);
            }
        });
        ui.weak(t!("mm.shift_angle_hint").as_ref());
        ui.horizontal(|ui| {
            ui.label(t!("mm.snap_label").as_ref());
            if ui
                .radio_value(&mut self.data.prefs.snap, true, "on")
                .changed()
                || ui
                    .radio_value(&mut self.data.prefs.snap, false, "off")
                    .changed()
            {
                self.change_once(doc);
            }
        });
        ui.horizontal(|ui| {
            ui.label(t!("mm.duplicate_label").as_ref());
            if ui
                .radio_value(
                    &mut self.data.prefs.duplicate,
                    GroupMode::NewGroup,
                    t!("mm.group_add").as_ref(),
                )
                .changed()
                || ui
                    .radio_value(
                        &mut self.data.prefs.duplicate,
                        GroupMode::Keep,
                        t!("mm.group_keep").as_ref(),
                    )
                    .changed()
            {
                self.change_once(doc);
            }
        });
    }

    fn tools_ui(&mut self, ui: &mut Ui, doc: &mut Document, digits: u8) {
        ui.strong(t!("mm.tools").as_ref());
        ui.add_space(2.0);
        // 章ごとに分けて配置する。
        ui.label(
            egui::RichText::new(t!("mm.section_measure").as_ref())
                .small()
                .weak(),
        );
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            self.tool_button(ui, ToolButton::Distance);
            self.tool_button(ui, ToolButton::Angle);
        });
        ui.label(
            egui::RichText::new(t!("mm.section_helper").as_ref())
                .small()
                .weak(),
        );
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            self.tool_button(ui, ToolButton::Boundary);
            self.tool_button(ui, ToolButton::Offset);
        });
        ui.label(
            egui::RichText::new(t!("mm.section_duplicate").as_ref())
                .small()
                .weak(),
        );
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            self.tool_button(ui, ToolButton::Array);
        });
        ui.label(
            egui::RichText::new(t!("mm.section_select").as_ref())
                .small()
                .weak(),
        );
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            self.tool_button(ui, ToolButton::Select);
            self.tool_button(ui, ToolButton::Delete);
        });
        ui.add_space(4.0);

        // フィッティング設定（二点間測長と境界線のみ）。
        match self.tool {
            Some(ToolButton::Distance) => {
                ui.weak(t!("mm.hint_distance").as_ref());
                ui.horizontal(|ui| {
                    ui.label(t!("mm.endpoint_label").as_ref());
                    if ui.selectable_label(!self.ep_tab, "1").clicked() {
                        self.ep_tab = false;
                    }
                    if ui.selectable_label(self.ep_tab, "2").clicked() {
                        self.ep_tab = true;
                    }
                    if ui.toggle_value(&mut self.data.link_fit, "link").changed() {
                        // ON では端点 2 が端点 1 のコピーに置き換わるので、
                        // ON/OFF とも 1 操作として記録する。
                        self.begin_change();
                        self.apply_change(doc);
                    }
                });
                let outcome = if self.ep_tab {
                    let mut outcome = FitUiOutcome::default();
                    // リンク中は端点 2 の個別編集を無効化（値は端点 1 のコピー）。
                    ui.add_enabled_ui(!self.data.link_fit, |ui| {
                        outcome = fit_settings_ui(ui, &mut self.data.dist_fit2);
                    });
                    outcome
                } else {
                    fit_settings_ui(ui, &mut self.data.dist_fit1)
                };
                self.handle_fit_outcome(doc, outcome);
            }
            Some(ToolButton::Boundary) => {
                ui.weak(t!("mm.hint_boundary").as_ref());
                let outcome = fit_settings_ui(ui, &mut self.data.boundary_fit);
                self.handle_fit_outcome(doc, outcome);
            }
            Some(ToolButton::Angle) => {
                ui.weak(t!("mm.hint_angle").as_ref());
            }
            Some(ToolButton::Offset) => {
                ui.weak(t!("mm.hint_offset").as_ref());
                self.offset_fine_tune_ui(ui, doc, digits);
            }
            Some(ToolButton::Array) => {
                ui.weak(t!("mm.hint_duplicate").as_ref());
            }
            Some(ToolButton::Select) => {
                ui.weak(t!("mm.hint_range").as_ref());
            }
            Some(ToolButton::Delete) => {
                ui.weak(t!("mm.hint_delete").as_ref());
            }
            None => {
                ui.weak(t!("mm.hint_none").as_ref());
            }
        }
    }

    fn tool_button(&mut self, ui: &mut Ui, tool: ToolButton) {
        let selected = self.tool == Some(tool);
        // ラベルにショートカットキーを添える（言語によらず同じキー）。
        let text = format!("{} ({})", tool.label(), tool.key_hint());
        if ui.selectable_label(selected, text).clicked() {
            self.select_tool(tool);
        }
    }

    fn handle_fit_outcome(&mut self, doc: &mut Document, outcome: FitUiOutcome) {
        if outcome.began_change || outcome.committed {
            self.begin_change();
        }
        if outcome.changed || outcome.committed {
            self.apply_change(doc);
        }
    }

    /// 最後に作成したオフセット線の距離を数値で微調整する。
    /// スケールが設定されていれば実寸の値（単位表示）で編集し、
    /// データへは px に戻して保存する。
    fn offset_fine_tune_ui(&mut self, ui: &mut Ui, doc: &mut Document, digits: u8) {
        let last = self.data.tools.iter().rev().find_map(|t| match t {
            MeasureTool::Offset { id, distance, .. } => Some((*id, *distance)),
            _ => None,
        });
        let Some((id, mut distance)) = last else {
            return;
        };
        let scale = doc.input_to(self.index).and_then(|f| f.scale);
        ui.horizontal(|ui| {
            ui.label(t!("mm.offset_label").as_ref());
            let resp = match scale {
                // スケールあり: 実寸で編集する（ドラッグ感度も実寸換算）。
                Some(s) => {
                    let mut value = distance * s.per_px();
                    let resp = ui.add(
                        egui::DragValue::new(&mut value)
                            .speed((0.5 * s.per_px()) as f32)
                            .max_decimals(digits as usize),
                    );
                    if resp.changed() {
                        distance = value / s.per_px();
                    }
                    resp
                }
                None => ui.add(egui::DragValue::new(&mut distance).speed(0.5)),
            };
            if resp.drag_started() {
                self.begin_change();
            }
            if resp.changed() {
                if let Some(t) = self.data.tools.iter_mut().find(|t| t.id() == id)
                    && let MeasureTool::Offset { distance: d, .. } = t
                {
                    *d = distance;
                }
                self.apply_change(doc);
            }
            ui.label(scale.map_or("px", |s| s.unit.label()));
        });
    }

    fn results_ui(&mut self, ui: &mut Ui, doc: &mut Document, digits: u8) {
        let (img, scale) = match doc.input_to(self.index) {
            Some(frame) => (frame.image.clone(), frame.scale),
            None => return,
        };
        let computed = self.computed_or_drag(&img, scale);
        let mut actions = Vec::new();

        // 見出しの隣に、全グループの統計をコピーするボタンを置く。
        ui.horizontal(|ui| {
            ui.strong(t!("mm.results").as_ref());
            if ui
                .small_button(t!("mm.copy_stats").as_ref())
                .on_hover_text(t!("mm.copy_stats_hover").as_ref())
                .clicked()
            {
                actions.push(ResultAction::CopyStats);
            }
        });

        // 特殊行 "new group"。チェックされていたら新測定でグループ生成。
        // ダブルクリックでは空のグループを作り、その名前の編集を始める。
        let new_group = ui
            .radio(self.data.active_group.is_none(), "new group")
            .on_hover_text(t!("mm.new_group_hover").as_ref());
        if new_group.double_clicked() {
            actions.push(ResultAction::NewGroupAndRename);
        } else if new_group.clicked() {
            actions.push(ResultAction::SelectNewGroup);
        }

        for (gi, g) in self.data.groups.iter().enumerate() {
            let gid = g.id;
            let selected = self.data.active_group == Some(gid);
            ui.horizontal(|ui| {
                if ui.radio(selected, "").clicked() {
                    actions.push(ResultAction::SelectGroup(gid));
                }
                if self.rename == Some(gid) {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.rename_text).desired_width(110.0),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        actions.push(ResultAction::Rename(
                            gid,
                            self.rename_text.trim().to_owned(),
                        ));
                    } else if resp.lost_focus() {
                        // Enter 以外（Esc やクリック逸れ）は名前変更を取り消す。
                        actions.push(ResultAction::Rename(gid, String::new()));
                    }
                } else {
                    let name = if g.name.is_empty() {
                        t!("mm.unnamed").into_owned()
                    } else {
                        g.name.clone()
                    };
                    let resp = ui
                        .add(egui::Label::new(name).sense(egui::Sense::click()))
                        .on_hover_text(t!("mm.rename_hover").as_ref());
                    if resp.double_clicked() {
                        actions.push(ResultAction::BeginRename(gid));
                    }
                    // グループの種類（距離 / 角度）を名前の隣に小さく示す。
                    let kind_label = match g.kind() {
                        ToolKind::Angle => t!("mm.tool.angle"),
                        _ => t!("mm.tool.distance"),
                    };
                    ui.label(egui::RichText::new(kind_label.as_ref()).small().weak());
                    // グループの並びを上下に動かす。
                    if ui
                        .add_enabled(gi > 0, egui::Button::new("▲").small())
                        .on_hover_text(t!("mm.move_group_up_hover").as_ref())
                        .clicked()
                    {
                        actions.push(ResultAction::MoveGroup { gid, delta: -1 });
                    }
                    if ui
                        .add_enabled(
                            gi + 1 < self.data.groups.len(),
                            egui::Button::new("▼").small(),
                        )
                        .on_hover_text(t!("mm.move_group_down_hover").as_ref())
                        .clicked()
                    {
                        actions.push(ResultAction::MoveGroup { gid, delta: 1 });
                    }
                    // 右クリックメニュー: クリップボードへのコピー。
                    resp.context_menu(|ui| {
                        let has_data = !self.data.group_tools(gid).is_empty();
                        if ui
                            .add_enabled(has_data, egui::Button::new(t!("mm.copy_data").as_ref()))
                            .on_disabled_hover_text(t!("mm.no_data_hover").as_ref())
                            .clicked()
                        {
                            ui.close();
                            actions.push(ResultAction::CopyGroupData(gid));
                        }
                        if ui
                            .add_enabled(has_data, egui::Button::new(t!("mm.sort_x").as_ref()))
                            .on_disabled_hover_text(t!("mm.no_data_hover").as_ref())
                            .clicked()
                        {
                            ui.close();
                            actions.push(ResultAction::SortGroup {
                                gid,
                                key: SortKey::X,
                            });
                        }
                        if ui
                            .add_enabled(has_data, egui::Button::new(t!("mm.sort_y").as_ref()))
                            .on_disabled_hover_text(t!("mm.no_data_hover").as_ref())
                            .clicked()
                        {
                            ui.close();
                            actions.push(ResultAction::SortGroup {
                                gid,
                                key: SortKey::Y,
                            });
                        }
                        // 結合: 同種グループの名前を候補に出す。
                        ui.menu_button(t!("mm.merge_group").as_ref(), |ui| {
                            let mut has_target = false;
                            for other in &self.data.groups {
                                if other.id == gid || other.kind() != g.kind() {
                                    continue;
                                }
                                has_target = true;
                                let name = if other.name.is_empty() {
                                    t!("mm.unnamed").into_owned()
                                } else {
                                    other.name.clone()
                                };
                                if ui.button(name).clicked() {
                                    ui.close();
                                    actions.push(ResultAction::MergeGroup {
                                        src: gid,
                                        dst: other.id,
                                    });
                                }
                            }
                            if !has_target {
                                ui.weak(t!("mm.merge_no_target").as_ref());
                            }
                        });
                    });
                }
                // グループごとの一括削除。
                if ui
                    .small_button("×")
                    .on_hover_text(t!("mm.delete_group_hover").as_ref())
                    .clicked()
                {
                    actions.push(ResultAction::DeleteGroup(gid));
                }
                if let Some(stat) = group_stat(&computed, gid, scale, digits) {
                    ui.label(egui::RichText::new(stat).weak());
                }
            });

            // グループ内の測定結果（インデント + 自動採番）。番号は
            // グループごとに振り直さず、種類ごとに全体で通しに振る
            // （画像ラベルと同じ computed.numbers を使う）。
            let ids = self.data.group_tools(gid);
            for (n, tid) in ids.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    let num = computed.number(*tid).unwrap_or(0);
                    match computed.by_id(*tid) {
                        Some(t) => {
                            // 角度はスケール換算せず表示桁数 + °。
                            let value = match t.kind {
                                ToolKind::Angle => t
                                    .angle_deg
                                    .map(|d| format_angle(d, digits))
                                    .unwrap_or_default(),
                                _ => t
                                    .length_px
                                    .map(|l| format_measurement(l, scale, digits))
                                    .unwrap_or_default(),
                            };
                            ui.label(format!("#{num}  {value}"));
                        }
                        None => {
                            ui.label(format!("#{num}"));
                        }
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text(t!("mm.delete_tool_hover").as_ref())
                        .clicked()
                    {
                        actions.push(ResultAction::DeleteTool(*tid));
                    }
                    if ui
                        .add_enabled(n > 0, egui::Button::new("▲").small())
                        .on_hover_text(t!("mm.move_up_hover").as_ref())
                        .clicked()
                    {
                        actions.push(ResultAction::MoveTool {
                            gid,
                            id: *tid,
                            delta: -1,
                        });
                    }
                    if ui
                        .add_enabled(n + 1 < ids.len(), egui::Button::new("▼").small())
                        .on_hover_text(t!("mm.move_down_hover").as_ref())
                        .clicked()
                    {
                        actions.push(ResultAction::MoveTool {
                            gid,
                            id: *tid,
                            delta: 1,
                        });
                    }
                    // 同じ種類の別グループへ移動するメニュー（右向き矢印）。
                    // 移動先が無いときは無効化し、理由をホバーで示す。
                    let kind = computed
                        .by_id(*tid)
                        .map(|t| t.kind)
                        .unwrap_or(ToolKind::Distance);
                    let targets: Vec<(u64, String)> = self
                        .data
                        .groups
                        .iter()
                        .filter(|o| o.id != gid && o.kind() == kind)
                        .map(|o| {
                            let name = if o.name.is_empty() {
                                t!("mm.unnamed").into_owned()
                            } else {
                                o.name.clone()
                            };
                            (o.id, name)
                        })
                        .collect();
                    ui.add_enabled_ui(!targets.is_empty(), |ui| {
                        ui.menu_button("→", |ui| {
                            for (dst, name) in &targets {
                                if ui.button(name).clicked() {
                                    ui.close();
                                    actions.push(ResultAction::MoveToolToGroup {
                                        id: *tid,
                                        dst: *dst,
                                    });
                                }
                            }
                        })
                        .response
                        .on_hover_text(t!("mm.move_to_group_hover").as_ref())
                        .on_disabled_hover_text(t!("mm.move_to_group_none_hover").as_ref());
                    });
                });
            }
        }

        for action in actions {
            match action {
                ResultAction::SelectNewGroup => {
                    self.data.active_group = None;
                    self.apply_change(doc);
                }
                ResultAction::NewGroupAndRename => {
                    // 選択中のツールが角度なら角度グループ、それ以外は測長グループ。
                    let kind = match self.tool {
                        Some(ToolButton::Angle) => ToolKind::Angle,
                        _ => ToolKind::Distance,
                    };
                    self.begin_change();
                    let gid = self.data.create_group(kind);
                    self.apply_change(doc);
                    self.rename = Some(gid);
                    self.rename_text = self
                        .data
                        .groups
                        .iter()
                        .find(|g| g.id == gid)
                        .map(|g| g.name.clone())
                        .unwrap_or_default();
                }
                ResultAction::SelectGroup(gid) => {
                    self.data.active_group = Some(gid);
                    self.apply_change(doc);
                }
                ResultAction::BeginRename(gid) => {
                    self.rename = Some(gid);
                    self.rename_text = self
                        .data
                        .groups
                        .iter()
                        .find(|g| g.id == gid)
                        .map(|g| g.name.clone())
                        .unwrap_or_default();
                }
                ResultAction::Rename(gid, name) => {
                    self.rename = None;
                    if !name.is_empty() {
                        // 空文字列はキャンセル扱い（名前を空にはしない）。
                        self.mutate(doc, |data| {
                            if let Some(g) = data.groups.iter_mut().find(|g| g.id == gid) {
                                g.name = name;
                            }
                        });
                    }
                }
                ResultAction::DeleteTool(id) => {
                    // オフセット線がこのツールを参照していたら一緒に消す。
                    let ids: Vec<u64> = self
                        .data
                        .tools
                        .iter()
                        .filter(
                            |t| matches!(t, MeasureTool::Offset { source, .. } if *source == id),
                        )
                        .map(|t| t.id())
                        .collect();
                    self.mutate(doc, |data| {
                        data.tools
                            .retain(|t| t.id() != id && !ids.contains(&t.id()));
                    });
                }
                ResultAction::DeleteGroup(gid) => {
                    if self.rename == Some(gid) {
                        self.rename = None;
                    }
                    // グループ内のツールと、それらを参照するオフセット線を消す。
                    let ids: Vec<u64> = self
                        .data
                        .tools
                        .iter()
                        .filter(|t| {
                            matches!(
                                t,
                                MeasureTool::Distance { group, .. }
                                    | MeasureTool::Boundary { group, .. }
                                    | MeasureTool::Angle { group, .. }
                                    if *group == gid
                            )
                        })
                        .map(|t| t.id())
                        .collect();
                    self.mutate(doc, |data| {
                        data.tools.retain(|t| {
                            !matches!(t, MeasureTool::Offset { source, .. } if ids.contains(source))
                                && !ids.contains(&t.id())
                        });
                        data.groups.retain(|g| g.id != gid);
                        if data.active_group == Some(gid) {
                            data.active_group = None;
                        }
                    });
                }
                ResultAction::MoveTool { gid, id, delta } => {
                    self.mutate(doc, |data| move_tool_in_group(data, gid, id, delta));
                }
                ResultAction::MoveToolToGroup { id, dst } => {
                    self.mutate(doc, |data| move_tool_to_group(data, id, dst));
                }
                ResultAction::SortGroup { gid, key } => {
                    self.mutate(doc, |data| sort_group(data, &computed, gid, key));
                }
                ResultAction::MoveGroup { gid, delta } => {
                    self.mutate(doc, |data| data.move_group(gid, delta));
                }
                ResultAction::MergeGroup { src, dst } => {
                    if self.rename == Some(src) {
                        self.rename = None;
                    }
                    self.mutate(doc, |data| data.merge_group(src, dst));
                }
                ResultAction::CopyStats => {
                    ui.ctx()
                        .copy_text(stats_csv(&self.data, &computed, scale, digits));
                }
                ResultAction::CopyGroupData(gid) => {
                    ui.ctx()
                        .copy_text(group_data_csv(gid, &self.data, &computed, scale, digits));
                }
            }
        }
    }
}

/// グループ内の表示順でツールを上下に動かす。`data.tools` 内で隣接する
/// 同じグループのツールと位置を入れ替える（番号は表示時に振り直される）。
fn move_tool_in_group(data: &mut MeasureData, gid: u64, id: u64, delta: isize) {
    let Some(i) = data.tools.iter().position(|t| t.id() == id) else {
        return;
    };
    let step = delta.signum();
    let mut j = i as isize + step;
    while j >= 0 && (j as usize) < data.tools.len() {
        if data.tools[j as usize].is_measurement() && data.tools[j as usize].group() == Some(gid) {
            data.tools.swap(i, j as usize);
            return;
        }
        j += step;
    }
}

/// 測定ツールを別のグループの末尾（そのグループの最後の測定の直後）へ移す。
/// 移動先は同じ種類のグループのみ受け付ける（UI 側でも同種だけを候補に
/// 出すが、データ層でも 1 グループ 1 種類の規則を守る）。番号は表示時に
/// 種類ごとに振り直される。
fn move_tool_to_group(data: &mut MeasureData, id: u64, dst: u64) {
    if !data.has_group(dst) {
        return;
    }
    let Some(kind) = data.groups.iter().find(|g| g.id == dst).map(|g| g.kind()) else {
        return;
    };
    let Some(i) = data
        .tools
        .iter()
        .position(|t| t.id() == id && t.is_measurement())
    else {
        return;
    };
    if data.tools[i].display_kind() != kind || data.tools[i].group() == Some(dst) {
        return;
    }
    // 移動先グループの最後の測定の直後へ挿入する。無ければ末尾。
    let insert_at = data
        .tools
        .iter()
        .rposition(|t| t.is_measurement() && t.group() == Some(dst))
        .map(|j| j + 1)
        .unwrap_or(data.tools.len());
    let mut tool = data.tools.remove(i);
    let at = if i < insert_at {
        insert_at - 1
    } else {
        insert_at
    };
    tool.set_group(dst);
    data.tools.insert(at, tool);
}

/// グループ内の測定ツールを代表座標の x / y で昇順に並べ替える。
/// move_tool_in_group と同様、ツール本体（ID はそのまま）を並べ替える。
/// グループ所属ツールをソート済み順に取り出して元のスロットへ書き戻すので、
/// グループ外のツールの並びは変わらない。
fn sort_group(data: &mut MeasureData, computed: &ComputedMeasure, gid: u64, key: SortKey) {
    let mut ids = data.group_tools(gid);
    let pos = |id: u64| computed.by_id(id).and_then(|t| t.anchor_point());
    ids.sort_by(|a, b| {
        let (Some(pa), Some(pb)) = (pos(*a), pos(*b)) else {
            return std::cmp::Ordering::Equal;
        };
        let (va, vb) = match key {
            SortKey::X => (pa.x, pb.x),
            SortKey::Y => (pa.y, pb.y),
        };
        va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let members: Vec<MeasureTool> = ids
        .iter()
        .filter_map(|&id| data.tools.iter().find(|t| t.id() == id).cloned())
        .collect();
    let mut it = members.into_iter();
    for t in &mut data.tools {
        if t.is_measurement()
            && t.group() == Some(gid)
            && let Some(m) = it.next()
        {
            *t = m;
        }
    }
}

/// フィッティング設定 UI の変更検出結果。
#[derive(Default)]
struct FitUiOutcome {
    /// スライダーのドラッグが始まった（この 1 操作の記録を開始する）。
    began_change: bool,
    /// 値が変わった（doc へ反映する）。
    changed: bool,
    /// ラジオのクリック（1 クリック = 1 操作として即記録）。
    committed: bool,
}

/// 符号選択（auto / positive / negative を全部表示して 1 つ選ぶ）。
/// 変更されたら true。
fn sign_select_ui(ui: &mut Ui, sign: &mut FitSign) -> bool {
    let mut changed = false;
    for value in [FitSign::Any, FitSign::Positive, FitSign::Negative] {
        if ui.selectable_label(*sign == value, value.label()).clicked() {
            *sign = value;
            changed = true;
        }
    }
    changed
}

/// フィッティング設定の共通 UI。
fn fit_settings_ui(ui: &mut Ui, settings: &mut FitSettings) -> FitUiOutcome {
    let mut outcome = FitUiOutcome::default();
    // モード選択。符号はモード 2/3 共通（同時に有効になるのは 1 つなので、
    // 有効なツールの符号をそのまま使う）。両方の行のボタンで同じ値を選ぶ。
    for (label, mode) in [
        (t!("mm.fit_off").as_ref(), FitMode::Off),
        (t!("mm.fit_peak").as_ref(), FitMode::Gaussian),
        (t!("mm.fit_step").as_ref(), FitMode::GaussianCdf),
    ] {
        ui.horizontal(|ui| {
            if ui.radio_value(&mut settings.mode, mode, label).changed() {
                outcome.committed = true;
            }
            if mode != FitMode::Off && sign_select_ui(ui, &mut settings.sign) {
                outcome.committed = true;
            }
        });
    }
    let w = ui.add(
        egui::Slider::new(&mut settings.width_px, FIT_WIDTH_MIN..=FIT_WIDTH_MAX)
            .text(t!("mm.region_width").as_ref()),
    );
    if w.drag_started() {
        outcome.began_change = true;
    }
    if w.changed() {
        outcome.changed = true;
    }
    let l = ui.add(
        egui::Slider::new(&mut settings.length_px, FIT_LENGTH_MIN..=FIT_LENGTH_MAX)
            .text(t!("mm.region_height").as_ref()),
    );
    if l.drag_started() {
        outcome.began_change = true;
    }
    if l.changed() {
        outcome.changed = true;
    }
    outcome
}

/// プロファイルとフィット曲線のプロット。フィット中心の位置に点を打ち、
/// フィッティングなしのモードではクリック位置（= 領域の中心）に縦線を引く。
fn draw_profile_plot(ui: &mut Ui, profile: &[f64], fit: Option<GaussFit>, region: &FitRegion) {
    let n = profile.len();
    ui.label(egui::RichText::new(t!("mm.plot_intensity")).small().weak());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(360.0, 100.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, Color32::from_gray(28));
    if n < 2 {
        return;
    }
    let (mut lo, mut hi) = profile
        .iter()
        .cloned()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| {
            (l.min(v), h.max(v))
        });
    if hi - lo < 1e-9 {
        lo -= 1.0;
        hi += 1.0;
    }
    let x = |i: f64| rect.left() + (i / (n - 1) as f64) as f32 * rect.width();
    let y = |v: f64| rect.bottom() - ((v - lo) / (hi - lo)) as f32 * (rect.height() - 4.0) - 2.0;

    // プロファイル（灰）。
    let points: Vec<Pos2> = profile
        .iter()
        .enumerate()
        .map(|(i, &v)| Pos2::new(x(i as f64), y(v)))
        .collect();
    painter.add(egui::Shape::line(
        points,
        Stroke::new(1.5, Color32::from_gray(170)),
    ));

    // フィット曲線（橙）とフィット中心の点。モデル（ガウシアン/CDF）は
    // `GaussFit::value` が切り替える。
    if let Some(f) = fit {
        let points: Vec<Pos2> = (0..n)
            .map(|i| {
                let xi = i as f64;
                Pos2::new(x(xi), y(f.value(xi)))
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            Stroke::new(1.5, COLOR_IN_PROGRESS),
        ));
        painter.circle_filled(Pos2::new(x(f.mu), y(f.value(f.mu))), 2.5, COLOR_IN_PROGRESS);
    }

    // フィッティングなしのモード: クリック位置 = 領域の中心 =
    // プロファイルの中央。そこに縦線を引く。
    if region.mode == FitMode::Off {
        let cx = x((n - 1) as f64 * 0.5);
        painter.line_segment(
            [
                Pos2::new(cx, rect.top() + 2.0),
                Pos2::new(cx, rect.bottom() - 2.0),
            ],
            Stroke::new(1.0, Color32::from_rgb(255, 220, 120)),
        );
    }
}

/// 単位なしの数値文字列（スケールがあれば実寸の値、なければ px）。
fn value_number(px: f64, scale: Option<Scale>, digits: u8) -> String {
    match scale {
        Some(s) => format_length(px * s.per_px(), digits),
        None => format_length(px, digits),
    }
}

/// CSV の 1 フィールド（カンマ・引用符・改行を含む名前は引用符で囲む）。
fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

/// 全グループの統計データを CSV にする。
/// ヘッダー: グループ名, サンプル数, 平均, 標準偏差（単位なし・実寸の値）。
fn stats_csv(
    data: &MeasureData,
    computed: &ComputedMeasure,
    scale: Option<Scale>,
    digits: u8,
) -> String {
    let mut out = t!("mm.csv_stats_header").into_owned();
    out.push('\n');
    for g in &data.groups {
        let values = group_values(computed, g.id);
        if values.is_empty() {
            // 測長結果の無いグループは行を出さない。
            continue;
        }
        let kind = group_kind_of(computed, g.id);
        // 角度はスケール換算せず表示桁数で丸める（単位なし）。ヘッダーは共通。
        let number = |v: f64| match kind {
            ToolKind::Angle => format_length(v, digits),
            _ => value_number(v, scale, digits),
        };
        let n = values.len();
        let mean = values.iter().sum::<f64>() / n as f64;
        let sd = if n < 2 {
            String::new()
        } else {
            let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
            number(var.sqrt())
        };
        out += &format!("{}, {}, {}, {}\n", csv_field(&g.name), n, number(mean), sd,);
    }
    out
}

/// 1 グループの測長結果一覧を CSV にする。ヘッダー: 番号, 値。
/// 番号は結果リストと同じ通し番号。
fn group_data_csv(
    gid: u64,
    data: &MeasureData,
    computed: &ComputedMeasure,
    scale: Option<Scale>,
    digits: u8,
) -> String {
    let mut out = t!("mm.csv_data_header").into_owned();
    out.push('\n');
    for tid in data.group_tools(gid) {
        if let Some(t) = computed.by_id(tid) {
            let value = match t.kind {
                // 角度はスケール換算せず表示桁数で丸める（単位なし）。
                ToolKind::Angle => t.angle_deg.map(|d| format_length(d, digits)),
                _ => t.length_px.map(|len| value_number(len, scale, digits)),
            };
            if let Some(v) = value {
                let n = computed.number(tid).unwrap_or(0);
                out += &format!("{n}, {v}\n");
            }
        }
    }
    out
}

/// グループの測定値（Distance は長さ px、Angle は °）。統計と CSV で共用。
fn group_values(computed: &ComputedMeasure, gid: u64) -> Vec<f64> {
    computed
        .tools
        .iter()
        .filter(|t| t.group == Some(gid))
        .filter_map(|t| match t.kind {
            ToolKind::Distance => t.length_px,
            ToolKind::Angle => t.angle_deg,
            _ => None,
        })
        .collect()
}

/// グループの測定種類（所属ツールの kind から）。空グループは Distance 扱い。
fn group_kind_of(computed: &ComputedMeasure, gid: u64) -> ToolKind {
    computed
        .tools
        .iter()
        .find(|t| t.group == Some(gid))
        .map(|t| t.kind)
        .unwrap_or(ToolKind::Distance)
}

/// グループ統計の表示値。角度は表示桁数 + °、他はスケール換算表示。
fn format_group_value(kind: ToolKind, v: f64, scale: Option<Scale>, digits: u8) -> String {
    match kind {
        ToolKind::Angle => format_angle(v, digits),
        _ => format_measurement(v, scale, digits),
    }
}

/// グループの平均と標準偏差（標本 n−1）をまとめた表示文字列。
fn group_stat(
    computed: &crate::measure::ComputedMeasure,
    gid: u64,
    scale: Option<crate::frame::Scale>,
    digits: u8,
) -> Option<String> {
    let values = group_values(computed, gid);
    if values.is_empty() {
        return None;
    }
    let kind = group_kind_of(computed, gid);
    let n = values.len();
    let mean = values.iter().sum::<f64>() / n as f64;
    let avg = format_group_value(kind, mean, scale, digits);
    if n < 2 {
        return Some(format!("{avg} (n=1)"));
    }
    let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
    let sigma = format_group_value(kind, var.sqrt(), scale, digits);
    Some(t!("mm.stat_format", avg = avg, sigma = sigma, n = n).into_owned())
}

// ------------------------------------------------------ オーバーレイ描画

/// 画像 px → 画面座標。
fn to_screen(info: &ViewInfo, p: Pt2) -> Pos2 {
    let rect = info.image_rect.unwrap_or(Rect::NOTHING);
    rect.min + Vec2::new(p.x as f32, p.y as f32) * info.zoom
}

/// 画面座標 → 画像 px（画像の外なら None）。
fn to_image(info: &ViewInfo, pos: Pos2) -> Option<Pt2> {
    let rect = info.image_rect?;
    let p = (pos - rect.min) / info.zoom;
    Some(Pt2::new(p.x as f64, p.y as f64))
}

/// 確定済みの測長コマンド（または測長モードの編集中データ）を画像に重ねて描く。
/// `style` は色・ラベル背景・番号表示・フィッティング枠表示の設定。
pub fn draw_computed(
    painter: &Painter,
    info: &ViewInfo,
    computed: &ComputedMeasure,
    scale: Option<Scale>,
    digits: u8,
    style: AnnotationStyle,
) {
    if info.image_rect.is_none() {
        return;
    }
    for t in computed.tools.iter() {
        // フィッティング領域の枠（点線）。測長モード中だけ表示する。
        // 色はフィッティング設定で変え、符号固定モードは辺ごとに明暗を
        // 付けて方向を示す。
        if style.show_fit_regions {
            for region in &t.fit_regions {
                let pts: Vec<Pos2> = region
                    .corners()
                    .iter()
                    .map(|&c| to_screen(info, c))
                    .collect();
                let colors = region_edge_colors(region.mode, region.sign);
                for i in 0..4 {
                    painter.add(egui::Shape::dashed_line(
                        &[pts[i], pts[(i + 1) % 4]],
                        Stroke::new(2.5, colors[i]),
                        6.0,
                        5.0,
                    ));
                }
            }
        }
        match t.kind {
            ToolKind::Distance => {
                let a = to_screen(info, t.p1);
                let b = to_screen(info, t.p2);
                draw_line_and_arrows(painter, a, b, style.line_color);
                if let Some(len) = t.length_px {
                    // 番号は結果リストと同じ通し番号（補助線には振らない）。
                    let number = style.show_numbers.then(|| computed.number(t.id)).flatten();
                    let text = match number {
                        Some(n) => format!("#{n} {}", format_measurement(len, scale, digits)),
                        None => format_measurement(len, scale, digits),
                    };
                    let centered = (b.y - a.y).abs() >= VALUE_LABEL_CENTER_MIN_DY_PX;
                    draw_value_label(
                        painter,
                        a,
                        b,
                        text,
                        style.annotation_color,
                        style.background,
                        centered,
                    );
                }
            }
            ToolKind::Angle => {
                // 頂点 p2 を共有する 2 線分。なす角を二等分線方向に表示する。
                let (a, v, b) = match t.p3 {
                    Some(p3) => (
                        to_screen(info, t.p1),
                        to_screen(info, t.p2),
                        to_screen(info, p3),
                    ),
                    None => return,
                };
                painter.line_segment([a, v], Stroke::new(2.0, style.line_color));
                painter.line_segment([v, b], Stroke::new(2.0, style.line_color));
                if let Some(deg) = t.angle_deg {
                    let number = style.show_numbers.then(|| computed.number(t.id)).flatten();
                    let text = match number {
                        Some(n) => format!("#{n} {}", format_angle(deg, digits)),
                        None => format_angle(deg, digits),
                    };
                    draw_angle_label(
                        painter,
                        a,
                        v,
                        b,
                        text,
                        style.annotation_color,
                        style.background,
                    );
                }
            }
            ToolKind::Boundary => {
                // 長さは結果リストに出るので、画像中には描かない。
                let a = to_screen(info, t.p1);
                let b = to_screen(info, t.p2);
                painter.line_segment([a, b], Stroke::new(2.0, style.guide_color));
            }
            ToolKind::Offset => {
                // 元の境界線と同じ長さの線分。元の境界線の中点から矢印で
                // 関係を示し、オフセット距離を画像中に表示する。
                if let Some(src) = t.source.and_then(|s| computed.by_id(s)) {
                    draw_offset_link(
                        painter,
                        info,
                        (src.p1, src.p2),
                        (t.p1, t.p2),
                        style.guide_color,
                    );
                }
                let a = to_screen(info, t.p1);
                let b = to_screen(info, t.p2);
                painter.line_segment([a, b], Stroke::new(2.0, style.guide_color));
                if let Some(d) = t.distance_px {
                    // 補助線は結果リストに出ないので番号は付けない。
                    let sign = if d >= 0.0 { "+" } else { "-" };
                    let text = format!("{sign}{}", format_measurement(d.abs(), scale, digits));
                    draw_value_label(
                        painter,
                        a,
                        b,
                        text,
                        style.guide_color,
                        style.background,
                        false,
                    );
                }
            }
        }
    }
}

/// 線と両端の矢印頭。
fn draw_line_and_arrows(painter: &Painter, a: Pos2, b: Pos2, color: Color32) {
    painter.line_segment([a, b], Stroke::new(2.0, color));
    draw_arrow_head(painter, a, a - b, color);
    draw_arrow_head(painter, b, b - a, color);
}

/// 線の先端から ±25° に開いた 2 本の短線で矢印頭を描く。
fn draw_arrow_head(painter: &Painter, tip: Pos2, dir: Vec2, color: Color32) {
    let len = dir.length();
    if len < 1.0 {
        return;
    }
    let u = dir / len;
    let rotate = |v: Vec2, angle: f32| {
        let (sin, cos) = angle.sin_cos();
        Vec2::new(v.x * cos - v.y * sin, v.x * sin + v.y * cos)
    };
    let stroke = Stroke::new(2.0, color);
    painter.line_segment([tip, tip - rotate(u, 25f32.to_radians()) * 9.0], stroke);
    painter.line_segment([tip, tip - rotate(u, -25f32.to_radians()) * 9.0], stroke);
}

/// オフセット線と元の境界線の関係を示す矢印（元の中点 → オフセット線の中点）。
fn draw_offset_link(
    painter: &Painter,
    info: &ViewInfo,
    src: (Pt2, Pt2),
    off: (Pt2, Pt2),
    color: Color32,
) {
    let sm = (src.0 + src.1) * 0.5;
    let om = (off.0 + off.1) * 0.5;
    let (a, b) = (to_screen(info, sm), to_screen(info, om));
    // 距離 0 で線が重なっているときは描かない。
    if (a - b).length() < 2.0 {
        return;
    }
    painter.line_segment([a, b], Stroke::new(1.0, color));
    draw_arrow_head(painter, b, a - b, color);
}

/// 線の中点から少し浮かせて測定値を描く。`centered` のときは中点に
/// ラベルの中心を重ねる（急な二点間測長用）。
fn draw_value_label(
    painter: &Painter,
    a: Pos2,
    b: Pos2,
    text: String,
    color: Color32,
    background: Option<Color32>,
    centered: bool,
) {
    let mid = a.to_vec2() + (b - a) * 0.5;
    let anchor = if centered {
        mid
    } else {
        let d = b - a;
        let n = if d.length() > 1.0 {
            d.rot90() / d.length()
        } else {
            Vec2::Y
        };
        mid + n * VALUE_LABEL_OFFSET_PX
    };
    draw_label(
        painter,
        egui::pos2(anchor.x, anchor.y),
        text,
        color,
        background,
        centered,
    );
}

/// 角度のラベル。頂点から二等分線方向へ少し浮かせて描く。
fn draw_angle_label(
    painter: &Painter,
    a: Pos2,
    v: Pos2,
    b: Pos2,
    text: String,
    color: Color32,
    background: Option<Color32>,
) {
    let (u1, u2) = (a - v, b - v);
    let bisect = {
        let d = u1 / u1.length() + u2 / u2.length();
        // 180° で二等分方向が打ち消し合うときは上方向にする。
        if d.length() > 1e-6 {
            d / d.length()
        } else {
            -Vec2::Y
        }
    };
    draw_label(
        painter,
        v + bisect * ANGLE_LABEL_OFFSET_PX,
        text,
        color,
        background,
        false,
    );
}

/// ラベル。`centered` なら中点に中心を合わせ、そうでなければ下端中央を
/// `anchor` に合わせる。背景色が指定されていれば文字の後ろに敷く。
fn draw_label(
    painter: &Painter,
    anchor: Pos2,
    text: String,
    color: Color32,
    background: Option<Color32>,
    centered: bool,
) {
    let galley = painter.layout_no_wrap(text, FontId::proportional(LABEL_FONT_PX), color);
    let align = if centered {
        Align2::CENTER_CENTER
    } else {
        Align2::CENTER_BOTTOM
    };
    let text_rect = align.anchor_size(anchor, galley.size());
    if let Some(background) = background {
        // 行高全体ではなく、実際に描かれるグリフの範囲に合わせる。
        // 数字には descent が無いため、行高基準だと下側が余る。
        let ink = galley.mesh_bounds.translate(text_rect.min.to_vec2());
        let rect = if ink.is_positive() { ink } else { text_rect };
        painter.rect_filled(
            rect.expand(LABEL_BG_PAD_PX),
            LABEL_BG_RADIUS_PX,
            background,
        );
    }
    painter.galley(text_rect.min, galley, color);
}

/// 凸四角形（領域枠）の中に点があるか。
fn point_in_quad(p: Pt2, q: [Pt2; 4]) -> bool {
    let mut pos = 0;
    let mut neg = 0;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if cross > 0.0 {
            pos += 1;
        } else if cross < 0.0 {
            neg += 1;
        }
    }
    pos == 4 || neg == 4
}

/// 動かす端点の反対側の端点（4 方向固定の基準点）。
/// 角度には基準点が無い（4 方向固定を使わない）ので常に None。
fn other_endpoint(data: &MeasureData, id: u64, which: EndpointWhich) -> Option<Pt2> {
    for t in &data.tools {
        match (t, which) {
            (MeasureTool::Distance { id: i, p1, p2, .. }, EndpointWhich::P1) if *i == id => {
                return Some(*p2);
            }
            (MeasureTool::Distance { id: i, p1, p2, .. }, EndpointWhich::P2) if *i == id => {
                return Some(*p1);
            }
            (MeasureTool::Boundary { id: i, p1, p2, .. }, EndpointWhich::P1) if *i == id => {
                return Some(*p2);
            }
            (MeasureTool::Boundary { id: i, p1, p2, .. }, EndpointWhich::P2) if *i == id => {
                return Some(*p1);
            }
            _ => {}
        }
    }
    None
}

/// ツールの端点を書き換える（ドラッグ移動用）。
fn set_endpoint(data: &mut MeasureData, id: u64, which: EndpointWhich, p: Pt2) {
    for t in &mut data.tools {
        match (t, which) {
            (MeasureTool::Distance { id: i, p1, .. }, EndpointWhich::P1) if *i == id => {
                *p1 = p;
            }
            (MeasureTool::Distance { id: i, p2, .. }, EndpointWhich::P2) if *i == id => {
                *p2 = p;
            }
            (MeasureTool::Boundary { id: i, p1, .. }, EndpointWhich::P1) if *i == id => {
                *p1 = p;
            }
            (MeasureTool::Boundary { id: i, p2, .. }, EndpointWhich::P2) if *i == id => {
                *p2 = p;
            }
            (MeasureTool::Angle { id: i, p1, .. }, EndpointWhich::P1) if *i == id => {
                *p1 = p;
            }
            (MeasureTool::Angle { id: i, p2, .. }, EndpointWhich::P2) if *i == id => {
                *p2 = p;
            }
            (MeasureTool::Angle { id: i, p3, .. }, EndpointWhich::P3) if *i == id => {
                *p3 = p;
            }
            _ => {}
        }
    }
}

/// リサイズ前の矩形から新しい矩形への線形写像（反対側の辺が基準になる）。
/// 元の矩形の幅が 0 の軸は平行移動だけにする。
fn resize_map(omin: Pt2, omax: Pt2, nmin: Pt2, nmax: Pt2, p: Pt2) -> Pt2 {
    let sx = if (omax.x - omin.x).abs() > 1e-9 {
        (nmax.x - nmin.x) / (omax.x - omin.x)
    } else {
        1.0
    };
    let sy = if (omax.y - omin.y).abs() > 1e-9 {
        (nmax.y - nmin.y) / (omax.y - omin.y)
    } else {
        1.0
    };
    Pt2::new(nmin.x + (p.x - omin.x) * sx, nmin.y + (p.y - omin.y) * sy)
}

/// 線分（a→b）までの距離。
fn distance_to_segment(pos: Pt2, a: Pt2, b: Pt2) -> f64 {
    let ab = b - a;
    let len2 = ab.x * ab.x + ab.y * ab.y;
    let t = if len2 > 0.0 {
        (((pos - a).x * ab.x + (pos - a).y * ab.y) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pos - (a + ab * t)).length()
}

impl MeasureMode {
    /// 測長モード中の編集セッションを描画する（確定済みツール + 作成中ツール）。
    pub fn draw_session(
        &mut self,
        painter: &Painter,
        info: &ViewInfo,
        doc: &Document,
        digits: u8,
        style: AnnotationStyle,
    ) {
        let Some(frame) = doc.input_to(self.index) else {
            return;
        };
        let (img, scale) = (frame.image.clone(), frame.scale);
        // ドラッグ中: 選択ツールだけドラッグ位置（生の p1/p2）で描き、
        // 他のツールはドラッグ開始時のフィッティング済み位置で描く。
        // 全ツールを生の位置で描くと、通常のフィッティング後の線と
        // 重なって二重に見えるため（選択ツールだけはそれが許容される）。
        let computed = if let Some(fitted) = &self.drag_fitted {
            let raw = self.data.compute_without_fit(&img, scale);
            let mut tools = fitted.tools.clone();
            // 選択ツール（範囲選択なら選択中の測長すべて）と、それを参照する
            // オフセット線は生の位置（ドラッグ追従）。
            let raw_ids: Vec<u64> = if let Some(sel) = self.selected {
                vec![sel]
            } else if matches!(
                self.range_state,
                Some(RangeState::Moving { .. } | RangeState::Resizing { .. })
            ) {
                self.range_selection
                    .as_ref()
                    .map_or(Vec::new(), |s| s.ids.clone())
            } else {
                Vec::new()
            };
            for r in &raw.tools {
                if (raw_ids.contains(&r.id) || raw_ids.iter().any(|&id| r.source == Some(id)))
                    && let Some(t) = tools.iter_mut().find(|t| t.id == r.id)
                {
                    *t = r.clone();
                }
            }
            Arc::new(ComputedMeasure {
                tools,
                // 番号はドラッグ開始時の計算結果のまま（ID は変わらない）。
                numbers: fitted.numbers.clone(),
            })
        } else {
            self.computed(&img, scale)
        };
        draw_computed(painter, info, &computed, scale, digits, style);

        // 選択中のツールを橙の太線でハイライトする。
        if let Some(sel) = self.selected
            && let Some(t) = computed.by_id(sel)
        {
            painter.line_segment(
                [to_screen(info, t.p1), to_screen(info, t.p2)],
                Stroke::new(3.0, COLOR_IN_PROGRESS),
            );
            // 角度は頂点から 3 点目への線分もハイライトする。
            if let Some(p3) = t.p3 {
                painter.line_segment(
                    [to_screen(info, t.p2), to_screen(info, p3)],
                    Stroke::new(3.0, COLOR_IN_PROGRESS),
                );
            }
        }

        // 範囲選択: 選択中の測長のハイライトと選択枠。
        self.draw_range_overlay(painter, info, &computed);

        // ホバー時の視覚フィードバック（スナップ・選択可能・ドラッグ中）。
        self.hover_feedback(painter, info, &computed);

        let Some(prog) = &self.in_progress else {
            return;
        };
        let cursor = painter
            .ctx()
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| to_image(info, p));
        // Shift で 4 方向設定を一時的に反転（作成中のプレビューにも反映）。
        let shift = painter.ctx().input(|i| i.modifiers.shift);
        match *prog {
            InProgress::Distance { p1, p1_line } => {
                let Some(cursor) = cursor else { return };
                let lines = self.snap_lines(&img, scale);
                let (p1, p2, snapped) =
                    self.resolve_distance(p1, p1_line, cursor, &lines, info.zoom);
                let p2 = self.resolve_angle(p1, p2, snapped, shift);
                let a = to_screen(info, p1);
                let b = to_screen(info, p2);
                draw_line_and_arrows(painter, a, b, COLOR_IN_PROGRESS);
                // 端点 1 が補助線にスナップ中なら紫のドットで示す
                // （端点 2 側のドットは hover_feedback が描く）。
                if p1_line.is_some() {
                    painter.circle_filled(a, 3.5, COLOR_GUIDE);
                }
            }
            InProgress::Boundary { p1 } => {
                let Some(cursor) = cursor else { return };
                let p2 = self.resolve_angle(p1, cursor, false, shift);
                painter.line_segment(
                    [to_screen(info, p1), to_screen(info, p2)],
                    Stroke::new(2.0, COLOR_IN_PROGRESS),
                );
            }
            InProgress::Angle { p1 } => {
                let Some(cursor) = cursor else { return };
                let p2 = self.resolve_angle(p1, cursor, false, shift);
                painter.circle_filled(to_screen(info, p1), 3.0, COLOR_IN_PROGRESS);
                painter.line_segment(
                    [to_screen(info, p1), to_screen(info, p2)],
                    Stroke::new(2.0, COLOR_IN_PROGRESS),
                );
            }
            InProgress::AngleSecond { p1, p2 } => {
                let Some(cursor) = cursor else { return };
                let p3 = self.resolve_angle(p2, cursor, false, shift);
                painter.circle_filled(to_screen(info, p2), 3.0, COLOR_IN_PROGRESS);
                painter.line_segment(
                    [to_screen(info, p1), to_screen(info, p2)],
                    Stroke::new(2.0, COLOR_IN_PROGRESS),
                );
                painter.line_segment(
                    [to_screen(info, p2), to_screen(info, p3)],
                    Stroke::new(2.0, COLOR_IN_PROGRESS),
                );
                // 頂点横に現在のなす角をライブ表示する。
                if let Some(deg) = angle_deg_between(p1, p2, p3) {
                    painter.text(
                        to_screen(info, p2) + Vec2::new(10.0, -8.0),
                        Align2::LEFT_BOTTOM,
                        format_angle(deg, digits),
                        FontId::proportional(14.0),
                        COLOR_IN_PROGRESS,
                    );
                }
            }
            InProgress::OffsetPick { source, distance } => {
                if let Some(t) = computed.by_id(source) {
                    let n = (t.p2 - t.p1).normalize().perp();
                    let (pa, pb) = (t.p1 + n * distance, t.p2 + n * distance);
                    // プレビューにも元境界線との関係を示す矢印を出す。
                    draw_offset_link(painter, info, (t.p1, t.p2), (pa, pb), style.guide_color);
                    painter.line_segment(
                        [to_screen(info, pa), to_screen(info, pb)],
                        Stroke::new(2.0, COLOR_IN_PROGRESS),
                    );
                }
            }
            InProgress::Array {
                ref srcs,
                start,
                current,
                count,
            } => {
                // ドラッグ距離を複製数で分割した位置にコピーをプレビュー表示する。
                let delta = current - start;
                let color = COLOR_IN_PROGRESS.gamma_multiply(0.6);
                for k in 1..=count {
                    let off = delta * (k as f64 / count as f64);
                    for id in srcs {
                        let Some(t) = computed.by_id(*id) else {
                            continue;
                        };
                        let a = to_screen(info, t.p1 + off);
                        let b = to_screen(info, t.p2 + off);
                        match t.kind {
                            ToolKind::Distance => {
                                draw_line_and_arrows(painter, a, b, color);
                            }
                            ToolKind::Angle => {
                                painter.line_segment([a, b], Stroke::new(1.5, color));
                                if let Some(p3) = t.p3 {
                                    painter.line_segment(
                                        [b, to_screen(info, p3 + off)],
                                        Stroke::new(1.5, color),
                                    );
                                }
                            }
                            _ => {
                                painter.line_segment([a, b], Stroke::new(1.5, color));
                            }
                        }
                    }
                }
                if let Some(c) = cursor {
                    painter.text(
                        to_screen(info, c) + Vec2::new(10.0, -8.0),
                        Align2::LEFT_BOTTOM,
                        format!("×{count}"),
                        FontId::proportional(14.0),
                        COLOR_IN_PROGRESS,
                    );
                }
            }
            InProgress::ArrayRect { start, current } => {
                // 範囲ドラッグ中: 範囲内の測長を橙でハイライトし、選択枠を
                // 破線で描く（Select ツールの範囲選択と同じ見た目）。
                let ids = self.distance_ids_in(start, current);
                for id in &ids {
                    if let Some(t) = computed.by_id(*id) {
                        let stroke = Stroke::new(4.0, COLOR_IN_PROGRESS.gamma_multiply(0.65));
                        painter.line_segment(
                            [to_screen(info, t.p1), to_screen(info, t.p2)],
                            stroke,
                        );
                        if let Some(p3) = t.p3 {
                            painter.line_segment([to_screen(info, t.p2), to_screen(info, p3)], stroke);
                        }
                    }
                }
                let rect = Rect::from_two_pos(to_screen(info, start), to_screen(info, current));
                let stroke = Stroke::new(1.5, COLOR_RANGE_FRAME);
                for (a, b) in [
                    (rect.left_top(), rect.right_top()),
                    (rect.right_top(), rect.right_bottom()),
                    (rect.right_bottom(), rect.left_bottom()),
                    (rect.left_bottom(), rect.left_top()),
                ] {
                    painter.add(egui::Shape::dashed_line(&[a, b], stroke, 6.0, 4.0));
                }
            }
            InProgress::DeleteRect { start, current } => {
                // 削除対象の矩形（赤枠）。
                let rect = Rect::from_two_pos(to_screen(info, start), to_screen(info, current));
                painter.rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.5, COLOR_DISTANCE),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }

    /// 範囲選択: 選択中（または作成中）の測長を橙の太線でハイライトし、
    /// 選択枠と四隅のハンドルを描く。
    fn draw_range_overlay(&self, painter: &Painter, info: &ViewInfo, computed: &ComputedMeasure) {
        let (ids, rect): (Vec<u64>, Option<(Pt2, Pt2)>) = match &self.range_state {
            Some(RangeState::Drawing { start, current }) => (
                self.distance_ids_in(*start, *current),
                Some((*start, *current)),
            ),
            _ => (
                self.range_selection
                    .as_ref()
                    .map_or(Vec::new(), |s| s.ids.clone()),
                self.range_selection.as_ref().map(|s| (s.min, s.max)),
            ),
        };
        for id in &ids {
            if let Some(t) = computed.by_id(*id) {
                let stroke = Stroke::new(4.0, COLOR_IN_PROGRESS.gamma_multiply(0.65));
                painter.line_segment(
                    [to_screen(info, t.p1), to_screen(info, t.p2)],
                    stroke,
                );
                // 角度は頂点を共有する 2 線分ともハイライトする。
                if let Some(p3) = t.p3 {
                    painter.line_segment([to_screen(info, t.p2), to_screen(info, p3)], stroke);
                }
            }
        }
        if let Some((min, max)) = rect {
            // 水色の破線で枠を描く（四辺それぞれに dashed_line を使う）。
            let rect = Rect::from_two_pos(to_screen(info, min), to_screen(info, max));
            let stroke = Stroke::new(1.5, COLOR_RANGE_FRAME);
            let pts = [
                (rect.left_top(), rect.right_top()),
                (rect.right_top(), rect.right_bottom()),
                (rect.right_bottom(), rect.left_bottom()),
                (rect.left_bottom(), rect.left_top()),
            ];
            for (a, b) in pts {
                painter.add(egui::Shape::dashed_line(&[a, b], stroke, 6.0, 4.0));
            }
            // リサイズできることを示す四隅のハンドル。
            for corner in [
                rect.left_top(),
                rect.right_top(),
                rect.left_bottom(),
                rect.right_bottom(),
            ] {
                painter.rect_filled(
                    Rect::from_center_size(corner, Vec2::splat(5.0)),
                    0.0,
                    COLOR_IN_PROGRESS,
                );
            }
        }

        // Ctrl+クリック複製のプレビュー。offset を複製数で分割した位置へ
        // コピーを描く（角度は 2 線分とも）。
        if let Some(RangeState::Duplicating {
            start,
            current,
            count,
            orig,
        }) = &self.range_state
        {
            let off = *current - *start;
            let color = COLOR_IN_PROGRESS.gamma_multiply(0.7);
            for k in 1..=*count {
                let o = off * (k as f64 / *count as f64);
                for (_, p1, p2, p3) in orig {
                    painter.line_segment(
                        [to_screen(info, *p1 + o), to_screen(info, *p2 + o)],
                        Stroke::new(3.0, color),
                    );
                    if let Some(p3) = p3 {
                        painter.line_segment(
                            [to_screen(info, *p2 + o), to_screen(info, *p3 + o)],
                            Stroke::new(3.0, color),
                        );
                    }
                }
            }
            // 複製数の表示（Array と同じくカーソル付近）。
            if let Some(c) = painter
                .ctx()
                .input(|i| i.pointer.hover_pos())
                .and_then(|p| to_image(info, p))
            {
                painter.text(
                    to_screen(info, c) + Vec2::new(10.0, -8.0),
                    Align2::LEFT_BOTTOM,
                    format!("×{count}"),
                    FontId::proportional(14.0),
                    COLOR_IN_PROGRESS,
                );
            }
        }
    }

    /// 枠内の測長の ID。枠は作成中の生の矩形でも、確定済みの min/max でも
    /// よい。二点間測長は p1/p2 の中点、角度は 2 点目（頂点）が枠内かで
    /// 判定する。
    fn distance_ids_in(&self, a: Pt2, b: Pt2) -> Vec<u64> {
        let (min_x, max_x) = (a.x.min(b.x), a.x.max(b.x));
        let (min_y, max_y) = (a.y.min(b.y), a.y.max(b.y));
        self.data
            .tools
            .iter()
            .filter_map(|t| match t {
                MeasureTool::Distance { id, p1, p2, .. } => {
                    let c = (*p1 + *p2) * 0.5;
                    (c.x >= min_x && c.x <= max_x && c.y >= min_y && c.y <= max_y).then_some(*id)
                }
                MeasureTool::Angle { id, p2, .. } => {
                    (p2.x >= min_x && p2.x <= max_x && p2.y >= min_y && p2.y <= max_y)
                        .then_some(*id)
                }
                _ => None,
            })
            .collect()
    }

    /// 選択中測長のドラッグ開始時の端点スナップショット（角度は 3 点目も持つ）。
    fn range_orig(&self) -> Vec<(u64, Pt2, Pt2, Option<Pt2>)> {
        let Some(sel) = &self.range_selection else {
            return Vec::new();
        };
        self.data
            .tools
            .iter()
            .filter_map(|t| match t {
                MeasureTool::Distance { id, p1, p2, .. } if sel.ids.contains(id) => {
                    Some((*id, *p1, *p2, None))
                }
                MeasureTool::Angle { id, p1, p2, p3, .. } if sel.ids.contains(id) => {
                    Some((*id, *p1, *p2, Some(*p3)))
                }
                _ => None,
            })
            .collect()
    }

    /// 枠への当たり判定。辺（±t）→ 変形、内側 → 移動、それ以外 → なし。
    fn range_hit(sel: &RangeSelection, pos: Pt2, t: f64) -> RangeHit {
        let min_x =
            (pos.x - sel.min.x).abs() <= t && pos.y >= sel.min.y - t && pos.y <= sel.max.y + t;
        let max_x =
            (pos.x - sel.max.x).abs() <= t && pos.y >= sel.min.y - t && pos.y <= sel.max.y + t;
        let min_y =
            (pos.y - sel.min.y).abs() <= t && pos.x >= sel.min.x - t && pos.x <= sel.max.x + t;
        let max_y =
            (pos.y - sel.max.y).abs() <= t && pos.x >= sel.min.x - t && pos.x <= sel.max.x + t;
        if min_x || max_x || min_y || max_y {
            RangeHit::Resize {
                min_x,
                max_x,
                min_y,
                max_y,
            }
        } else if pos.x > sel.min.x && pos.x < sel.max.x && pos.y > sel.min.y && pos.y < sel.max.y {
            RangeHit::Move
        } else {
            RangeHit::None
        }
    }

    /// ホバー時の視覚フィードバック。スナップが効く位置ではカーソル位置に
    /// 紫のリングとスナップ先のドットを描き、選択可能なツールでは
    /// ハイライトとカーソルアイコンの変更を行う。
    fn hover_feedback(&self, painter: &Painter, info: &ViewInfo, computed: &ComputedMeasure) {
        let Some(pos) = painter
            .ctx()
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| to_image(info, p))
        else {
            return;
        };
        let zoom = info.zoom;
        let set_cursor = |icon| painter.ctx().output_mut(|o| o.cursor_icon = icon);

        // ---- スナップ（設定 on・二点間測長の作成中と二点間測長の端点
        //      ドラッグ中のみ）----
        let snapping = self.data.prefs.snap
            && (self.tool == Some(ToolButton::Distance)
                || matches!(
                    self.drag,
                    Some(Drag::Endpoint { id, .. })
                        if matches!(self.data.tool_by_id(id), Some(MeasureTool::Distance { .. }))
                ));
        if snapping {
            // スナップ対象は境界線・オフセット線（線分ハイライト用に端点も持つ）。
            let lines: Vec<(SnapLine, Pt2, Pt2)> = computed
                .tools
                .iter()
                .filter(|t| matches!(t.kind, ToolKind::Boundary | ToolKind::Offset))
                .map(|t| (SnapLine::from_points(t.p1, t.p2), t.p1, t.p2))
                .collect();
            let threshold = SNAP_PX as f64 / zoom as f64;
            let nearest = lines
                .iter()
                .filter(|(l, _, _)| l.distance_to(pos) <= threshold)
                .min_by(|(a, _, _), (b, _, _)| {
                    a.distance_to(pos)
                        .partial_cmp(&b.distance_to(pos))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            if let Some((line, a, b)) = nearest {
                // カーソル位置の紫リング + 対象直線のハイライト。
                painter.circle_stroke(to_screen(info, pos), 9.0, Stroke::new(2.0, COLOR_GUIDE));
                painter.line_segment(
                    [to_screen(info, *a), to_screen(info, *b)],
                    Stroke::new(5.0, COLOR_GUIDE.gamma_multiply(0.3)),
                );
                // スナップ先のドットはクリック時と同じ計算で実際の着地点を示す。
                match self.in_progress {
                    // 端点 2 を置く前・端点ドラッグ中: カーソルの射影が着地点。
                    None => {
                        painter.circle_filled(to_screen(info, line.project(pos)), 3.5, COLOR_GUIDE);
                    }
                    // 端点 2 を置く: snap_distance と同じ計算（垂線の足のケースを含む）。
                    Some(InProgress::Distance { p1, p1_line }) => {
                        let raw: Vec<SnapLine> = lines.iter().map(|(l, _, _)| *l).collect();
                        let (pa, pb) = snap_distance(p1, p1_line.as_ref(), pos, &raw, threshold);
                        if p1_line.is_some() {
                            painter.circle_filled(to_screen(info, pa), 3.5, COLOR_GUIDE);
                        }
                        painter.circle_filled(to_screen(info, pb), 3.5, COLOR_GUIDE);
                    }
                    _ => {
                        painter.circle_filled(to_screen(info, line.project(pos)), 3.5, COLOR_GUIDE);
                    }
                }
            }
        }

        // ---- ドラッグ中のカーソルと端点リング ----
        match self.drag {
            Some(Drag::Endpoint { id, which }) => {
                if let Some(t) = computed.by_id(id) {
                    let p = match which {
                        EndpointWhich::P1 => t.p1,
                        EndpointWhich::P2 => t.p2,
                        EndpointWhich::P3 => t.p3.unwrap_or(t.p2),
                    };
                    painter.circle_stroke(
                        to_screen(info, p),
                        7.0,
                        Stroke::new(2.0, COLOR_IN_PROGRESS),
                    );
                }
                set_cursor(CursorIcon::Grabbing);
                return;
            }
            Some(Drag::Whole { id, .. }) => {
                if let Some(t) = computed.by_id(id) {
                    for p in [t.p1, t.p2] {
                        painter.circle_stroke(
                            to_screen(info, p),
                            7.0,
                            Stroke::new(2.0, COLOR_IN_PROGRESS),
                        );
                    }
                }
                set_cursor(CursorIcon::Move);
                return;
            }
            None => {}
        }

        // ---- 範囲選択の枠: 内側で移動、辺・角でリサイズのカーソル ----
        if self.tool == Some(ToolButton::Select)
            && self.range_state.is_none()
            && let Some(sel) = &self.range_selection
        {
            let t = RANGE_EDGE_PX as f64 / zoom as f64;
            match Self::range_hit(sel, pos, t) {
                RangeHit::Move => {
                    set_cursor(CursorIcon::Move);
                    return;
                }
                RangeHit::Resize {
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                } => {
                    let corner = (min_x || max_x) && (min_y || max_y);
                    if corner && ((min_x && min_y) || (max_x && max_y)) {
                        set_cursor(CursorIcon::ResizeNwSe);
                    } else if corner {
                        set_cursor(CursorIcon::ResizeNeSw);
                    } else if min_x || max_x {
                        set_cursor(CursorIcon::ResizeHorizontal);
                    } else {
                        set_cursor(CursorIcon::ResizeVertical);
                    }
                    return;
                }
                RangeHit::None => {}
            }
        }

        // Array は複製対象（1 つまたは範囲選択）が決まっているときは、対象を
        // すべてホバーで示す（クリックで確定・ドラッグで方向と距離の指定が
        // できる状態）。範囲ドラッグ中と対象未選択のときは通常のホバー。
        if self.tool == Some(ToolButton::Array)
            && let Some(InProgress::Array { srcs, .. }) = &self.in_progress
        {
            for id in srcs {
                if let Some(t) = computed.by_id(*id) {
                    painter.line_segment(
                        [to_screen(info, t.p1), to_screen(info, t.p2)],
                        Stroke::new(4.0, COLOR_IN_PROGRESS.gamma_multiply(0.45)),
                    );
                }
            }
            set_cursor(CursorIcon::Grab);
            return;
        }

        // ---- ホバーで選択可能な対象（選択モード・オフセット線の元選択・
        //      Array の元選択）----
        let picking = match self.tool {
            None => true,
            Some(ToolButton::Offset | ToolButton::Delete | ToolButton::Array) => {
                self.in_progress.is_none()
            }
            Some(
                ToolButton::Distance
                | ToolButton::Boundary
                | ToolButton::Angle
                | ToolButton::Select,
            ) => false,
        };
        if !picking {
            return;
        }
        let pred = |t: &ComputedTool| match self.tool {
            Some(ToolButton::Offset) => t.kind == ToolKind::Boundary,
            Some(ToolButton::Delete) => matches!(
                t.kind,
                ToolKind::Distance | ToolKind::Boundary | ToolKind::Offset | ToolKind::Angle
            ),
            _ => matches!(
                t.kind,
                ToolKind::Distance | ToolKind::Boundary | ToolKind::Angle
            ),
        };
        let threshold = PICK_PX as f64 / zoom as f64;
        // 端点優先（クリック時の判定と同じ順序）。
        let mut best: Option<Pt2> = None;
        for t in computed.tools.iter().filter(|t| pred(t)) {
            let mut pts = vec![t.p1, t.p2];
            if let Some(p3) = t.p3 {
                pts.push(p3);
            }
            for p in pts {
                let d = (pos - p).length();
                if d <= threshold && best.is_none_or(|bp| d < (pos - bp).length()) {
                    best = Some(p);
                }
            }
        }
        if let Some(p) = best {
            painter.circle_stroke(to_screen(info, p), 7.0, Stroke::new(2.0, COLOR_IN_PROGRESS));
            set_cursor(CursorIcon::PointingHand);
            return;
        }
        if let Some(t) = nearest_tool(computed, pos, threshold, pred) {
            painter.line_segment(
                [to_screen(info, t.p1), to_screen(info, t.p2)],
                Stroke::new(4.0, COLOR_IN_PROGRESS.gamma_multiply(0.45)),
            );
            set_cursor(CursorIcon::Grab);
        }
    }

    /// 測長モード中の画像上の入力処理（パン・ズーム・ツール操作・選択移動）。
    /// 戻り値はステータスバー用のホバー情報。
    pub fn handle_overlay_input(
        &mut self,
        ui: &mut Ui,
        info: &ViewInfo,
        doc: &mut Document,
    ) -> ViewInfo {
        let mut hover = ViewInfo {
            vp: info.vp,
            image_rect: info.image_rect,
            zoom: info.zoom,
            ..Default::default()
        };
        // 左ドラッグは常にこちらで処理する（選択モードでは直接ドラッグで
        // 移動）。パンは右ドラッグ。view 側の入力処理は測長モード中は
        // 無効にしている（app 側で interactive = false）。
        let resp = ui.interact(
            info.vp,
            egui::Id::new("measure_overlay"),
            Sense::click_and_drag(),
        );

        // パン（右ドラッグのみ。左ドラッグはツール操作に使う）。
        if resp.dragged_by(egui::PointerButton::Secondary) {
            doc.view.pan_by(resp.drag_delta());
        }

        // Array・範囲複製中はホイールを複製数の調整だけに使い、ズームは
        // 止める。smooth_scroll_delta は 1 ノッチが複数フレームに分散する
        // ため、累積して 20.0 たまるごとに 1 ずつ増減させる（速すぎないように）。
        const SCROLL_STEP: f32 = 20.0;
        let array_duplicate_active = matches!(self.in_progress, Some(InProgress::Array { .. }));
        let range_duplicate_active =
            matches!(self.range_state, Some(RangeState::Duplicating { .. }));
        if array_duplicate_active {
            if let Some(InProgress::Array { count, .. }) = &mut self.in_progress {
                let scroll = resp.ctx.input(|i| i.smooth_scroll_delta.y);
                self.scroll_accum += scroll;
                while self.scroll_accum >= SCROLL_STEP {
                    *count = (*count + 1).min(20);
                    self.scroll_accum -= SCROLL_STEP;
                }
                while self.scroll_accum <= -SCROLL_STEP {
                    *count = (*count).saturating_sub(1).max(1);
                    self.scroll_accum += SCROLL_STEP;
                }
            }
        } else if range_duplicate_active {
            if let Some(RangeState::Duplicating { count, .. }) = &mut self.range_state {
                let scroll = resp.ctx.input(|i| i.smooth_scroll_delta.y);
                self.scroll_accum += scroll;
                while self.scroll_accum >= SCROLL_STEP {
                    *count = (*count + 1).min(20);
                    self.scroll_accum -= SCROLL_STEP;
                }
                while self.scroll_accum <= -SCROLL_STEP {
                    *count = (*count).saturating_sub(1).max(1);
                    self.scroll_accum += SCROLL_STEP;
                }
            }
        } else if resp.hovered() {
            let (scroll_y, pinch) = resp
                .ctx
                .input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let mut factor = pinch;
            if scroll_y != 0.0 {
                factor *= (scroll_y * 0.0022).exp();
            }
            if factor != 1.0 {
                let anchor = resp.hover_pos().map_or(info.vp.center(), |p| p).to_vec2()
                    - info.vp.min.to_vec2();
                doc.view.zoom_about(anchor, factor);
            }
        }

        // ステータスバー用のホバー画素値。
        let img = doc.input_to(self.index).map(|f| f.image.clone());
        if let (Some(img), Some(pos)) = (&img, resp.hover_pos())
            && let Some(rel) = to_image(info, pos)
            && rel.x >= 0.0
            && rel.y >= 0.0
            && (rel.x as u32) < img.width
            && (rel.y as u32) < img.height
        {
            hover.hover_px = Some((rel.x as u32, rel.y as u32));
            hover.hover_value = Some(img.at(rel.x as u32, rel.y as u32));
        }

        let cursor = resp.hover_pos().and_then(|p| to_image(info, p));

        // 選択モード: 押したまま動かすだけでドラッグ移動を始める
        // （事前のクリックで選択は不要）。
        if self.tool.is_none()
            && self.in_progress.is_none()
            && resp.drag_started()
            && let (Some(img), Some(cursor)) = (&img, cursor)
        {
            let scale = doc.input_to(self.index).and_then(|f| f.scale);
            let computed = self.computed(img, scale);
            let threshold = PICK_PX as f64 / info.zoom as f64;
            self.select_at(&computed, cursor, threshold);
        }
        // 選択ツールのドラッグ移動（端点 or 全体）。
        if let Some(drag) = self.drag
            && let Some(cursor) = cursor
        {
            if resp.drag_started() {
                self.begin_change();
            }
            if resp.dragged() || resp.drag_started() {
                self.apply_drag(doc, &drag, cursor, &img, info.zoom);
            }
            if resp.drag_stopped() {
                self.drag = None;
                self.drag_fitted = None;
                self.selected = None;
            }
        }

        // 範囲選択ツール: 枠の作成・一括移動・リサイズ。
        if self.tool == Some(ToolButton::Select) {
            // 当たり判定は「押した位置」で行う（drag_started の時点では
            // ポインタがドラッグしきい値ぶん動いており、角のハンドルから
            // 外れて新規作成と誤判定されるため）。
            let press = resp.interact_pointer_pos().and_then(|p| to_image(info, p));
            self.handle_range_input(doc, &resp, cursor, press, &img, info.zoom);
        }

        // 削除ツール: ドラッグで矩形内を一括削除（クリック削除は on_click 側）。
        if self.tool == Some(ToolButton::Delete) {
            let press = resp.interact_pointer_pos().and_then(|p| to_image(info, p));
            self.handle_delete_input(doc, &resp, cursor, press, &img);
        }

        // Array ツール: ドラッグで範囲内の測長を複製対象にする（削除ツールの
        // 矩形ドラッグと同じ仕組み）。複製の確定はクリック（on_click 側）。
        if self.tool == Some(ToolButton::Array) {
            let press = resp.interact_pointer_pos().and_then(|p| to_image(info, p));
            self.handle_array_input(&resp, cursor, press);
        }

        // Array: 複製中はカーソル追従（4 方向固定を適用。Shift で一時反転）。
        // 範囲ドラッグ中（ArrayRect）は対象外（矩形をカーソルに合わせる）。
        if let (Some(InProgress::Array { start, current, .. }), Some(cursor)) =
            (&mut self.in_progress, cursor)
        {
            let start = *start;
            let shift = ui.input(|i| i.modifiers.shift);
            *current = if four_dir_enabled(self.data.prefs.angle, shift) {
                snap_angle_four(start, cursor)
            } else {
                cursor
            };
        }

        // オフセット線選択中の距離追従。
        if let Some(cursor) = cursor
            && let Some(img) = &img
            && matches!(self.in_progress, Some(InProgress::OffsetPick { .. }))
        {
            let scale = doc.input_to(self.index).and_then(|f| f.scale);
            let computed = self.computed(img, scale);
            if let Some(InProgress::OffsetPick { source, distance }) = &mut self.in_progress
                && let Some(t) = computed.by_id(*source)
            {
                let n = (t.p2 - t.p1).normalize().perp();
                let v = cursor - t.p1;
                *distance = n.x * v.x + n.y * v.y;
            }
        }

        // Esc: 作成中ツール → 選択 → ツールボタンの順に解除する。
        if resp.ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel_escape();
        }

        let click_pos = resp.interact_pointer_pos().and_then(|p| to_image(info, p));
        // 右クリックは作成中ツール・選択のキャンセルに使う。
        if resp.secondary_clicked() {
            self.cancel_escape();
        }
        // ダブルクリック: フィッティング領域の上なら設定ポップアップ。
        // ツール選択中はダブルクリックがツール操作（2 回クリック）と
        // 重なるので、ツール非選択時のみ開く。
        if self.tool.is_none()
            && resp.double_clicked()
            && let (Some(img), Some(pos)) = (&img, click_pos)
        {
            let scale = doc.input_to(self.index).and_then(|f| f.scale);
            let computed = self.computed(img, scale);
            if let Some(target) = self.fit_target_at(&computed, pos) {
                self.popup = Some(target);
            }
        }

        // 左クリックでツール操作（または選択モードでの選択）。
        if resp.clicked()
            && let (Some(img), Some(pos)) = (&img, click_pos)
        {
            let shift = ui.input(|i| i.modifiers.shift);
            self.on_click(doc, img, pos, info.zoom, shift);
        }

        hover
    }

    /// Esc の解除順序: 作成中ツール → 選択 → 範囲選択 → ツールボタン。
    fn cancel_escape(&mut self) {
        if self.in_progress.is_some() {
            self.in_progress = None;
        } else if self.selected.is_some() || self.drag.is_some() {
            self.selected = None;
            self.drag = None;
            self.drag_fitted = None;
        } else if self.range_state.is_some() || self.range_selection.is_some() {
            self.range_state = None;
            self.range_selection = None;
        } else {
            self.tool = None;
        }
    }

    /// ドラッグ移動をデータへ反映する（ライブ反映のみ、undo 記録は
    /// `drag_started` のときに 1 回だけ行う）。
    fn apply_drag(
        &mut self,
        doc: &mut Document,
        drag: &Drag,
        cursor: Pt2,
        img: &Option<std::sync::Arc<Gray16>>,
        zoom: f32,
    ) {
        let Some(img) = img else { return };
        let scale = doc.input_to(self.index).and_then(|f| f.scale);
        match *drag {
            Drag::Endpoint { id, which } => {
                // スナップが効かなければ 4 方向固定を適用する
                // （もう一方の端点を基準に方向を丸める）。
                let (mut p, snapped) = self.resolve_endpoint_move(id, cursor, img, scale, zoom);
                if !snapped
                    && self.data.prefs.angle == AngleMode::FourDir
                    && let Some(other) = other_endpoint(&self.data, id, which)
                {
                    p = snap_angle_four(other, p);
                }
                set_endpoint(&mut self.data, id, which, p);
                self.apply_change(doc);
            }
            Drag::Whole {
                id,
                start,
                orig_p1,
                orig_p2,
                orig_p3,
            } => {
                // 全体移動は 4 方向固定の対象外（平行移動のまま）。
                let d = cursor - start;
                set_endpoint(&mut self.data, id, EndpointWhich::P1, orig_p1 + d);
                set_endpoint(&mut self.data, id, EndpointWhich::P2, orig_p2 + d);
                if let Some(p3) = orig_p3 {
                    set_endpoint(&mut self.data, id, EndpointWhich::P3, p3 + d);
                }
                self.apply_change(doc);
            }
        }
    }

    /// 範囲選択ツールの画像上入力。ドラッグ開始位置（押した位置）で
    /// 「枠の作成・一括移動・拡大縮小」を決め、ドラッグ中は状態を更新する。
    /// Ctrl+クリックで選択測長の複製を開始し、2 回目のクリックで位置を
    /// 決定する。移動・変形中の測長は生の位置で描き、フィッティングの
    /// 再計算はドラッグ終了後の通常描画に任せる。
    fn handle_range_input(
        &mut self,
        doc: &mut Document,
        resp: &egui::Response,
        cursor: Option<Pt2>,
        press: Option<Pt2>,
        img: &Option<std::sync::Arc<Gray16>>,
        zoom: f32,
    ) {
        let edge = RANGE_EDGE_PX as f64 / zoom as f64;

        // 複製中はドラッグ開始で状態を切り替えない（プレビュー位置の
        // 追従だけにして、位置決定はクリックで行う）。
        if resp.drag_started()
            && let Some(press) = press
            && !matches!(self.range_state, Some(RangeState::Duplicating { .. }))
        {
            match &self.range_selection {
                Some(sel) => match Self::range_hit(sel, press, edge) {
                    RangeHit::Resize {
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                    } => {
                        // ドラッグ中は生の位置で描く（フィッティング再計算を止める）。
                        if let Some(img) = img {
                            let scale = doc.input_to(self.index).and_then(|f| f.scale);
                            self.drag_fitted = Some(self.computed(img, scale));
                        }
                        self.range_state = Some(RangeState::Resizing {
                            orig_min: sel.min,
                            orig_max: sel.max,
                            min_x,
                            max_x,
                            min_y,
                            max_y,
                            orig: self.range_orig(),
                        });
                        self.begin_change();
                    }
                    RangeHit::Move => {
                        // ドラッグ中は生の位置で描く（フィッティング再計算を止める）。
                        if let Some(img) = img {
                            let scale = doc.input_to(self.index).and_then(|f| f.scale);
                            self.drag_fitted = Some(self.computed(img, scale));
                        }
                        self.range_state = Some(RangeState::Moving {
                            start: press,
                            orig_min: sel.min,
                            orig_max: sel.max,
                            orig: self.range_orig(),
                        });
                        self.begin_change();
                    }
                    RangeHit::None => {
                        // 枠の外: 新しい枠の作成を始める。
                        self.range_state = Some(RangeState::Drawing {
                            start: press,
                            current: press,
                        });
                    }
                },
                None => {
                    self.range_state = Some(RangeState::Drawing {
                        start: press,
                        current: press,
                    });
                }
            }
        }

        if resp.dragged()
            && let Some(cursor) = cursor
        {
            match self.range_state.clone() {
                Some(RangeState::Drawing { start, .. }) => {
                    self.range_state = Some(RangeState::Drawing {
                        start,
                        current: cursor,
                    });
                }
                Some(RangeState::Moving {
                    start,
                    orig_min,
                    orig_max,
                    orig,
                }) => {
                    let d = cursor - start;
                    for (id, p1, p2, p3) in &orig {
                        set_endpoint(&mut self.data, *id, EndpointWhich::P1, *p1 + d);
                        set_endpoint(&mut self.data, *id, EndpointWhich::P2, *p2 + d);
                        if let Some(p3) = p3 {
                            set_endpoint(&mut self.data, *id, EndpointWhich::P3, *p3 + d);
                        }
                    }
                    self.range_selection = Some(RangeSelection {
                        ids: orig.iter().map(|(id, _, _, _)| *id).collect(),
                        min: orig_min + d,
                        max: orig_max + d,
                    });
                    self.apply_change(doc);
                }
                Some(RangeState::Resizing {
                    orig_min,
                    orig_max,
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                    orig,
                }) => {
                    // 追従する辺だけを動かし、測長の端点も枠と同じ線形写像で
                    // 動かす（反対側の辺が基準になる）。枠は 1 px 未満に
                    // つぶれないよう制限する。
                    let (mut nmin, mut nmax) = (orig_min, orig_max);
                    if min_x {
                        nmin.x = cursor.x.min(orig_max.x - 1.0);
                    }
                    if max_x {
                        nmax.x = cursor.x.max(orig_min.x + 1.0);
                    }
                    if min_y {
                        nmin.y = cursor.y.min(orig_max.y - 1.0);
                    }
                    if max_y {
                        nmax.y = cursor.y.max(orig_min.y + 1.0);
                    }
                    for (id, p1, p2, p3) in &orig {
                        set_endpoint(
                            &mut self.data,
                            *id,
                            EndpointWhich::P1,
                            resize_map(orig_min, orig_max, nmin, nmax, *p1),
                        );
                        set_endpoint(
                            &mut self.data,
                            *id,
                            EndpointWhich::P2,
                            resize_map(orig_min, orig_max, nmin, nmax, *p2),
                        );
                        if let Some(p3) = p3 {
                            set_endpoint(
                                &mut self.data,
                                *id,
                                EndpointWhich::P3,
                                resize_map(orig_min, orig_max, nmin, nmax, *p3),
                            );
                        }
                    }
                    self.range_selection = Some(RangeSelection {
                        ids: orig.iter().map(|(id, _, _, _)| *id).collect(),
                        min: nmin,
                        max: nmax,
                    });
                    self.apply_change(doc);
                }
                Some(RangeState::Duplicating { start, count, orig, .. }) => {
                    // データは動かさず、プレビュー位置だけ更新する
                    // （Array と同じく 4 方向固定を適用）。
                    let shift = resp.ctx.input(|i| i.modifiers.shift);
                    let current = self.resolve_angle(start, cursor, false, shift);
                    self.range_state = Some(RangeState::Duplicating {
                        start,
                        current,
                        count,
                        orig,
                    });
                }
                None => {}
            }
        } else if let (Some(cursor), Some(RangeState::Duplicating { start, count, orig, .. })) =
            (cursor, &self.range_state)
        {
            // 複製中はドラッグなしでもカーソルに追従する（位置はクリックで決める）。
            let shift = resp.ctx.input(|i| i.modifiers.shift);
            let current = self.resolve_angle(*start, cursor, false, shift);
            self.range_state = Some(RangeState::Duplicating {
                start: *start,
                current,
                count: *count,
                orig: orig.clone(),
            });
        }

        if resp.drag_stopped() {
            match self.range_state.take() {
                Some(RangeState::Drawing { start, current }) => {
                    // 枠内の測長を選ぶ（二点間測長は中心、角度は 2 点目が
                    // 基準）。空なら選択なし（極小のドラッグも実質クリックで、
                    // 空になる）。
                    let ids = self.distance_ids_in(start, current);
                    self.range_selection = if ids.is_empty() {
                        None
                    } else {
                        Some(RangeSelection {
                            ids,
                            min: Pt2::new(start.x.min(current.x), start.y.min(current.y)),
                            max: Pt2::new(start.x.max(current.x), start.y.max(current.y)),
                        })
                    };
                }
                // フィッティングの再計算はこの後の通常描画（drag_fitted = None）で行う。
                Some(RangeState::Moving { .. }) | Some(RangeState::Resizing { .. }) => {
                    self.drag_fitted = None;
                }
                // 複製の位置決定はクリックで行うので、状態を維持する。
                Some(RangeState::Duplicating {
                    start,
                    current,
                    count,
                    orig,
                }) => {
                    self.range_state = Some(RangeState::Duplicating {
                        start,
                        current,
                        count,
                        orig,
                    });
                }
                None => {}
            }
        }

        // クリック（ドラッグなし）。複製中なら 2 回目のクリックとして位置を
        // 決定する。Ctrl+クリック（枠の内側）は複製を開始し、それ以外は
        // 選択解除。
        if resp.clicked()
            && let Some(press) = press
        {
            let ctrl = resp.ctx.input(|i| i.modifiers.command);
            if let Some(RangeState::Duplicating {
                start,
                current,
                count,
                orig,
            }) = self.range_state.take()
            {
                let offset = press - start;
                // 開始位置とほぼ同じ位置のクリックは無視して複製状態を
                // 維持する（画面 3 px 未満の移動では複製しない）。
                if (offset * zoom as f64).length() >= RANGE_DUP_MIN_PX {
                    // Array と同じく 4 方向固定を適用した位置へ複製する
                    // （Shift で一時反転）。
                    let shift = resp.ctx.input(|i| i.modifiers.shift);
                    let current = self.resolve_angle(start, press, false, shift);
                    self.commit_range_duplicate(doc, current - start, count, &orig);
                } else {
                    self.range_state = Some(RangeState::Duplicating {
                        start,
                        current,
                        count,
                        orig,
                    });
                }
            } else if ctrl
                && let Some(sel) = &self.range_selection
                && matches!(Self::range_hit(sel, press, edge), RangeHit::Move)
            {
                // Ctrl+クリック: 選択測長の複製を開始する（位置は
                // 2 回目のクリックで決める）。
                self.scroll_accum = 0.0;
                self.range_state = Some(RangeState::Duplicating {
                    start: press,
                    current: press,
                    count: 1,
                    orig: self.range_orig(),
                });
            } else {
                self.range_selection = None;
                self.range_state = None;
            }
        }
    }

    /// Array ツールの範囲ドラッグ（削除ツールの矩形ドラッグと同じ仕組み）。
    /// ドラッグ中は枠と対象の測長をハイライトし、離した位置で範囲内の測長
    /// （二点間測長は中点、角度は頂点）を複製対象にする。空なら状態を解除。
    fn handle_array_input(
        &mut self,
        resp: &egui::Response,
        cursor: Option<Pt2>,
        press: Option<Pt2>,
    ) {
        if resp.drag_started()
            && let Some(press) = press
        {
            self.in_progress = Some(InProgress::ArrayRect {
                start: press,
                current: press,
            });
        }
        if resp.dragged()
            && let Some(cursor) = cursor
            && let Some(InProgress::ArrayRect { current, .. }) = &mut self.in_progress
        {
            *current = cursor;
        }
        if resp.drag_stopped() {
            let Some(InProgress::ArrayRect { start, current }) = self.in_progress.take() else {
                return;
            };
            // 範囲内の測長を複製対象にする（Select ツールの範囲選択と同じ
            // 基準）。空なら状態を解除する。
            let ids = self.distance_ids_in(start, current);
            if !ids.is_empty() {
                self.scroll_accum = 0.0;
                self.in_progress = Some(InProgress::Array {
                    srcs: ids,
                    start,
                    current: start,
                    count: 1,
                });
            }
        }
    }

    /// Array の複製を確定する。複製元（二点間測長・角度・境界線）の
    /// コピーを、それぞれ `offset` を `count` で分割した位置へ配置する。
    fn commit_array_duplicate(
        &mut self,
        doc: &mut Document,
        srcs: &[u64],
        offset: Pt2,
        count: usize,
    ) {
        let sources: Vec<MeasureTool> = srcs
            .iter()
            .filter_map(|id| self.data.tool_by_id(*id).cloned())
            .collect();
        if sources.is_empty() {
            return;
        }
        self.mutate(doc, |data| {
            for src in sources {
                for k in 1..=count {
                    let off = offset * (k as f64 / count as f64);
                    let id = data.next_id();
                    match src {
                        MeasureTool::Distance {
                            p1,
                            p2,
                            group,
                            fit1,
                            fit2,
                            ..
                        } => {
                            // 複製設定に従い、複製元と同じグループか
                            // 複製ごとの新しいグループへ入れる。
                            let group = data.group_for_duplicate(group);
                            data.tools.push(MeasureTool::Distance {
                                id,
                                p1: p1 + off,
                                p2: p2 + off,
                                group,
                                fit1,
                                fit2,
                            });
                        }
                        MeasureTool::Angle {
                            p1, p2, p3, group, ..
                        } => {
                            let group = data.group_for_duplicate(group);
                            data.tools.push(MeasureTool::Angle {
                                id,
                                p1: p1 + off,
                                p2: p2 + off,
                                p3: p3 + off,
                                group,
                            });
                        }
                        // 境界線はクリック選択のときだけ対象になる補助線。
                        // 結果リストに出ないのでグループは元のまま。
                        MeasureTool::Boundary {
                            p1, p2, group, fit, ..
                        } => {
                            data.tools.push(MeasureTool::Boundary {
                                id,
                                p1: p1 + off,
                                p2: p2 + off,
                                group,
                                fit,
                            });
                        }
                        MeasureTool::Offset { .. } => {}
                    }
                }
            }
        });
        self.drag_fitted = None;
    }

    /// 範囲選択の複製を確定する。`offset` を `count` で分割した位置へ、
    /// 選択中の測長（二点間測長・角度）のコピーをまとめて配置する。
    fn commit_range_duplicate(
        &mut self,
        doc: &mut Document,
        offset: Pt2,
        count: usize,
        orig: &[(u64, Pt2, Pt2, Option<Pt2>)],
    ) {
        let sources: Vec<MeasureTool> = orig
            .iter()
            .filter_map(|(id, _, _, _)| self.data.tool_by_id(*id).cloned())
            .filter(|t| matches!(t, MeasureTool::Distance { .. } | MeasureTool::Angle { .. }))
            .collect();
        if !sources.is_empty() {
            self.mutate(doc, |data| {
                for src in sources {
                    for k in 1..=count {
                        let off = offset * (k as f64 / count as f64);
                        let id = data.next_id();
                        match src {
                            MeasureTool::Distance {
                                p1,
                                p2,
                                group,
                                fit1,
                                fit2,
                                ..
                            } => {
                                // 複製設定に従い、複製元と同じグループか
                                // 複製ごとの新しいグループへ入れる。
                                let group = data.group_for_duplicate(group);
                                data.tools.push(MeasureTool::Distance {
                                    id,
                                    p1: p1 + off,
                                    p2: p2 + off,
                                    group,
                                    fit1,
                                    fit2,
                                });
                            }
                            MeasureTool::Angle { p1, p2, p3, group, .. } => {
                                let group = data.group_for_duplicate(group);
                                data.tools.push(MeasureTool::Angle {
                                    id,
                                    p1: p1 + off,
                                    p2: p2 + off,
                                    p3: p3 + off,
                                    group,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            });
        }
        self.drag_fitted = None;
    }

    /// 削除ツールの画像上入力。クリック削除は on_click 側で行い、
    /// ここではドラッグによる矩形内の一括削除だけを扱う。
    fn handle_delete_input(
        &mut self,
        doc: &mut Document,
        resp: &egui::Response,
        cursor: Option<Pt2>,
        press: Option<Pt2>,
        img: &Option<std::sync::Arc<Gray16>>,
    ) {
        if resp.drag_started()
            && let Some(press) = press
        {
            self.in_progress = Some(InProgress::DeleteRect {
                start: press,
                current: press,
            });
        }
        if resp.dragged()
            && let Some(cursor) = cursor
            && let Some(InProgress::DeleteRect { current, .. }) = &mut self.in_progress
        {
            *current = cursor;
        }
        if resp.drag_stopped() {
            let Some(InProgress::DeleteRect { start, current }) = self.in_progress.take() else {
                return;
            };
            let Some(img) = img else {
                return;
            };
            let scale = doc.input_to(self.index).and_then(|f| f.scale);
            let computed = self.computed(img, scale);
            let ids = self.tools_in_rect(&computed, start, current);
            self.delete_tools(doc, &ids);
        }
    }

    /// 矩形（画像座標）内に中心（p1/p2 の中点）があるツールの ID。
    /// 測長・補助線のすべてが対象。
    fn tools_in_rect(&self, computed: &ComputedMeasure, a: Pt2, b: Pt2) -> Vec<u64> {
        let (min_x, max_x) = (a.x.min(b.x), a.x.max(b.x));
        let (min_y, max_y) = (a.y.min(b.y), a.y.max(b.y));
        computed
            .tools
            .iter()
            .filter(|t| {
                matches!(
                    t.kind,
                    ToolKind::Distance | ToolKind::Boundary | ToolKind::Offset | ToolKind::Angle
                )
            })
            .filter(|t| {
                // 角度の代表座標は頂点（anchor_point）。
                let c = t.anchor_point().unwrap_or((t.p1 + t.p2) * 0.5);
                c.x >= min_x && c.x <= max_x && c.y >= min_y && c.y <= max_y
            })
            .map(|t| t.id)
            .collect()
    }

    /// 指定したツールと、それらを参照するオフセット線をまとめて削除する。
    /// 削除したツールを指している選択・範囲選択も整理する。
    fn delete_tools(&mut self, doc: &mut Document, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        self.mutate(doc, |data| {
            data.tools.retain(|t| {
                !ids.contains(&t.id())
                    && !matches!(t, MeasureTool::Offset { source, .. } if ids.contains(source))
            });
        });
        // 削除したツールを指している状態を消す。
        self.selected = None;
        self.drag = None;
        self.drag_fitted = None;
        if let Some(sel) = &mut self.range_selection {
            sel.ids.retain(|id| !ids.contains(id));
            if sel.ids.is_empty() {
                self.range_selection = None;
                self.range_state = None;
            }
        }
    }

    /// 端点移動時のスナップ（スナップ on の二点間測長のみ）。
    /// 戻り値の bool はスナップが効いたかどうか。
    fn resolve_endpoint_move(
        &self,
        id: u64,
        cursor: Pt2,
        img: &Arc<Gray16>,
        scale: Option<Scale>,
        zoom: f32,
    ) -> (Pt2, bool) {
        if !self.data.prefs.snap
            || !matches!(self.data.tool_by_id(id), Some(MeasureTool::Distance { .. }))
        {
            return (cursor, false);
        }
        let lines = self.snap_lines(img, scale);
        let threshold = SNAP_PX as f64 / zoom as f64;
        let nearest = lines
            .iter()
            .filter(|l| l.distance_to(cursor) <= threshold)
            .min_by(|a, b| {
                a.distance_to(cursor)
                    .partial_cmp(&b.distance_to(cursor))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        match nearest {
            Some(line) => (line.project(cursor), true),
            None => (cursor, false),
        }
    }

    /// クリック位置にあるフィッティング領域の設定対象を返す。
    fn fit_target_at(&self, computed: &ComputedMeasure, pos: Pt2) -> Option<FitPopupTarget> {
        for t in &computed.tools {
            for region in &t.fit_regions {
                if point_in_quad(pos, region.corners()) {
                    return Some(match t.kind {
                        ToolKind::Boundary => FitPopupTarget::Boundary { tool: t.id },
                        ToolKind::Distance => {
                            if (region.center - t.p1).length() < (region.center - t.p2).length() {
                                FitPopupTarget::Dist1 { tool: t.id }
                            } else {
                                FitPopupTarget::Dist2 { tool: t.id }
                            }
                        }
                        _ => continue,
                    });
                }
            }
        }
        None
    }

    fn on_click(
        &mut self,
        doc: &mut Document,
        img: &Arc<Gray16>,
        pos: Pt2,
        zoom: f32,
        shift: bool,
    ) {
        let scale = doc.input_to(self.index).and_then(|f| f.scale);
        let computed = self.computed(img, scale);
        let snap_lines = if self.data.prefs.snap {
            self.data.snap_lines_from(&computed)
        } else {
            Vec::new()
        };
        // スナップは狭く、ツール選択の判定は広めに取る。
        let snap_threshold = SNAP_PX as f64 / zoom as f64;
        let pick_threshold = PICK_PX as f64 / zoom as f64;

        match self.tool {
            Some(ToolButton::Distance) => match self.in_progress.take() {
                None => {
                    // 端点 1 を置く。近くの補助線があればスナップして記録する。
                    let p1_line = snap_lines
                        .iter()
                        .filter(|l| l.distance_to(pos) <= snap_threshold)
                        .min_by(|a, b| {
                            a.distance_to(pos)
                                .partial_cmp(&b.distance_to(pos))
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .copied();
                    let p1 = p1_line.map_or(pos, |l| l.project(pos));
                    self.in_progress = Some(InProgress::Distance { p1, p1_line });
                }
                Some(InProgress::Distance { p1, p1_line }) => {
                    // 端点 2 を置いて確定。
                    let (p1, p2, snapped) =
                        self.resolve_distance(p1, p1_line, pos, &snap_lines, zoom);
                    let p2 = self.resolve_angle(p1, p2, snapped, shift);
                    let (mut fit1, mut fit2) = (self.data.dist_fit1, self.data.dist_fit2);
                    // 片側だけスナップした端点はフィッティングせずクリック位置
                    // そのまま（補助線近傍の輝度でフィットが端点をずらすのを防ぐ）。
                    let p1_snapped = p1_line.is_some();
                    let p2_snapped = snap_lines
                        .iter()
                        .any(|l| l.distance_to(pos) <= snap_threshold);
                    if p1_snapped && !p2_snapped {
                        fit1.mode = FitMode::Off;
                    } else if p2_snapped && !p1_snapped {
                        fit2.mode = FitMode::Off;
                    }
                    self.mutate(doc, |data| {
                        let id = data.next_id();
                        let group = data.group_for_new_measurement(ToolKind::Distance);
                        data.tools.push(MeasureTool::Distance {
                            id,
                            p1,
                            p2,
                            group,
                            fit1,
                            fit2,
                        });
                    });
                }
                _ => self.in_progress = None,
            },
            Some(ToolButton::Angle) => match self.in_progress.take() {
                None => self.in_progress = Some(InProgress::Angle { p1: pos }),
                Some(InProgress::Angle { p1 }) => {
                    // 2 点目（共有頂点）。設定の 4 方向（Shift で一時反転）を適用。
                    let p2 = self.resolve_angle(p1, pos, false, shift);
                    // 退化クリック（1 点目と同位置）は無視して状態を維持する。
                    if (p2 - p1).length() >= 1e-6 {
                        self.in_progress = Some(InProgress::AngleSecond { p1, p2 });
                    } else {
                        self.in_progress = Some(InProgress::Angle { p1 });
                    }
                }
                Some(InProgress::AngleSecond { p1, p2 }) => {
                    // 3 点目。設定の 4 方向（Shift で一時反転）を適用。
                    let p3 = self.resolve_angle(p2, pos, false, shift);
                    // 頂点と同位置のクリックは無視して状態を維持する。
                    if (p3 - p2).length() < 1e-6 {
                        self.in_progress = Some(InProgress::AngleSecond { p1, p2 });
                        return;
                    }
                    self.mutate(doc, |data| {
                        let id = data.next_id();
                        let group = data.group_for_new_measurement(ToolKind::Angle);
                        data.tools.push(MeasureTool::Angle {
                            id,
                            p1,
                            p2,
                            p3,
                            group,
                        });
                    });
                }
                _ => self.in_progress = None,
            },
            Some(ToolButton::Boundary) => match self.in_progress.take() {
                None => self.in_progress = Some(InProgress::Boundary { p1: pos }),
                Some(InProgress::Boundary { p1 }) => {
                    let p2 = self.resolve_angle(p1, pos, false, shift);
                    let fit = self.data.boundary_fit;
                    self.mutate(doc, |data| {
                        let id = data.next_id();
                        // 補助線は測定結果に出ないのでグループを作らず、既存の
                        // アクティブグループも変えない（group は使われないので 0）。
                        data.tools.push(MeasureTool::Boundary {
                            id,
                            p1,
                            p2,
                            group: 0,
                            fit,
                        });
                    });
                }
                _ => self.in_progress = None,
            },
            Some(ToolButton::Offset) => match self.in_progress.take() {
                None => {
                    // 境界線を選択。
                    if let Some(t) = nearest_tool(&computed, pos, pick_threshold, |t| {
                        t.kind == ToolKind::Boundary
                    }) {
                        let n = (t.p2 - t.p1).normalize().perp();
                        let v = pos - t.p1;
                        let distance = n.x * v.x + n.y * v.y;
                        self.in_progress = Some(InProgress::OffsetPick {
                            source: t.id,
                            distance,
                        });
                    }
                }
                Some(InProgress::OffsetPick { source, distance }) => {
                    // クリックで距離を確定。
                    self.mutate(doc, |data| {
                        let id = data.next_id();
                        data.tools.push(MeasureTool::Offset {
                            id,
                            source,
                            distance,
                        });
                    });
                }
                _ => self.in_progress = None,
            },
            Some(ToolButton::Array) => match self.in_progress.take() {
                None => {
                    // 複製元の測長・角度・境界線を 1 つ選ぶ。
                    if let Some(t) = nearest_tool(&computed, pos, pick_threshold, |t| {
                        matches!(
                            t.kind,
                            ToolKind::Distance | ToolKind::Boundary | ToolKind::Angle
                        )
                    }) {
                        self.selected = Some(t.id);
                        self.scroll_accum = 0.0;
                        self.in_progress = Some(InProgress::Array {
                            srcs: vec![t.id],
                            start: pos,
                            current: pos,
                            count: 1,
                        });
                    }
                }
                Some(InProgress::Array {
                    srcs, start, count, ..
                }) => {
                    // クリックで確定。方向は 4 方向固定を適用した位置を使う
                    // （Shift で一時反転）。複製元と同じ（複製先の）グループへ、
                    // 距離を分割した位置へ配置する。フィッティング設定も
                    // 複製元から引き継ぐ（適用時に再計算）。
                    let current = self.resolve_angle(start, pos, false, shift);
                    let delta = current - start;
                    if delta.length() >= 0.5 {
                        self.commit_array_duplicate(doc, &srcs, delta, count);
                    }
                    self.selected = None;
                }
                // 範囲ドラッグ中（ArrayRect）などの他の作成中状態は、この
                // クリックでは破棄しない。
                _ => {}
            },
            None => {
                // 選択モードではクリック単独では何もしない（ドラッグ開始時に
                // handle_overlay_input 側で直接選択して移動する）。
            }
            Some(ToolButton::Select) => {
                // 選択の解除は handle_range_input のクリック判定が行う。
            }
            Some(ToolButton::Delete) => {
                // クリック: その測長・補助線を削除（端点優先 → 線分）。
                let pred = |t: &ComputedTool| {
                    matches!(
                        t.kind,
                        ToolKind::Distance
                            | ToolKind::Boundary
                            | ToolKind::Offset
                            | ToolKind::Angle
                    )
                };
                let mut best: Option<u64> = None;
                let mut best_d = f64::INFINITY;
                for t in computed.tools.iter().filter(|t| pred(t)) {
                    let mut pts = vec![t.p1, t.p2];
                    if let Some(p3) = t.p3 {
                        pts.push(p3);
                    }
                    for p in pts {
                        let d = (pos - p).length();
                        if d <= pick_threshold && d < best_d {
                            best = Some(t.id);
                            best_d = d;
                        }
                    }
                }
                if best.is_none()
                    && let Some(t) = nearest_tool(&computed, pos, pick_threshold, pred)
                {
                    best = Some(t.id);
                }
                if let Some(id) = best {
                    self.delete_tools(doc, &[id]);
                }
            }
        }
    }

    /// クリック位置で選択方法を決める。端点に近ければ端点移動、
    /// 線分上なら全体移動。どちらでもなければ選択解除。
    fn select_at(&mut self, computed: &Arc<ComputedMeasure>, pos: Pt2, threshold: f64) {
        let mut best: Option<(u64, EndpointWhich, f64)> = None;
        for t in computed.tools.iter().filter(|t| {
            matches!(
                t.kind,
                ToolKind::Distance | ToolKind::Boundary | ToolKind::Angle
            )
        }) {
            let mut pts = vec![(EndpointWhich::P1, t.p1), (EndpointWhich::P2, t.p2)];
            if let Some(p3) = t.p3 {
                pts.push((EndpointWhich::P3, p3));
            }
            for (which, p) in pts {
                let d = (pos - p).length();
                if d <= threshold && best.is_none_or(|(_, _, bd)| d < bd) {
                    best = Some((t.id, which, d));
                }
            }
        }
        if let Some((id, which, _)) = best {
            self.selected = Some(id);
            self.drag = Some(Drag::Endpoint { id, which });
            self.drag_fitted = Some(computed.clone());
            return;
        }
        if let Some(t) = nearest_tool(computed, pos, threshold, |t| {
            matches!(
                t.kind,
                ToolKind::Distance | ToolKind::Boundary | ToolKind::Angle
            )
        }) {
            self.selected = Some(t.id);
            self.drag = Some(Drag::Whole {
                id: t.id,
                start: pos,
                orig_p1: t.p1,
                orig_p2: t.p2,
                orig_p3: t.p3,
            });
            self.drag_fitted = Some(computed.clone());
        } else {
            self.selected = None;
            self.drag = None;
            self.drag_fitted = None;
        }
    }

    /// スナップ適用後の端点位置。`snapped` はどちらかの端点が線に乗ったか。
    fn resolve_distance(
        &self,
        p1: Pt2,
        p1_line: Option<SnapLine>,
        cursor: Pt2,
        lines: &[SnapLine],
        zoom: f32,
    ) -> (Pt2, Pt2, bool) {
        if self.data.prefs.snap {
            let threshold = SNAP_PX as f64 / zoom as f64;
            let (a, b) = snap_distance(p1, p1_line.as_ref(), cursor, lines, threshold);
            let snapped = (a - p1).length() > 1e-9 || (b - cursor).length() > 1e-9;
            return (a, b, snapped);
        }
        (p1, cursor, false)
    }

    /// 角度 4 方向スナップ（スナップが効いていないときだけ）。
    /// `shift` が真なら設定を一時的に反転する（4 方向 ⇔ 自由）。
    /// 名前は「角度ツール」の計算（`measure::angle_deg_between`）と
    /// 似ているが無関係（こちらは 4 方向固定用）。
    fn resolve_angle(&self, p1: Pt2, p2: Pt2, snapped: bool, shift: bool) -> Pt2 {
        if !snapped && four_dir_enabled(self.data.prefs.angle, shift) {
            return snap_angle_four(p1, p2);
        }
        p2
    }
}

/// 4 方向固定が有効か。Shift 押下中は設定を一時的に反転する（4 方向 ⇔ 自由）。
fn four_dir_enabled(mode: AngleMode, shift: bool) -> bool {
    matches!(
        (mode, shift),
        (AngleMode::FourDir, false) | (AngleMode::Free, true)
    )
}

/// `pos` に最も近い、条件を満たすツール（線分距離がしきい値以下）。
/// 点からツールまでの距離（角度は 2 線分の近い方）。
fn tool_distance(pos: Pt2, t: &ComputedTool) -> f64 {
    let d = distance_to_segment(pos, t.p1, t.p2);
    match t.p3 {
        Some(p3) => d.min(distance_to_segment(pos, t.p2, p3)),
        None => d,
    }
}

fn nearest_tool(
    computed: &ComputedMeasure,
    pos: Pt2,
    threshold: f64,
    pred: impl Fn(&ComputedTool) -> bool,
) -> Option<&ComputedTool> {
    computed
        .tools
        .iter()
        .filter(|t| pred(t))
        .filter(|t| tool_distance(pos, t) <= threshold)
        .min_by(|a, b| {
            tool_distance(pos, a)
                .partial_cmp(&tool_distance(pos, b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> Pt2 {
        Pt2::new(x, y)
    }

    /// id 1..=3 の測長を持つグループを作る。中点は (100,15) / (20,50) / (55,5)。
    fn data_with_group() -> (MeasureData, u64) {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        for (i, (p1, p2)) in [
            ((100.0, 10.0), (100.0, 20.0)),
            ((10.0, 50.0), (30.0, 50.0)),
            ((50.0, 5.0), (60.0, 5.0)),
        ]
        .iter()
        .enumerate()
        {
            data.tools.push(MeasureTool::Distance {
                id: i as u64 + 1,
                p1: pt(p1.0, p1.1),
                p2: pt(p2.0, p2.1),
                group: g,
                fit1: crate::measure::FitSettings::default(),
                fit2: crate::measure::FitSettings::default(),
            });
        }
        (data, g)
    }

    fn computed_of(data: &MeasureData) -> ComputedMeasure {
        data.compute(&crate::gray::Gray16::black(200, 200), None)
    }

    /// 範囲選択の中心位置判定（p1/p2 の中点）と枠への当たり判定。
    #[test]
    fn range_selection_helpers() {
        let (data, _g) = data_with_group(); // 中点は (100,15) / (20,50) / (55,5)
        let mut mode = MeasureMode::default();
        mode.index = 0;
        mode.data = data;

        // 中心位置が枠内の測長だけが選ばれる。
        assert_eq!(
            mode.distance_ids_in(pt(90.0, 10.0), pt(110.0, 20.0)),
            vec![1]
        );
        assert_eq!(
            mode.distance_ids_in(pt(0.0, 0.0), pt(90.0, 60.0)),
            vec![2, 3]
        );
        assert!(
            mode.distance_ids_in(pt(90.0, 10.0), pt(95.0, 12.0))
                .is_empty()
        );

        // 当たり判定: 内側 = 移動、辺 = 変形、角 = 両軸の変形、外 = なし。
        let sel = RangeSelection {
            ids: vec![1],
            min: pt(0.0, 0.0),
            max: pt(20.0, 10.0),
        };
        assert!(matches!(
            MeasureMode::range_hit(&sel, pt(10.0, 5.0), 1.0),
            RangeHit::Move
        ));
        assert!(matches!(
            MeasureMode::range_hit(&sel, pt(20.0, 5.0), 1.0),
            RangeHit::Resize {
                max_x: true,
                min_x: false,
                min_y: false,
                max_y: false
            }
        ));
        assert!(matches!(
            MeasureMode::range_hit(&sel, pt(0.0, 0.0), 1.0),
            RangeHit::Resize {
                min_x: true,
                max_x: false,
                min_y: true,
                max_y: false
            }
        ));
        assert!(matches!(
            MeasureMode::range_hit(&sel, pt(50.0, 50.0), 1.0),
            RangeHit::None
        ));
        // 辺の延長線上（y が枠から外れる）は辺扱いしない。
        assert!(matches!(
            MeasureMode::range_hit(&sel, pt(20.0, 50.0), 1.0),
            RangeHit::None
        ));
    }

    /// リサイズ時の線形写像。反対側の辺が基準になり、測長の p1/p2 も
    /// 枠と同じ倍率で動く。幅 0 の軸は平行移動になる。
    #[test]
    fn resize_map_scales_about_opposite_edge() {
        let (omin, omax) = (pt(0.0, 0.0), pt(10.0, 10.0));
        // 右辺だけ右へ 10 px: x 方向のみ 2 倍（左辺基準）。
        let (nmin, nmax) = (pt(0.0, 0.0), pt(20.0, 10.0));
        let p = resize_map(omin, omax, nmin, nmax, pt(5.0, 10.0));
        assert!((p.x - 10.0).abs() < 1e-9);
        assert!((p.y - 10.0).abs() < 1e-9, "動かさない軸はそのまま");
        // 両辺を動かす（左上が原点基準）と、枠内の点はその比率で移る。
        let (nmin, nmax) = (pt(5.0, 5.0), pt(15.0, 15.0));
        let p = resize_map(omin, omax, nmin, nmax, pt(0.0, 0.0));
        assert!((p.x - 5.0).abs() < 1e-9);
        assert!((p.y - 5.0).abs() < 1e-9);
        // 幅 0 の軸（すべての中心が同一 x）は平行移動だけになる。
        let p = resize_map(
            pt(10.0, 0.0),
            pt(10.0, 10.0),
            pt(15.0, 0.0),
            pt(16.0, 10.0),
            pt(10.0, 5.0),
        );
        assert!((p.x - 15.0).abs() < 1e-9);
        assert!((p.y - 5.0).abs() < 1e-9);
    }

    #[test]
    fn sort_action_via_mutate_updates_mode_and_doc() {
        let (data, g) = data_with_group();
        let computed = computed_of(&data);
        let mut doc = Document::new("t");
        doc.push_command(Command::Measure { data: data.clone() });

        let mut mode = MeasureMode::default();
        mode.index = 0;
        mode.data = data;
        // results_ui のアクション処理と同じ経路（mutate → self.data 変更 → doc 反映）。
        mode.mutate(&mut doc, |d| sort_group(d, &computed, g, SortKey::X));
        assert_eq!(mode.data.group_tools(g), vec![2, 3, 1]);
        let Command::Measure { data: d } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert_eq!(
            d.group_tools(g),
            vec![2, 3, 1],
            "doc 側のコマンドにも反映される"
        );
    }

    #[test]
    fn sort_group_by_x_and_y() {
        let (mut data, g) = data_with_group();
        let computed = computed_of(&data);
        sort_group(&mut data, &computed, g, SortKey::X);
        assert_eq!(data.group_tools(g), vec![2, 3, 1], "x: 20, 55, 100 の順");
        // move_tool_in_group と同じく、ツール本体が動く（ID は変わらない）。
        let ids: Vec<u64> = data.tools.iter().map(|t| t.id()).collect();
        assert_eq!(ids, vec![2, 3, 1], "data.tools の並び自体が入れ替わる");
        let MeasureTool::Distance { p1, .. } = data.tools[0] else {
            panic!("先頭は二点間測長");
        };
        assert_eq!(p1, pt(10.0, 50.0), "先頭は元 id2 のツール本体");
        sort_group(&mut data, &computed, g, SortKey::Y);
        assert_eq!(data.group_tools(g), vec![3, 1, 2], "y: 5, 15, 50 の順");
    }

    #[test]
    fn move_tool_in_group_swaps_order() {
        let (mut data, g) = data_with_group();
        move_tool_in_group(&mut data, g, 1, 1);
        assert_eq!(data.group_tools(g), vec![2, 1, 3]);
        move_tool_in_group(&mut data, g, 3, -1);
        assert_eq!(data.group_tools(g), vec![2, 3, 1]);
        // 端のツールは動かない。
        move_tool_in_group(&mut data, g, 2, -1);
        assert_eq!(data.group_tools(g), vec![2, 3, 1]);
        move_tool_in_group(&mut data, g, 1, 1);
        assert_eq!(data.group_tools(g), vec![2, 3, 1]);
    }

    /// 削除: 対象ツールと、それを参照するオフセット線が一緒に消えること。
    #[test]
    fn delete_tools_removes_tool_and_dependent_offsets() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(10.0, 0.0),
            group: g,
            fit1: crate::measure::FitSettings::default(),
            fit2: crate::measure::FitSettings::default(),
        });
        data.tools.push(MeasureTool::Boundary {
            id: 2,
            p1: pt(0.0, 20.0),
            p2: pt(10.0, 20.0),
            group: 0,
            fit: crate::measure::FitSettings::default(),
        });
        data.tools.push(MeasureTool::Offset {
            id: 3,
            source: 2,
            distance: 5.0,
        });
        let mut doc = Document::new("t");
        doc.push_command(Command::Measure { data: data.clone() });
        let mut mode = MeasureMode::default();
        mode.index = 0;
        mode.data = data;
        // 境界線を削除 → それを参照するオフセット線も消える。
        mode.delete_tools(&mut doc, &[2]);
        let ids: Vec<u64> = mode.data.tools.iter().map(|t| t.id()).collect();
        assert_eq!(ids, vec![1]);
        let Command::Measure { data: d } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert_eq!(d.tools.len(), 1, "doc 側にも反映される");
    }

    /// 削除矩形: 中心位置（p1/p2 の中点）が枠内の測長・補助線が対象になること。
    #[test]
    fn tools_in_rect_uses_center() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(10.0, 10.0),
            p2: pt(30.0, 10.0),
            group: g,
            fit1: crate::measure::FitSettings::default(),
            fit2: crate::measure::FitSettings::default(),
        });
        data.tools.push(MeasureTool::Boundary {
            id: 2,
            p1: pt(100.0, 100.0),
            p2: pt(120.0, 100.0),
            group: 0,
            fit: crate::measure::FitSettings::default(),
        });
        let mut mode = MeasureMode::default();
        mode.data = data;
        let computed = computed_of(&mode.data);
        let ids = mode.tools_in_rect(&computed, pt(0.0, 0.0), pt(50.0, 50.0));
        assert_eq!(ids, vec![1], "枠内は測長 1 のみ（境界線の中心は枠外）");
        let ids = mode.tools_in_rect(&computed, pt(90.0, 90.0), pt(130.0, 130.0));
        assert_eq!(ids, vec![2], "境界線も対象");
    }

    /// 角度グループの統計・CSV（スケール換算なし・固定 1 桁）。
    #[test]
    fn angle_group_stat_and_csv() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Angle);
        for (i, (p1, p3)) in [((10.0, 0.0), (10.0, 10.0)), ((20.0, 0.0), (0.0, 20.0))]
            .iter()
            .enumerate()
        {
            // 頂点 (0,0)。45° と 90°。
            data.tools.push(MeasureTool::Angle {
                id: i as u64 + 1,
                p1: pt(p1.0, p1.1),
                p2: pt(0.0, 0.0),
                p3: pt(p3.0, p3.1),
                group: g,
            });
        }
        let computed = computed_of(&data);
        // 統計: 平均 67.5°（単位付き・1 桁）。
        let stat = group_stat(&computed, g, None, 2).unwrap();
        assert!(stat.contains("67.5°"), "{stat}");
        // 統計 CSV: 単位なし数値。
        let csv = stats_csv(&data, &computed, None, 2);
        assert!(csv.contains("67.5"), "{csv}");
        // データ CSV: 番号と角度値（表示桁数で丸め、末尾ゼロは落ちる）。
        let data_csv = group_data_csv(g, &data, &computed, None, 2);
        assert!(data_csv.contains("1, 45"), "{data_csv}");
        assert!(data_csv.contains("2, 90"), "{data_csv}");
    }

    /// 範囲選択に角度が含まれるかは 2 点目（頂点）の位置で決まること。
    #[test]
    fn range_select_includes_angle_by_vertex() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Angle);
        data.tools.push(MeasureTool::Angle {
            id: 1,
            p1: pt(100.0, 0.0),
            p2: pt(0.0, 0.0),
            p3: pt(0.0, 100.0),
            group: g,
        });
        let mut mode = MeasureMode::default();
        mode.data = data;
        // 頂点 (0,0) を含む枠 → 選択される。
        assert_eq!(
            mode.distance_ids_in(pt(-5.0, -5.0), pt(5.0, 5.0)),
            vec![1]
        );
        // 頂点が枠外なら選択されない（p1 側が枠内でも）。
        assert!(
            mode.distance_ids_in(pt(50.0, 0.0), pt(110.0, 110.0))
                .is_empty()
        );
    }

    /// 範囲複製: 二点間測長と角度が複製数分だけ offset を分割して配置されること。
    #[test]
    fn range_duplicate_copies_distance_and_angle() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(10.0, 0.0),
            group: g,
            fit1: crate::measure::FitSettings::default(),
            fit2: crate::measure::FitSettings::default(),
        });
        let ga = data.group_for_new_measurement(ToolKind::Angle);
        data.tools.push(MeasureTool::Angle {
            id: 2,
            p1: pt(0.0, 10.0),
            p2: pt(5.0, 10.0),
            p3: pt(5.0, 20.0),
            group: ga,
        });
        let mut doc = Document::new("t");
        doc.push_command(Command::Measure { data: data.clone() });
        let mut mode = MeasureMode::default();
        mode.index = 0;
        mode.data = data;
        let orig = vec![
            (1, pt(0.0, 0.0), pt(10.0, 0.0), None),
            (2, pt(0.0, 10.0), pt(5.0, 10.0), Some(pt(5.0, 20.0))),
        ];
        mode.commit_range_duplicate(&mut doc, pt(20.0, 20.0), 2, &orig);
        // 元 2 + 複製 2 個 × 2 = 6 ツール（測長 k1/k2 → 角度 k1/k2 の順）。
        assert_eq!(mode.data.tools.len(), 6);
        let MeasureTool::Distance { p1, p2, .. } = mode.data.tools[3] else {
            panic!("4 番目は測長の複製");
        };
        assert_eq!(
            (p1, p2),
            (pt(20.0, 20.0), pt(30.0, 20.0)),
            "count=2 の 2 個目は offset 全体の位置"
        );
        let MeasureTool::Angle { p1, p2, p3, .. } = mode.data.tools[5] else {
            panic!("6 番目は角度の複製");
        };
        assert_eq!(
            (p1, p2, p3),
            (pt(20.0, 30.0), pt(25.0, 30.0), pt(25.0, 40.0)),
            "角度は 3 点とも offset 移動"
        );
        // doc 側のコマンドにも反映される。
        let Command::Measure { data: d } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert_eq!(d.tools.len(), 6);
    }

    /// 角度ツールが ▲▼移動・矩形削除の対象になること。
    #[test]
    fn angle_tool_move_and_delete() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Angle);
        for (i, (p1, p3)) in [((20.0, 0.0), (20.0, 20.0)), ((10.0, 0.0), (10.0, 10.0))]
            .iter()
            .enumerate()
        {
            data.tools.push(MeasureTool::Angle {
                id: i as u64 + 1,
                p1: pt(p1.0, p1.1),
                p2: pt(0.0, 0.0),
                p3: pt(p3.0, p3.1),
                group: g,
            });
        }
        // ▲▼移動: グループ内の角度同士を swap。
        move_tool_in_group(&mut data, g, 2, -1);
        assert_eq!(data.group_tools(g), vec![2, 1]);
        // 矩形削除の対象（代表座標 = 頂点 (0,0)）。
        let computed = computed_of(&data);
        let mut mode = MeasureMode::default();
        mode.data = data;
        let mut ids = mode.tools_in_rect(&computed, pt(-10.0, -10.0), pt(10.0, 10.0));
        ids.sort();
        assert_eq!(ids, vec![1, 2], "頂点が枠内なら角度も対象");
    }

    /// 測定のグループ間移動: 移動先グループの最後の測定の直後へ入り、
    /// 移動先とは別種のグループには移らないこと。
    #[test]
    fn move_tool_to_group_appends_after_target_group() {
        let mut data = MeasureData::default();
        let g1 = data.group_for_new_measurement(ToolKind::Distance);
        let ga = data.group_for_new_measurement(ToolKind::Angle);
        let g2 = data.group_for_new_measurement(ToolKind::Distance);
        for (id, g) in [(1, g1), (2, g1), (3, g2)] {
            data.tools.push(MeasureTool::Distance {
                id,
                p1: pt(0.0, 0.0),
                p2: pt(10.0, 0.0),
                group: g,
                fit1: crate::measure::FitSettings::default(),
                fit2: crate::measure::FitSettings::default(),
            });
        }
        data.tools.push(MeasureTool::Angle {
            id: 4,
            p1: pt(0.0, 10.0),
            p2: pt(5.0, 10.0),
            p3: pt(5.0, 20.0),
            group: ga,
        });
        // 測長 1 を g2 の末尾（測長 3 の直後）へ。
        move_tool_to_group(&mut data, 1, g2);
        assert_eq!(data.group_tools(g1), vec![2]);
        assert_eq!(data.group_tools(g2), vec![3, 1]);
        let ids: Vec<u64> = data.tools.iter().map(|t| t.id()).collect();
        assert_eq!(ids, vec![2, 3, 1, 4], "角度は動かず、g2 の直後に入る");
        // 種類が違うグループには移らない。
        move_tool_to_group(&mut data, 2, ga);
        assert_eq!(data.group_tools(g1), vec![2]);
        // 角度は同じ種類の角度グループが無いので移らない。
        move_tool_to_group(&mut data, 4, g1);
        assert_eq!(data.group_tools(ga), vec![4]);
    }

    /// Array の複製: 複製元（測長・角度・境界線）が複製数分だけ offset を
    /// 分割した位置へ配置されること。
    #[test]
    fn array_duplicate_copies_sources() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(10.0, 0.0),
            group: g,
            fit1: crate::measure::FitSettings::default(),
            fit2: crate::measure::FitSettings::default(),
        });
        data.tools.push(MeasureTool::Angle {
            id: 2,
            p1: pt(0.0, 10.0),
            p2: pt(5.0, 10.0),
            p3: pt(5.0, 20.0),
            group: g,
        });
        data.tools.push(MeasureTool::Boundary {
            id: 3,
            p1: pt(0.0, 30.0),
            p2: pt(10.0, 30.0),
            group: 0,
            fit: crate::measure::FitSettings::default(),
        });
        let mut doc = Document::new("t");
        doc.push_command(Command::Measure { data: data.clone() });
        let mut mode = MeasureMode::default();
        mode.index = 0;
        mode.data = data;
        mode.commit_array_duplicate(&mut doc, &[1, 2, 3], pt(20.0, 20.0), 2);
        // 元 3 + 3 種 × 2 個 = 9。
        assert_eq!(mode.data.tools.len(), 9);
        let MeasureTool::Distance { id, p1, p2, .. } = mode.data.tools[4].clone() else {
            panic!("5 番目は測長の 2 個目の複製");
        };
        assert_eq!(id, 5, "複製ごとに新しい ID");
        assert_eq!((p1, p2), (pt(20.0, 20.0), pt(30.0, 20.0)));
        let MeasureTool::Boundary { p1, p2, group, .. } = mode.data.tools[8].clone() else {
            panic!("9 番目は境界線の 2 個目の複製");
        };
        assert_eq!((p1, p2), (pt(20.0, 50.0), pt(30.0, 50.0)));
        assert_eq!(group, 0, "境界線は元のグループのまま");
    }

    /// ツール名とショートカット: Array は L、Select は S であること。
    #[test]
    fn tool_keys_for_array_and_select() {
        assert_eq!(ToolButton::Array.key_hint(), "L");
        assert_eq!(ToolButton::Select.key_hint(), "S");
        assert_eq!(ToolButton::Array.label(), "Array");
        assert_eq!(ToolButton::Select.label(), "Select");
    }

    /// Shift で 4 方向設定が一時的に反転すること（作成時の resolve_angle）。
    #[test]
    fn resolve_angle_shift_inverts_four_dir() {
        let mut mode = MeasureMode::default();
        let p1 = pt(0.0, 0.0);
        // 4 方向: 近い方向へ丸める。
        mode.data.prefs.angle = AngleMode::FourDir;
        assert_eq!(
            mode.resolve_angle(p1, pt(100.0, 10.0), false, false),
            pt(100.0, 0.0)
        );
        // Shift: 一時的に自由 → そのまま。
        assert_eq!(
            mode.resolve_angle(p1, pt(100.0, 10.0), false, true),
            pt(100.0, 10.0)
        );
        // 自由 + Shift → 一時的に 4 方向。
        mode.data.prefs.angle = AngleMode::Free;
        assert_eq!(
            mode.resolve_angle(p1, pt(100.0, 10.0), false, true),
            pt(100.0, 0.0)
        );
        assert_eq!(
            mode.resolve_angle(p1, pt(100.0, 10.0), false, false),
            pt(100.0, 10.0)
        );
        // スナップが効いているときは 4 方向を適用しない（既存仕様のまま）。
        mode.data.prefs.angle = AngleMode::FourDir;
        assert_eq!(
            mode.resolve_angle(p1, pt(100.0, 10.0), true, false),
            pt(100.0, 10.0)
        );
    }

    /// 決定（commit）はライブ反映済みの変更を残し、キャンセル（revert）だけが
    /// 編集開始時の状態へ戻すこと。
    #[test]
    fn commit_keeps_changes_and_revert_discards_them() {
        // 新規作成: キャンセルは追加したコマンドごと取り除く。
        let mut doc = Document::new("t");
        let mut mode = MeasureMode::default();
        mode.open_new(&mut doc, 0);
        assert_eq!(doc.commands.len(), 1);
        mode.mutate(&mut doc, |d| d.prefs.snap = false);
        assert!(!mode.data.prefs.snap);
        mode.revert(&mut doc);
        assert!(!mode.open);
        assert!(doc.commands.is_empty(), "新規分はキャンセルで消える");

        // 新規作成: 決定はコマンドと変更を残す。
        mode.open_new(&mut doc, 0);
        mode.mutate(&mut doc, |d| d.prefs.snap = false);
        mode.commit();
        assert!(!mode.open);
        assert_eq!(doc.commands.len(), 1);
        let Command::Measure { data } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert!(!data.prefs.snap, "決定した変更は残る");

        // 既存編集: キャンセルは元のデータへ戻す。
        let mut doc = Document::new("t");
        doc.push_command(Command::Measure {
            data: MeasureData::default(),
        });
        let mut mode = MeasureMode::default();
        mode.open_edit(&mut doc, 0, 0);
        mode.mutate(&mut doc, |d| d.prefs.snap = false);
        mode.revert(&mut doc);
        assert!(!mode.open);
        let Command::Measure { data } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert!(data.prefs.snap, "キャンセルで編集前の値に戻る");

        // 既存編集: 決定は変更を残す。
        let mut mode = MeasureMode::default();
        mode.open_edit(&mut doc, 0, 0);
        mode.mutate(&mut doc, |d| d.prefs.snap = false);
        mode.commit();
        let Command::Measure { data } = &doc.commands.get(0).expect("Measure のみ").command
        else {
            panic!("Measure のはず");
        };
        assert!(!data.prefs.snap, "決定した変更は残る");
    }
}
