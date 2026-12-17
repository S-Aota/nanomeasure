//! 測長コマンドのデータモデルとジオメトリ計算。
//!
//! コマンドには「ユーザーが指定した端点」だけを保存し、フィッティング結果と
//! 測定値（長さ）は `compute()` で適用のたびに再計算する。これにより履歴を
//! 別の画像へ適用すると、同じ設定のまま新しい画像に再フィッティングされる。
//!
//! このモジュールは egui に依存しない純粋ロジックのみ。

use std::collections::{HashMap, HashSet};
use std::ops::{Add, Div, Mul, Sub};

use serde::{Deserialize, Serialize};

use crate::frame::Scale;
use crate::gray::Gray16;
use crate::measure_fit::{self, FitRegion};
use crate::settings::format_length;

/// 画像 px 座標の点（小数可）。serde では `{"x": .., "y": ..}`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pt2 {
    pub x: f64,
    pub y: f64,
}

impl Pt2 {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// 単位ベクトル。零ベクトルなら x 軸方向を返す。
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len > 0.0 {
            self / len
        } else {
            Self::new(1.0, 0.0)
        }
    }

    /// 反時計回りに 90° 回転（y 下向きの画像座標では「左」を向く）。
    pub fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }
}

impl Add for Pt2 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y)
    }
}

impl Sub for Pt2 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f64> for Pt2 {
    type Output = Self;
    fn mul(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s)
    }
}

impl Div<f64> for Pt2 {
    type Output = Self;
    fn div(self, s: f64) -> Self {
        Self::new(self.x / s, self.y / s)
    }
}

/// 端点の自動フィッティングの方式。
/// 1=Off / 2=Gaussian / 3=GaussianCdf。ピークの符号は `FitSign` で別に持つ。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitMode {
    /// フィッティングなし。
    #[default]
    Off,
    /// ガウシアン分布でフィッティング（明暗の境界線の検出）。
    Gaussian,
    /// ガウス CDF（誤差関数）でフィッティング（明暗のステップの検出）。
    ///
    /// 旧バージョンの `derivative_gaussian`（微分してからガウシアンを
    /// フィッティング）を置き換えたもの。旧ファイルを開けるよう、serde の
    /// 読み込み時だけ旧名を別名として受け付ける（書き出しは新しい名前）。
    #[serde(alias = "derivative_gaussian")]
    GaussianCdf,
}

/// フィッティングの振幅符号制約（ガウシアン・ガウス CDF 共通）。
/// ガウス CDF では振幅 = ステップ高さなので、Positive が上るステップ、
/// Negative が下るステップに対応する。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitSign {
    /// 正負どちらのピーク/ステップにもフィットできる。
    #[default]
    Any,
    /// 正のピーク/上るステップ（振幅 > 0）のみ。
    Positive,
    /// 負のピーク/下るステップ（振幅 < 0）のみ。
    Negative,
}

impl FitSign {
    /// 符号選択ボタンの表示名。
    pub fn label(self) -> &'static str {
        match self {
            FitSign::Any => "auto",
            FitSign::Positive => "positive",
            FitSign::Negative => "negative",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AngleMode {
    /// 0/90/180/270° の 4 方向にスナップ。
    #[default]
    FourDir,
    /// 任意の角度。
    Free,
}

/// 複製した測長のグループの扱い（「複製」設定）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupMode {
    /// 複製ごとに新しいグループを作る。
    #[default]
    NewGroup,
    /// 複製元のグループのまま。
    Keep,
}

/// 検出領域の横長さ（平均方向）の範囲。UI のスライダーと、読み込み時の
/// 補正（[`MeasureData::sanitize`]）で共用する。
pub const FIT_WIDTH_MIN: u32 = 1;
pub const FIT_WIDTH_MAX: u32 = 20;
/// 検出領域の縦長さ（フィッティング方向）の範囲。UI と読み込み時の補正で共用する。
pub const FIT_LENGTH_MIN: u32 = 1;
pub const FIT_LENGTH_MAX: u32 = 100;

/// 1 端点ぶんのフィッティング設定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FitSettings {
    pub mode: FitMode,
    /// 振幅の符号制約。モード 2/3（ガウシアン・ガウス CDF）共通。
    #[serde(default)]
    pub sign: FitSign,
    /// 検出領域の横長さ（平均方向、ノイズ軽減）。UI の範囲は 1..=20。
    pub width_px: u32,
    /// 検出領域の縦長さ（フィッティング方向）。UI の範囲は 1..=100。
    pub length_px: u32,
}

impl Default for FitSettings {
    fn default() -> Self {
        Self {
            mode: FitMode::Off,
            sign: FitSign::Any,
            width_px: 11,
            length_px: 31,
        }
    }
}

impl FitSettings {
    /// UI の範囲外の値を丸める。外部で編集されたファイルを読んでも計算が
    /// 壊れないようにするため（幅 0 は平均で 0 除算になり、フィッティングが
    /// NaN でパニックする）。
    pub fn sanitize(&mut self) {
        self.width_px = self.width_px.clamp(FIT_WIDTH_MIN, FIT_WIDTH_MAX);
        self.length_px = self.length_px.clamp(FIT_LENGTH_MIN, FIT_LENGTH_MAX);
    }
}

/// 測定結果をまとめるグループ。1 グループには 1 種類の測定だけが入る。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeasureGroup {
    pub id: u64,
    pub name: String,
    /// グループに入る測定の種類。旧データ（キーなし）は None → Distance 扱い。
    #[serde(default)]
    pub kind: Option<ToolKind>,
}

impl MeasureGroup {
    /// グループの測定種類。旧データのグループは二点間測長として扱う。
    pub fn kind(&self) -> ToolKind {
        self.kind.unwrap_or(ToolKind::Distance)
    }
}

/// 測長モードの設定。既定は角度 4 方向・スナップ on・複製そのまま。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeasurePreferences {
    pub angle: AngleMode,
    /// スナップの既定は on。キーを欠く古い/手編集のデータも on で読む。
    #[serde(default = "default_snap")]
    pub snap: bool,
    /// 複製（Array・Ctrl+クリック）した測長の入れ先グループ。
    /// 既定は「そのまま」（複製元のグループ）。
    #[serde(default = "default_duplicate_mode")]
    pub duplicate: GroupMode,
}

/// スナップ設定の既定値（on）。
fn default_snap() -> bool {
    true
}

/// 複製設定の既定値（そのまま）。
fn default_duplicate_mode() -> GroupMode {
    GroupMode::Keep
}

impl Default for MeasurePreferences {
    fn default() -> Self {
        Self {
            angle: AngleMode::FourDir,
            snap: true,
            duplicate: GroupMode::Keep,
        }
    }
}

/// 測長コマンドに保存されるツール 1 つ。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MeasureTool {
    /// 二点間測長（赤矢印）。p1/p2 はユーザー指定点（フィッティング前）。
    /// フィッティング設定は測長ごとに保持する（作成時にパネルの
    /// 設定をコピーしたもの。`default` は旧形式のデータを読むため）。
    Distance {
        id: u64,
        p1: Pt2,
        p2: Pt2,
        group: u64,
        #[serde(default)]
        fit1: FitSettings,
        #[serde(default)]
        fit2: FitSettings,
    },
    /// 境界線（線分、紫）。測定値は長さ。結果リストに出る。
    /// フィッティング設定は測長ごとに保持する。
    Boundary {
        id: u64,
        p1: Pt2,
        p2: Pt2,
        group: u64,
        #[serde(default)]
        fit: FitSettings,
    },
    /// オフセット線。境界線を法線方向へずらした補助線（無限直線、紫）。
    /// `distance` は符号付き px。法線 = 境界線方向を +90° 回転した側が正。
    Offset { id: u64, source: u64, distance: f64 },
    /// 角度測定（3 点クリック。p2 が共有頂点、直線 p1→p2 と p2→p3 のなす角）。
    /// スナップ・端点フィッティングは適用しない（クリック座標のまま）。
    Angle {
        id: u64,
        p1: Pt2,
        p2: Pt2,
        p3: Pt2,
        group: u64,
    },
}

impl MeasureTool {
    pub fn id(&self) -> u64 {
        match self {
            Self::Distance { id, .. }
            | Self::Boundary { id, .. }
            | Self::Offset { id, .. }
            | Self::Angle { id, .. } => *id,
        }
    }

    /// 測定結果リストに出るツールか。境界線・オフセット線は補助線扱いなので
    /// 出さない（二点間測長と角度のみ）。
    pub fn is_measurement(&self) -> bool {
        matches!(self, Self::Distance { .. } | Self::Angle { .. })
    }

    /// 所属グループの id。グループに入らない補助線は None。
    pub fn group(&self) -> Option<u64> {
        match self {
            Self::Distance { group, .. }
            | Self::Boundary { group, .. }
            | Self::Angle { group, .. } => Some(*group),
            Self::Offset { .. } => None,
        }
    }

    /// 結果リストに出る測定の種類（二点間測長 / 角度）。補助線は二点間測長扱い。
    pub fn display_kind(&self) -> ToolKind {
        match self {
            Self::Angle { .. } => ToolKind::Angle,
            _ => ToolKind::Distance,
        }
    }

    /// 所属グループを書き換える（グループ結合用）。補助線は何もしない。
    pub fn set_group(&mut self, gid: u64) {
        match self {
            Self::Distance { group, .. }
            | Self::Boundary { group, .. }
            | Self::Angle { group, .. } => *group = gid,
            Self::Offset { .. } => {}
        }
    }
}

/// 測長コマンドのデータ全体。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeasureData {
    pub prefs: MeasurePreferences,
    pub groups: Vec<MeasureGroup>,
    /// 結果リストでチェックされているグループ。None = "new group" 行がチェック。
    pub active_group: Option<u64>,
    /// 二点間測長の端点 1 / 端点 2 のフィッティング設定（別々に持つ）。
    pub dist_fit1: FitSettings,
    pub dist_fit2: FitSettings,
    /// 端点 2 のフィッティング設定を端点 1 と連動させる。
    /// true なら dist_fit2 は dist_fit1 のコピーに追従し、個別編集は不可。
    #[serde(default)]
    pub link_fit: bool,
    /// 境界線のフィッティング設定（端点 1 のみ使用）。
    pub boundary_fit: FitSettings,
    pub tools: Vec<MeasureTool>,
}

impl Default for MeasureData {
    fn default() -> Self {
        Self {
            prefs: MeasurePreferences::default(),
            groups: Vec::new(),
            active_group: None,
            dist_fit1: FitSettings::default(),
            dist_fit2: FitSettings::default(),
            link_fit: true,
            boundary_fit: FitSettings::default(),
            tools: Vec::new(),
        }
    }
}

impl MeasureData {
    /// 未使用の最小 ID。
    pub fn next_id(&self) -> u64 {
        self.tools.iter().map(|t| t.id()).max().unwrap_or(0) + 1
    }

    /// `gid` のグループがまだ存在するか。
    pub fn has_group(&self, gid: u64) -> bool {
        self.groups.iter().any(|g| g.id == gid)
    }

    /// 読み込んだデータを実行できる状態に整える。
    ///
    /// - フィッティング設定の領域サイズを UI の範囲へ丸める。
    /// - グループ id の重複を落とし、存在しないグループを指す参照
    ///   （`active_group` と二点間測長・角度の `group`）を直す。
    ///   補助線（`Boundary`）の `group` は使わない値（0 固定）なので触らない。
    /// - 選んでいたグループが無くなっていれば "new group" に戻す。
    ///
    /// 外部で手編集されたファイルを読んでも、計算や描画が壊れないようにする。
    pub fn sanitize(&mut self) {
        self.dist_fit1.sanitize();
        self.dist_fit2.sanitize();
        self.boundary_fit.sanitize();
        for tool in &mut self.tools {
            match tool {
                MeasureTool::Distance { fit1, fit2, .. } => {
                    fit1.sanitize();
                    fit2.sanitize();
                }
                MeasureTool::Boundary { fit, .. } => fit.sanitize(),
                MeasureTool::Offset { .. } | MeasureTool::Angle { .. } => {}
            }
        }
        self.sanitize_groups();
    }

    /// グループ id の重複を落とし、測定ツールのグループ参照を既存の
    /// グループへ向け直す。欠番の参照は、欠番 id ごとに 1 つ作った
    /// グループへまとめ直す（元の分け方をなるべく保つ）。
    fn sanitize_groups(&mut self) {
        let mut seen = HashSet::new();
        self.groups.retain(|g| seen.insert(g.id));
        let mut repairs: HashMap<u64, u64> = HashMap::new();
        for i in 0..self.tools.len() {
            if !self.tools[i].is_measurement() {
                continue;
            }
            let Some(gid) = self.tools[i].group() else {
                continue;
            };
            if self.has_group(gid) {
                continue;
            }
            let kind = match &self.tools[i] {
                MeasureTool::Angle { .. } => ToolKind::Angle,
                _ => ToolKind::Distance,
            };
            let new_id = match repairs.get(&gid) {
                Some(&id) => id,
                None => {
                    let id = self.push_group(kind, false);
                    repairs.insert(gid, id);
                    id
                }
            };
            self.tools[i].set_group(new_id);
        }
        if let Some(gid) = self.active_group
            && !self.has_group(gid)
        {
            self.active_group = None;
        }
    }

    /// 新しい測定の入れ先グループ。
    ///
    /// - 結果リストでグループが選ばれていれば、同じ種類のときはそのグループへ
    ///   入れる（設定「新規測長: そのまま」相当の挙動。設定自体は廃止した）。
    /// - "new group" が選ばれていれば測定ごとに "group N" を生成してそこへ入れ、
    ///   結果リストの選択は "new group" のままにする（作成したグループは
    ///   自動では選ばない）。
    /// - 選ばれているグループが別の種類なら、1 グループ 1 種類の規則により
    ///   新しいグループを作り、そちらを選ぶ（以後そのグループへ入る）。
    pub fn group_for_new_measurement(&mut self, kind: ToolKind) -> u64 {
        match self.active_group {
            Some(gid)
                if self.has_group(gid)
                    && self.groups.iter().any(|g| g.id == gid && g.kind() == kind) =>
            {
                gid
            }
            Some(_) => self.push_group(kind, true),
            None => self.push_group(kind, false),
        }
    }

    /// "group N" を末尾に作って id を返す。`select` が true なら結果リストの
    /// 選択をそのグループへ移す。
    fn push_group(&mut self, kind: ToolKind, select: bool) -> u64 {
        let id = self.next_group_id();
        let name = next_group_name(&self.groups);
        self.groups.push(MeasureGroup {
            id,
            name,
            kind: Some(kind),
        });
        if select {
            self.active_group = Some(id);
        }
        id
    }

    /// 空のグループを末尾に作り、結果リストの選択をそのグループへ移す。
    /// 結果リストの "new group" をダブルクリックして、先に名前を決めるときに使う。
    pub fn create_group(&mut self, kind: ToolKind) -> u64 {
        self.push_group(kind, true)
    }

    /// 複製した測長の入れ先グループ。「そのまま」なら複製元のグループ、
    /// 「グループを追加」なら測長ごとに新しいグループ（結果リストの
    /// アクティブグループのラジオ選択は変えない）。新しいグループの種類は
    /// 複製元のグループと同じにする（1 グループ 1 種類の規則を守る）。
    pub fn group_for_duplicate(&mut self, source_group: u64) -> u64 {
        match self.prefs.duplicate {
            GroupMode::Keep => source_group,
            GroupMode::NewGroup => {
                let id = self.next_group_id();
                let name = next_group_name(&self.groups);
                let kind = self
                    .groups
                    .iter()
                    .find(|g| g.id == source_group)
                    .map(|g| g.kind())
                    .unwrap_or(ToolKind::Distance);
                self.groups.push(MeasureGroup {
                    id,
                    name,
                    kind: Some(kind),
                });
                id
            }
        }
    }

    /// グループを結果リストの並びで上下に動かす。
    pub fn move_group(&mut self, gid: u64, delta: isize) {
        let Some(i) = self.groups.iter().position(|g| g.id == gid) else {
            return;
        };
        let j = i as isize + delta.signum();
        if j >= 0 && (j as usize) < self.groups.len() {
            self.groups.swap(i, j as usize);
        }
    }

    /// src グループのツールを dst グループの末尾（最後の dst ツールの直後）
    /// へ元の順のまま移し、src グループを削除する。同種グループ間のみ
    /// （UI 側でも同種だけを候補に出すが、データ層でも不変条件を守る）。
    pub fn merge_group(&mut self, src: u64, dst: u64) {
        if src == dst || !self.has_group(src) || !self.has_group(dst) {
            return;
        }
        let (Some(s), Some(d)) = (
            self.groups.iter().find(|g| g.id == src),
            self.groups.iter().find(|g| g.id == dst),
        ) else {
            return;
        };
        if s.kind() != d.kind() {
            return;
        }
        // src のツールを取り出す。
        let mut src_tools: Vec<MeasureTool> = Vec::new();
        self.tools.retain(|t| {
            if t.group() == Some(src) {
                src_tools.push(t.clone());
                false
            } else {
                true
            }
        });
        // dst の最後のツールの直後に挿入し、グループを書き換える。
        let pos = self
            .tools
            .iter()
            .rposition(|t| t.group() == Some(dst))
            .map(|i| i + 1)
            .unwrap_or(self.tools.len());
        for (k, mut t) in src_tools.into_iter().enumerate() {
            t.set_group(dst);
            self.tools.insert(pos + k, t);
        }
        self.groups.retain(|g| g.id != src);
        if self.active_group == Some(src) {
            self.active_group = Some(dst);
        }
    }

    fn next_group_id(&self) -> u64 {
        self.groups.iter().map(|g| g.id).max().unwrap_or(0) + 1
    }

    /// グループ内の、結果リストに出す測定ツール（二点間測長・角度）を
    /// ツール順に並べた ID 列。
    pub fn group_tools(&self, gid: u64) -> Vec<u64> {
        self.tools
            .iter()
            .filter(|t| t.is_measurement() && t.group() == Some(gid))
            .map(|t| t.id())
            .collect()
    }

    /// スナップ対象の無限直線（境界線の延長とオフセット線の計算結果）。
    pub fn snap_lines_from(&self, computed: &ComputedMeasure) -> Vec<SnapLine> {
        let mut lines = Vec::new();
        for t in &computed.tools {
            match self.tool_by_id(t.id) {
                Some(MeasureTool::Boundary { .. } | MeasureTool::Offset { .. }) => {
                    lines.push(SnapLine::from_points(t.p1, t.p2));
                }
                _ => {}
            }
        }
        lines
    }

    pub fn tool_by_id(&self, id: u64) -> Option<&MeasureTool> {
        self.tools.iter().find(|t| t.id() == id)
    }

    /// フィッティング結果と測定値を計算する。呼び出し側がキャッシュする
    /// （確定済みの測長は Document の段、編集中は MeasureMode のセッション）。
    pub fn compute(&self, img: &Gray16, scale: Option<Scale>) -> ComputedMeasure {
        self.compute_impl(img, scale, true)
    }

    /// ドラッグ移動中など、プレビュー用にフィッティングを再計算しない版。
    pub fn compute_without_fit(&self, img: &Gray16, scale: Option<Scale>) -> ComputedMeasure {
        self.compute_impl(img, scale, false)
    }

    fn compute_impl(&self, img: &Gray16, scale: Option<Scale>, fit: bool) -> ComputedMeasure {
        let mut tools = Vec::new();
        for tool in &self.tools {
            if let Some(c) = self.compute_tool(tool, img, scale, fit) {
                tools.push(c);
            }
        }
        // 表示番号: 結果リストと同じ並び（グループ順 → グループ内のツール順）で
        // 種類ごとに #1 から通しに振る（二点間測長と角度で番号を共用しない）。
        // 対象は二点間測長と角度。
        let mut numbers = HashMap::new();
        let mut next = HashMap::new();
        for g in &self.groups {
            for id in self.group_tools(g.id) {
                let kind = self
                    .tool_by_id(id)
                    .map(|t| t.display_kind())
                    .unwrap_or(ToolKind::Distance);
                let n = next.entry(kind).or_insert(0usize);
                *n += 1;
                numbers.insert(id, *n);
            }
        }
        ComputedMeasure { tools, numbers }
    }

    fn compute_tool(
        &self,
        tool: &MeasureTool,
        img: &Gray16,
        _scale: Option<Scale>,
        fit: bool,
    ) -> Option<ComputedTool> {
        match tool {
            MeasureTool::Distance {
                id,
                p1,
                p2,
                group,
                fit1,
                fit2,
            } => {
                let dir = (*p2 - *p1).normalize();
                // 端点 2 はフィット方向を反転し、符号付きフィッティングの
                // 向きが両端点で線分に対して同じ側（内側 = 相手の端点方向）
                // になるようにする。端点 1 は dir（p1 → p2）で内側を向くが、
                // 端点 2 は dir のままだと外側を向いてしまう。
                let p1_fit = if fit {
                    fit_endpoint(*p1, dir, *fit1, img, true)
                } else {
                    *p1
                };
                let p2_fit = if fit {
                    fit_endpoint(*p2, dir * -1.0, *fit2, img, true)
                } else {
                    *p2
                };
                // 領域枠は最初に与えた端点位置を中心に固定し、
                // フィッティングで検出位置が動いても追従させない。
                // モード 1（フィッティングなし）でも表示し、色で設定がわかる。
                let regions = [
                    FitRegion::new(*p1, dir, *fit1),
                    FitRegion::new(*p2, dir * -1.0, *fit2),
                ]
                .to_vec();
                Some(ComputedTool {
                    id: *id,
                    kind: ToolKind::Distance,
                    p1: p1_fit,
                    p2: p2_fit,
                    length_px: Some((p2_fit - p1_fit).length()),
                    group: Some(*group),
                    distance_px: None,
                    source: None,
                    angle_deg: None,
                    p3: None,
                    fit_regions: regions,
                })
            }
            MeasureTool::Boundary {
                id,
                p1,
                p2,
                group,
                fit: boundary_fit,
            } => {
                let dir = (*p2 - *p1).normalize();
                let half = (*p2 - *p1).length() * 0.5;
                // 領域枠はユーザー入力の線分の中点を中心に固定（表示のみ。
                // モード 2/3 でも同じ位置）。フィッティングで動かない。
                let region = FitRegion::new((*p1 + *p2) * 0.5, dir.perp(), *boundary_fit);
                if boundary_fit.mode == FitMode::Off || !fit {
                    // モード 1（またはプレビュー）: ユーザー指定の二点間のまま。
                    return Some(ComputedTool {
                        id: *id,
                        kind: ToolKind::Boundary,
                        p1: *p1,
                        p2: *p2,
                        length_px: Some(half * 2.0),
                        group: Some(*group),
                        distance_px: None,
                        source: None,
                        angle_deg: None,
                        p3: None,
                        fit_regions: vec![region],
                    });
                }
                // モード 2/3: 線分の中点でフィッティングし、検出位置へ
                // 線全体を垂直方向に平行移動する（長さ・方向はユーザー入力のまま）。
                let center = fit_endpoint((*p1 + *p2) * 0.5, dir, *boundary_fit, img, false);
                Some(ComputedTool {
                    id: *id,
                    kind: ToolKind::Boundary,
                    p1: center - dir * half,
                    p2: center + dir * half,
                    length_px: Some(half * 2.0),
                    group: Some(*group),
                    distance_px: None,
                    source: None,
                    angle_deg: None,
                    p3: None,
                    fit_regions: vec![region],
                })
            }
            MeasureTool::Offset {
                id,
                source,
                distance,
            } => {
                // 元の境界線を法線方向へずらした、同じ長さの線分。
                let src = self.compute_tool(self.tool_by_id(*source)?, img, _scale, fit)?;
                let n = (src.p2 - src.p1).normalize().perp();
                Some(ComputedTool {
                    id: *id,
                    kind: ToolKind::Offset,
                    p1: src.p1 + n * *distance,
                    p2: src.p2 + n * *distance,
                    length_px: None,
                    group: None,
                    distance_px: Some(*distance),
                    source: Some(*source),
                    angle_deg: None,
                    p3: None,
                    fit_regions: Vec::new(),
                })
            }
            MeasureTool::Angle {
                id,
                p1,
                p2,
                p3,
                group,
            } => {
                // スナップ・フィッティングは適用しない（クリック座標のまま）。
                Some(ComputedTool {
                    id: *id,
                    kind: ToolKind::Angle,
                    p1: *p1,
                    p2: *p2,
                    length_px: None,
                    group: Some(*group),
                    distance_px: None,
                    source: None,
                    angle_deg: angle_deg_between(*p1, *p2, *p3),
                    p3: Some(*p3),
                    fit_regions: Vec::new(),
                })
            }
        }
    }
}

/// 端点のフィッティング。`dir` はツールの線方向。失敗時は元の点。
///
/// - 二点間測長（`fit_along_dir` = true）: フィット方向 = 線方向、
///   平均方向 = 垂直（仕様どおり横 = 平均 = 線に垂直）。向きは
///   呼び出し側が符号制約の向きを考えて与える。
/// - 境界線モード 2/3（`fit_along_dir` = false）: 平均方向 = 線方向
///   （仕様どおり二点目方向が平均を取る方向）、フィット方向 = その垂直。
fn fit_endpoint(
    center: Pt2,
    dir: Pt2,
    settings: FitSettings,
    img: &Gray16,
    fit_along_dir: bool,
) -> Pt2 {
    if settings.mode == FitMode::Off {
        return center;
    }
    let fit_axis = if fit_along_dir { dir } else { dir.perp() };
    let region = FitRegion::new(center, fit_axis, settings);
    measure_fit::fit_endpoint(img, &region).unwrap_or(center)
}

/// ツールの種類（計算結果側。描画の色・形の切り替えに使う）。
/// グループの測定種類としても共用する（グループに入るのは
/// Distance / Angle のみ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Distance,
    Angle,
    Boundary,
    Offset,
}

/// フィッティング適用後の表示ジオメトリ。値は保存されず毎回再計算される。
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedTool {
    pub id: u64,
    pub kind: ToolKind,
    pub p1: Pt2,
    pub p2: Pt2,
    /// Distance / Boundary のみ。フィッティング後の長さ（px）。
    pub length_px: Option<f64>,
    pub group: Option<u64>,
    /// オフセット線の符号付きオフセット距離（px）。
    pub distance_px: Option<f64>,
    /// Offset のみ。元の境界線の id（関係を示す矢印の描画に使う）。
    pub source: Option<u64>,
    /// Angle のみ。なす角（°）。
    pub angle_deg: Option<f64>,
    /// Angle のみ。3 点目（p2 が共有頂点）。
    pub p3: Option<Pt2>,
    /// フィッティング領域の枠（オーバーレイ描画用）。Off なら空。
    pub fit_regions: Vec<FitRegion>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComputedMeasure {
    pub tools: Vec<ComputedTool>,
    /// 表示番号（結果リスト・画像ラベル共通）。二点間測長と角度にのみ
    /// グループ順の通し番号が入る（種類ごとに別々に #1 から）。補助線には
    /// 番号が無い。
    pub numbers: HashMap<u64, usize>,
}

impl ComputedMeasure {
    pub fn by_id(&self, id: u64) -> Option<&ComputedTool> {
        self.tools.iter().find(|t| t.id == id)
    }

    /// ツールの表示番号（結果リストの並びと同じ）。補助線は None。
    pub fn number(&self, id: u64) -> Option<usize> {
        self.numbers.get(&id).copied()
    }
}

impl ComputedTool {
    /// 一覧の並べ替えなどの基準になる代表座標。二点間測長では
    /// p1/p2 の中点。測長の種類が増えたらここに対応を足す。
    pub fn anchor_point(&self) -> Option<Pt2> {
        match self.kind {
            ToolKind::Distance | ToolKind::Boundary => Some((self.p1 + self.p2) * 0.5),
            ToolKind::Angle => Some(self.p2),
            ToolKind::Offset => None,
        }
    }
}

/// スナップに使う無限直線（単位方向つき）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapLine {
    pub origin: Pt2,
    pub dir: Pt2,
}

impl SnapLine {
    pub fn from_points(p1: Pt2, p2: Pt2) -> Self {
        Self {
            origin: p1,
            dir: (p2 - p1).normalize(),
        }
    }

    /// 点から直線までの距離。
    pub fn distance_to(&self, p: Pt2) -> f64 {
        let v = p - self.origin;
        (self.dir.x * v.y - self.dir.y * v.x).abs()
    }

    /// 直線上の最近点（射影）。
    pub fn project(&self, p: Pt2) -> Pt2 {
        let v = p - self.origin;
        let t = self.dir.x * v.x + self.dir.y * v.y;
        self.origin + self.dir * t
    }
}

/// 二点間測長の端点 2 を置くときのスナップ計算。
///
/// `p1` / `p1_line` は端点 1 とそのスナップ先（既に配置済み）。
/// `cursor` は端点 2 のユーザー入力位置。`lines` はスナップ候補の直線。
/// しきい値は画像 px。
pub fn snap_distance(
    p1: Pt2,
    p1_line: Option<&SnapLine>,
    cursor: Pt2,
    lines: &[SnapLine],
    threshold: f64,
) -> (Pt2, Pt2) {
    // カーソルに最も近い直線を選ぶ。
    let nearest = lines
        .iter()
        .filter(|l| l.distance_to(cursor) <= threshold)
        .min_by(|a, b| {
            a.distance_to(cursor)
                .partial_cmp(&b.distance_to(cursor))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

    match (p1_line, nearest) {
        // 両方スナップ（同一の直線でも可）: 各端点をそれぞれの直線上の
        // ユーザー入力位置に最も近い点へ固定する。
        (Some(l1), Some(l2)) => (l1.project(p1), l2.project(cursor)),
        // 片方のみ（端点 2 がスナップ）: 測長線が補助線と直交するように、
        // 端点 2 は端点 1 から直線へ下ろした垂線の足にする。
        (None, Some(l2)) => (p1, l2.project(p1)),
        // 片方のみ（端点 1 がスナップ中）: 端点 1 は直線上に固定しつつ、
        // 線方向には端点 2 に合わせて垂線の足へ追従する。
        (Some(l1), None) => (l1.project(cursor), cursor),
        (None, None) => (p1, cursor),
    }
}

/// 角度 4 方向スナップ。`p1` を固定し、カーソル方向を最も近い
/// 0/90/180/270° に丸めて、その直線へ射影した点を返す。
pub fn snap_angle_four(p1: Pt2, cursor: Pt2) -> Pt2 {
    let v = cursor - p1;
    if v.length() < 1e-9 {
        return cursor;
    }
    let angle =
        (v.y.atan2(v.x) / std::f64::consts::FRAC_PI_2).round() * std::f64::consts::FRAC_PI_2;
    let dir = Pt2::new(angle.cos(), angle.sin());
    let t = dir.x * v.x + dir.y * v.y;
    p1 + dir * t
}

/// 角度測定（3 点クリック）のなす角。`vertex` を共有頂点とする
/// 2 直線 (p1→vertex, p3→vertex) の小さい方の角を 0..=180° で返す。
/// どちらかの脚が退化（長さ < 1e-9 px）なら None。
/// `|cross|` を取るため p1 / p3 を入れ替えても同じ値になる。
pub fn angle_deg_between(p1: Pt2, vertex: Pt2, p3: Pt2) -> Option<f64> {
    let v1 = p1 - vertex;
    let v2 = p3 - vertex;
    if v1.length() < 1e-9 || v2.length() < 1e-9 {
        return None;
    }
    let dot = v1.x * v2.x + v1.y * v2.y;
    let cross = v1.x * v2.y - v1.y * v2.x;
    Some(cross.abs().atan2(dot).to_degrees())
}

/// 既存の "group N" と重ならない最小の N で "group N" を作る。
pub fn next_group_name(groups: &[MeasureGroup]) -> String {
    let taken: HashSet<u64> = groups
        .iter()
        .filter_map(|g| g.name.strip_prefix("group ")?.trim().parse().ok())
        .collect();
    let n = (1u64..).find(|n| !taken.contains(n)).unwrap_or(1);
    format!("group {n}")
}

/// 測定値の表示。スケールがあれば実寸、なければ px。
/// `digits` は小数点以下桁数（表示専用。保存には使わない）。
pub fn format_measurement(px: f64, scale: Option<Scale>, digits: u8) -> String {
    match scale {
        Some(scale) => format!(
            "{} {}",
            format_length(px * scale.per_px(), digits),
            scale.unit.label()
        ),
        None => format!("{} px", format_length(px, digits)),
    }
}

/// 角度値の表示。無次元なのでスケール換算はしない。
/// `digits` は小数点以下桁数（format_length と同じ丸め）。
pub fn format_angle(deg: f64, digits: u8) -> String {
    format!("{}°", format_length(deg, digits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> Pt2 {
        Pt2::new(x, y)
    }

    #[test]
    fn snap_line_distance_and_projection() {
        // 水平線 y = 10。
        let line = SnapLine::from_points(pt(0.0, 10.0), pt(100.0, 10.0));
        assert!((line.distance_to(pt(50.0, 14.0)) - 4.0).abs() < 1e-9);
        let p = line.project(pt(50.0, 14.0));
        assert!((p.x - 50.0).abs() < 1e-9);
        assert!((p.y - 10.0).abs() < 1e-9);
    }

    #[test]
    fn snap_none_when_far_away() {
        let lines = [SnapLine::from_points(pt(0.0, 0.0), pt(100.0, 0.0))];
        let (p1, p2) = snap_distance(pt(0.0, 50.0), None, pt(100.0, 50.0), &lines, 10.0);
        assert_eq!(p1, pt(0.0, 50.0));
        assert_eq!(p2, pt(100.0, 50.0));
    }

    #[test]
    fn snap_both_endpoints_even_same_line() {
        // 同一の水平線に両端点がスナップ: それぞれ射影位置に固定。
        let line = SnapLine::from_points(pt(0.0, 0.0), pt(100.0, 0.0));
        let (p1, p2) = snap_distance(pt(10.0, 2.0), Some(&line), pt(80.0, 3.0), &[line], 10.0);
        assert_eq!(p1, pt(10.0, 0.0));
        assert_eq!(p2, pt(80.0, 0.0));
    }

    #[test]
    fn snap_only_p2_uses_perpendicular_foot() {
        // 端点 2 だけが水平線にスナップ → 端点 1 から垂線の足。
        let line = SnapLine::from_points(pt(0.0, 0.0), pt(100.0, 0.0));
        let (p1, p2) = snap_distance(pt(40.0, 60.0), None, pt(80.0, 2.0), &[line], 10.0);
        assert_eq!(p1, pt(40.0, 60.0));
        assert_eq!(p2, pt(40.0, 0.0), "垂線の足。カーソルの x は無視される");
    }

    #[test]
    fn snap_only_p1_follows_cursor_foot() {
        // 端点 1 がスナップ中でカーソルは線から離れた → 端点 1 が垂線の足へ追従。
        let line = SnapLine::from_points(pt(0.0, 0.0), pt(100.0, 0.0));
        let (p1, p2) = snap_distance(pt(10.0, 0.0), Some(&line), pt(70.0, 40.0), &[line], 10.0);
        assert_eq!(p1, pt(70.0, 0.0));
        assert_eq!(p2, pt(70.0, 40.0));
    }

    #[test]
    fn angle_four_snaps_each_quadrant() {
        let origin = pt(50.0, 50.0);
        let close = |a: Pt2, b: Pt2| (a - b).length() < 1e-9;
        // 右・下・左・上の各方向（少しずらした入力）。
        assert!(close(
            snap_angle_four(origin, pt(120.0, 58.0)),
            pt(120.0, 50.0)
        ));
        assert!(close(
            snap_angle_four(origin, pt(44.0, 130.0)),
            pt(50.0, 130.0)
        ));
        assert!(close(
            snap_angle_four(origin, pt(-20.0, 46.0)),
            pt(-20.0, 50.0)
        ));
        assert!(close(
            snap_angle_four(origin, pt(56.0, -30.0)),
            pt(50.0, -30.0)
        ));
    }

    #[test]
    fn next_group_name_skips_taken() {
        let groups = |names: &[&str]| {
            names
                .iter()
                .enumerate()
                .map(|(i, n)| MeasureGroup {
                    id: i as u64,
                    name: n.to_string(),
                    kind: None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(next_group_name(&[]), "group 1");
        assert_eq!(next_group_name(&groups(&["group 1"])), "group 2");
        assert_eq!(
            next_group_name(&groups(&["group 1", "group 2", "好きな名前"])),
            "group 3"
        );
    }

    /// "new group" が選ばれていれば、測長ごとに新しいグループを作り、
    /// 結果リストの選択は "new group" のまま（作成したグループは選ばない）。
    /// グループが選ばれていれば、そのグループへ入れたまま選択も変えない。
    #[test]
    fn new_group_row_stays_active_and_creates_a_group_per_measurement() {
        let mut data = MeasureData::default();
        assert_eq!(data.active_group, None, "初期状態は new group");
        let g1 = data.group_for_new_measurement(ToolKind::Distance);
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.groups[0].name, "group 1");
        assert_eq!(data.active_group, None, "作成したグループは選ばない");
        let g2 = data.group_for_new_measurement(ToolKind::Distance);
        assert_ne!(g1, g2, "測長ごとに新しいグループ");
        assert_eq!(data.active_group, None);
        // グループを選んであれば、そのグループへ入れたまま選択も変えない。
        data.active_group = Some(g2);
        assert_eq!(data.group_for_new_measurement(ToolKind::Distance), g2);
        assert_eq!(data.active_group, Some(g2));
    }

    /// "new group" のダブルクリック相当: 空のグループを作って選択する。
    #[test]
    fn create_group_adds_and_selects_a_new_group() {
        let mut data = MeasureData::default();
        let g1 = data.create_group(ToolKind::Distance);
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.groups[0].name, "group 1");
        assert_eq!(data.groups[0].kind(), ToolKind::Distance);
        assert_eq!(data.active_group, Some(g1), "作成したグループを選ぶ");
        assert!(data.group_tools(g1).is_empty(), "空のグループ");

        let g2 = data.create_group(ToolKind::Angle);
        assert_ne!(g1, g2);
        assert_eq!(data.groups.len(), 2);
        assert_eq!(data.groups[1].name, "group 2");
        assert_eq!(data.groups[1].kind(), ToolKind::Angle);
        assert_eq!(data.active_group, Some(g2));
    }

    /// 複製設定: 「そのまま」は複製元のグループ、「グループを追加」は
    /// 測長ごとに新グループ（アクティブグループの選択は変えない）。
    #[test]
    fn duplicate_group_mode() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.active_group = None;
        // 既定（そのまま）: 複製元のグループへ。
        assert_eq!(data.group_for_duplicate(g), g);
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.active_group, None, "アクティブグループは変わらない");
        // グループを追加: 測長ごとに新しいグループ。
        data.prefs.duplicate = GroupMode::NewGroup;
        let g2 = data.group_for_duplicate(g);
        assert_ne!(g2, g);
        let g3 = data.group_for_duplicate(g);
        assert_ne!(g2, g3, "複製ごとに別のグループ");
        assert_eq!(data.groups.len(), 3);
        assert_eq!(data.active_group, None, "アクティブグループは変わらない");
    }

    /// 表示番号はグループごとに振り直さず、グループ順の通し番号になること。
    #[test]
    fn compute_numbers_increment_across_groups() {
        let fit = FitSettings::default();
        let mut data = MeasureData::default();
        let g1 = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: Pt2::new(0.0, 0.0),
            p2: Pt2::new(10.0, 0.0),
            group: g1,
            fit1: fit,
            fit2: fit,
        });
        data.tools.push(MeasureTool::Distance {
            id: 2,
            p1: Pt2::new(0.0, 10.0),
            p2: Pt2::new(10.0, 10.0),
            group: g1,
            fit1: fit,
            fit2: fit,
        });
        // 2 つ目のグループを作って測長を追加（"new group" のままなので
        // 次の測長は新しいグループへ入る）。
        assert_eq!(data.active_group, None);
        let g2 = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 3,
            p1: Pt2::new(0.0, 20.0),
            p2: Pt2::new(10.0, 20.0),
            group: g2,
            fit1: fit,
            fit2: fit,
        });
        let c = data.compute(&Gray16::black(100, 100), None);
        assert_eq!(c.number(1), Some(1));
        assert_eq!(c.number(2), Some(2));
        assert_eq!(c.number(3), Some(3), "グループをまたいで通し番号");
    }

    /// 番号は二点間測長と角度で別々に振ること（同じ番号を共用しない）。
    #[test]
    fn compute_numbers_are_per_kind() {
        let fit = FitSettings::default();
        let mut data = MeasureData::default();
        let gd1 = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: Pt2::new(0.0, 0.0),
            p2: Pt2::new(10.0, 0.0),
            group: gd1,
            fit1: fit,
            fit2: fit,
        });
        let ga = data.group_for_new_measurement(ToolKind::Angle);
        data.tools.push(MeasureTool::Angle {
            id: 2,
            p1: Pt2::new(10.0, 0.0),
            p2: Pt2::new(0.0, 0.0),
            p3: Pt2::new(0.0, 10.0),
            group: ga,
        });
        let gd2 = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 3,
            p1: Pt2::new(0.0, 20.0),
            p2: Pt2::new(10.0, 20.0),
            group: gd2,
            fit1: fit,
            fit2: fit,
        });
        let c = data.compute(&Gray16::black(100, 100), None);
        assert_eq!(c.number(1), Some(1), "測長の 1 個目は #1");
        assert_eq!(
            c.number(2),
            Some(1),
            "角度の 1 個目は #1（測長と共用しない）"
        );
        assert_eq!(
            c.number(3),
            Some(2),
            "測長は角度グループをまたいで通し（#2）"
        );
    }

    /// 「グループを追加」で複製した角度のグループは角度グループになること。
    #[test]
    fn duplicate_new_group_keeps_source_kind() {
        let mut data = MeasureData::default();
        let ga = data.group_for_new_measurement(ToolKind::Angle);
        data.prefs.duplicate = GroupMode::NewGroup;
        let gid = data.group_for_duplicate(ga);
        assert_eq!(
            data.groups.iter().find(|g| g.id == gid).unwrap().kind(),
            ToolKind::Angle
        );
    }

    /// 旧形式のデータ（`output_path` 付き。廃止した `new_measure` も含む）でも
    /// 未知キーとして無視され読めること。
    #[test]
    fn measure_data_with_legacy_output_path_still_loads() {
        let json = r#"{
            "prefs": {"angle": "four_dir", "snap": false, "new_measure": "new_group"},
            "groups": [],
            "active_group": null,
            "dist_fit1": {"mode": "off", "width_px": 11, "length_px": 31},
            "dist_fit2": {"mode": "off", "width_px": 11, "length_px": 31},
            "boundary_fit": {"mode": "off", "width_px": 11, "length_px": 31},
            "tools": [],
            "output_path": "{dir}/{filename}_result.json"
        }"#;
        let data: MeasureData = serde_json::from_str(json).expect("output_path 付きでも読める");
        assert!(data.tools.is_empty());
    }

    #[test]
    fn json_round_trip() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(12.5, 34.25),
            p2: pt(12.5, 200.0),
            group: g,
            fit1: FitSettings::default(),
            fit2: FitSettings::default(),
        });
        data.tools.push(MeasureTool::Offset {
            id: 2,
            source: 1,
            distance: -7.5,
        });
        let json = serde_json::to_string(&data).unwrap();
        let back: MeasureData = serde_json::from_str(&json).unwrap();
        assert_eq!(back, data);
        // kind タグが snake_case で出ること。
        assert!(json.contains("\"kind\":\"distance\""));
        assert!(json.contains("\"kind\":\"offset\""));
    }

    #[test]
    fn compute_distance_without_fit_is_straight_line() {
        let img = Gray16::black(100, 100);
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(10.0, 10.0),
            p2: pt(40.0, 50.0),
            group: g,
            fit1: FitSettings::default(),
            fit2: FitSettings::default(),
        });
        let c = data.compute(&img, None);
        let t = c.by_id(1).unwrap();
        assert_eq!(t.p1, pt(10.0, 10.0));
        assert_eq!(t.p2, pt(40.0, 50.0));
        assert!((t.length_px.unwrap() - 50.0).abs() < 1e-9);
        // 領域枠はモード 1（Off）でも表示する（色で設定がわかるように）。
        assert_eq!(t.fit_regions.len(), 2, "端点 1/2 の領域");
    }

    #[test]
    fn boundary_mode1_is_user_segment() {
        let img = Gray16::black(100, 100);
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Boundary {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(30.0, 40.0),
            group: g,
            fit: FitSettings::default(),
        });
        let c = data.compute(&img, None);
        let t = c.by_id(1).unwrap();
        assert_eq!(t.p1, pt(0.0, 0.0));
        assert_eq!(t.p2, pt(30.0, 40.0));
        assert!((t.length_px.unwrap() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn boundary_fit_centers_on_edge_at_midpoint() {
        // y = 30 で輝度が 0 → 3000 に変わる水平エッジ。
        let (w, h) = (200, 100);
        let mut img = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                img.data[(y * w + x) as usize] = if y >= 30 { 3000 } else { 0 };
            }
        }
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        // 線方向は水平（二点目が右）。エッジから 1 px ずらして置く。
        let fit = FitSettings {
            mode: FitMode::GaussianCdf,
            sign: FitSign::Any,
            width_px: 11,
            length_px: 41,
        };
        data.tools.push(MeasureTool::Boundary {
            id: 1,
            p1: pt(50.0, 31.0),
            p2: pt(100.0, 31.0),
            group: g,
            fit,
        });
        let c = data.compute(&img, None);
        let t = c.by_id(1).unwrap();
        // 中点（75, 31）でフィット → エッジ（y ≈ 29.5）へ線全体が垂直シフト。
        // 長さ・方向はユーザー入力のまま（x は 50〜100、長さ 50）。
        assert!((t.p1.y - 29.5).abs() < 0.5, "{}", t.p1.y);
        assert!((t.p2.y - 29.5).abs() < 0.5, "{}", t.p2.y);
        assert!((t.p1.x - 50.0).abs() < 1e-9, "{}", t.p1.x);
        assert!((t.p2.x - 100.0).abs() < 1e-9, "{}", t.p2.x);
        assert!((t.length_px.unwrap() - 50.0).abs() < 1e-9);
        // 領域枠は中点を中心に表示される（フィット位置には追従しない）。
        assert!(
            (t.fit_regions[0].center.x - 75.0).abs() < 1e-9,
            "{}",
            t.fit_regions[0].center.x
        );
        assert!(
            (t.fit_regions[0].center.y - 31.0).abs() < 1e-9,
            "{}",
            t.fit_regions[0].center.y
        );
    }

    #[test]
    fn distance_second_endpoint_fit_axis_is_reversed() {
        // 端点 2 のフィット方向は端点 1 と逆で、符号付きフィッティングの
        // 向きが両端点で線分に対して同じ側（内側 = 相手の端点方向）になる。
        // 明るいバンド（x = 30..170）をまたぐ二点間測長で、上がるステップ
        // （内側へ行くほど明るい）が両端点とも Positive でフィットする。
        let (w, h) = (200, 100);
        let mut img = Gray16::black(w, h);
        for y in 0..h {
            for x in 0..w {
                img.data[(y * w + x) as usize] = if (30..170).contains(&x) { 3000 } else { 0 };
            }
        }
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        let fit = FitSettings {
            mode: FitMode::GaussianCdf,
            sign: FitSign::Positive,
            width_px: 11,
            length_px: 41,
        };
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(30.0, 50.0),
            p2: pt(170.0, 50.0),
            group: g,
            fit1: fit,
            fit2: fit,
        });
        let c = data.compute(&img, None);
        let t = c.by_id(1).unwrap();
        // 領域枠: 端点 1 は +x、端点 2 は -x をフィット方向とする。
        assert!((t.fit_regions[0].fit_axis.x - 1.0).abs() < 1e-9);
        assert!((t.fit_regions[1].fit_axis.x + 1.0).abs() < 1e-9);
        // 両端点ともステップ（x = 29.5 / 169.5）へ収束する。
        assert!((t.p1.x - 29.5).abs() < 0.5, "{}", t.p1.x);
        assert!((t.p2.x - 169.5).abs() < 0.5, "{}", t.p2.x);
        assert!((t.length_px.unwrap() - 140.0).abs() < 1.0);
    }

    #[test]
    fn angle_deg_between_measures_smaller_angle() {
        // 直角: 頂点から右と下。
        assert!(
            (angle_deg_between(pt(20.0, 0.0), pt(0.0, 0.0), pt(0.0, 20.0)).unwrap() - 90.0).abs()
                < 1e-9
        );
        // 鋭角 45°。
        assert!(
            (angle_deg_between(pt(10.0, 0.0), pt(0.0, 0.0), pt(10.0, 10.0)).unwrap() - 45.0).abs()
                < 1e-9
        );
        // p1 / p3 を入れ替えても同じ値（小さい方の角）。
        let a = angle_deg_between(pt(10.0, 0.0), pt(0.0, 0.0), pt(10.0, 10.0)).unwrap();
        let b = angle_deg_between(pt(10.0, 10.0), pt(0.0, 0.0), pt(10.0, 0.0)).unwrap();
        assert!((a - b).abs() < 1e-9);
        // 同一直線・同一方向 → 0°。
        assert!(
            (angle_deg_between(pt(10.0, 0.0), pt(0.0, 0.0), pt(20.0, 0.0)).unwrap() - 0.0).abs()
                < 1e-9
        );
        // 同一直線・反対方向 → 180°。
        assert!(
            (angle_deg_between(pt(10.0, 0.0), pt(0.0, 0.0), pt(-20.0, 0.0)).unwrap() - 180.0).abs()
                < 1e-9
        );
        // 退化（脚の長さ 0）→ None。
        assert_eq!(
            angle_deg_between(pt(0.0, 0.0), pt(0.0, 0.0), pt(10.0, 0.0)),
            None
        );
        assert_eq!(
            angle_deg_between(pt(10.0, 0.0), pt(0.0, 0.0), pt(0.0, 0.0)),
            None
        );
    }

    #[test]
    fn group_kind_separates_measurement_types() {
        let mut data = MeasureData::default();
        let d1 = data.group_for_new_measurement(ToolKind::Distance);
        // 選んだグループが同種なら同じグループへ。
        data.active_group = Some(d1);
        assert_eq!(data.group_for_new_measurement(ToolKind::Distance), d1);
        // 別種なら設定に関わらず新グループ（active が切り替わる）。
        let a1 = data.group_for_new_measurement(ToolKind::Angle);
        assert_ne!(a1, d1);
        assert_eq!(data.active_group, Some(a1), "別種では新しいグループを選ぶ");
        assert_eq!(
            data.groups.iter().find(|g| g.id == a1).unwrap().kind(),
            ToolKind::Angle
        );
        // 角度同士は同じグループへ。
        assert_eq!(data.group_for_new_measurement(ToolKind::Angle), a1);
    }

    #[test]
    fn legacy_group_without_kind_is_distance() {
        let g: MeasureGroup = serde_json::from_str(r#"{"id":1,"name":"group 1"}"#).unwrap();
        assert_eq!(g.kind(), ToolKind::Distance);
    }

    #[test]
    fn compute_angle_tool_has_angle_and_number() {
        let img = Gray16::black(100, 100);
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Angle);
        data.tools.push(MeasureTool::Angle {
            id: 1,
            p1: pt(10.0, 0.0),
            p2: pt(0.0, 0.0),
            p3: pt(0.0, 10.0),
            group: g,
        });
        let c = data.compute(&img, None);
        let t = c.by_id(1).unwrap();
        assert!((t.angle_deg.unwrap() - 90.0).abs() < 1e-9);
        assert_eq!(t.p3, Some(pt(0.0, 10.0)));
        assert_eq!(t.length_px, None);
        // 番号は種類ごとに振る（角度の 1 個目は #1）。
        assert_eq!(c.number(1), Some(1));
        // 代表座標は頂点。
        assert_eq!(t.anchor_point(), Some(pt(0.0, 0.0)));
    }

    #[test]
    fn format_angle_uses_digits() {
        assert_eq!(format_angle(45.0, 1), "45°");
        assert_eq!(format_angle(45.5, 2), "45.5°");
        assert_eq!(format_angle(45.678, 3), "45.678°");
    }

    #[test]
    fn move_group_swaps_order() {
        fn ids(data: &MeasureData) -> Vec<u64> {
            data.groups.iter().map(|g| g.id).collect()
        }
        let mut data = MeasureData::default();
        let g1 = data.group_for_new_measurement(ToolKind::Distance);
        let g2 = data.group_for_new_measurement(ToolKind::Distance);
        data.move_group(g2, -1);
        assert_eq!(ids(&data), vec![g2, g1]);
        // 端では動かない。
        data.move_group(g2, -1);
        assert_eq!(ids(&data), vec![g2, g1]);
        data.move_group(g2, 1);
        assert_eq!(ids(&data), vec![g1, g2]);
    }

    #[test]
    fn merge_group_moves_tools_and_removes_source() {
        let mut data = MeasureData::default();
        let fit = FitSettings::default();
        let d1 = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(10.0, 0.0),
            group: d1,
            fit1: fit,
            fit2: fit,
        });
        let d2 = data.group_for_new_measurement(ToolKind::Distance);
        for id in [2, 3] {
            data.tools.push(MeasureTool::Distance {
                id,
                p1: pt(0.0, 0.0),
                p2: pt(10.0, 0.0),
                group: d2,
                fit1: fit,
                fit2: fit,
            });
        }
        // active が結合元なら結合先へ追従する。
        data.active_group = Some(d1);
        data.merge_group(d1, d2);
        assert_eq!(
            data.group_tools(d2),
            vec![2, 3, 1],
            "結合元のツールは末尾へ"
        );
        assert!(!data.has_group(d1));
        assert_eq!(data.active_group, Some(d2));
    }

    #[test]
    fn merge_group_rejects_different_kind() {
        let mut data = MeasureData::default();
        let d = data.group_for_new_measurement(ToolKind::Distance);
        let a = data.group_for_new_measurement(ToolKind::Angle);
        // 異種の結合は無視される（UI 側でも候補に出さない）。
        data.merge_group(d, a);
        assert!(data.has_group(d));
        assert!(data.has_group(a));
        // 同種ならツールが空でもグループごと消える。
        let d2 = data.group_for_new_measurement(ToolKind::Distance);
        data.merge_group(d2, d);
        assert!(!data.has_group(d2));
    }

    // ---------------------------------------------- 読み込み時の補正
    //
    // `.nmjson` は手で編集できるので、読み込み時に UI の範囲と参照を整える
    // （`MeasureData::sanitize`）。計算や描画が壊れないことをここで固定する。

    #[test]
    fn sanitize_clamps_fit_region_to_ui_range() {
        let mut data = MeasureData::default();
        data.dist_fit1.width_px = 0;
        data.dist_fit1.length_px = 500;
        data.dist_fit2.width_px = 99;
        data.dist_fit2.length_px = 0;
        data.boundary_fit.width_px = FIT_WIDTH_MAX;
        data.boundary_fit.length_px = FIT_LENGTH_MAX;
        data.sanitize();
        assert_eq!(data.dist_fit1.width_px, FIT_WIDTH_MIN);
        assert_eq!(data.dist_fit1.length_px, FIT_LENGTH_MAX);
        assert_eq!(data.dist_fit2.width_px, FIT_WIDTH_MAX);
        assert_eq!(data.dist_fit2.length_px, FIT_LENGTH_MIN);
        // 範囲内の値はそのまま。
        assert_eq!(data.boundary_fit.width_px, FIT_WIDTH_MAX);
        assert_eq!(data.boundary_fit.length_px, FIT_LENGTH_MAX);
    }

    #[test]
    fn sanitize_clamps_tool_fit_settings() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        let too_small = FitSettings {
            mode: FitMode::GaussianCdf,
            sign: FitSign::Any,
            width_px: 0,
            length_px: 0,
        };
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(1.0, 0.0),
            group: g,
            fit1: too_small,
            fit2: too_small,
        });
        data.tools.push(MeasureTool::Boundary {
            id: 2,
            p1: pt(0.0, 0.0),
            p2: pt(1.0, 0.0),
            group: 0,
            fit: too_small,
        });
        data.sanitize();
        let MeasureTool::Distance { fit1, fit2, .. } = &data.tools[0] else {
            panic!("Distance に戻る");
        };
        assert_eq!(fit1.width_px, FIT_WIDTH_MIN);
        assert_eq!(fit1.length_px, FIT_LENGTH_MIN);
        assert_eq!(fit2.width_px, FIT_WIDTH_MIN);
        assert_eq!(fit2.length_px, FIT_LENGTH_MIN);
        let MeasureTool::Boundary { fit, .. } = &data.tools[1] else {
            panic!("Boundary に戻る");
        };
        assert_eq!(fit.width_px, FIT_WIDTH_MIN);
        assert_eq!(fit.length_px, FIT_LENGTH_MIN);
        // 補助線の group は使わない値（0 固定）なので触らない。
        assert_eq!(data.tools[1].group(), Some(0));
        assert_eq!(
            data.groups.len(),
            1,
            "補助線の group 0 でグループを作らない"
        );
    }

    #[test]
    fn sanitize_clears_dangling_active_group() {
        let mut data = MeasureData::default();
        data.active_group = Some(42);
        data.sanitize();
        assert_eq!(data.active_group, None, "new group に戻る");
    }

    #[test]
    fn sanitize_repairs_dangling_tool_groups() {
        let mut data = MeasureData::default();
        let existing = data.group_for_new_measurement(ToolKind::Distance);
        let fit = FitSettings::default();
        for (id, group) in [(1, existing), (2, 7), (3, 7)] {
            data.tools.push(MeasureTool::Distance {
                id,
                p1: pt(0.0, 0.0),
                p2: pt(1.0, 0.0),
                group,
                fit1: fit,
                fit2: fit,
            });
        }
        data.tools.push(MeasureTool::Angle {
            id: 4,
            p1: pt(0.0, 0.0),
            p2: pt(1.0, 0.0),
            p3: pt(2.0, 0.0),
            group: 8,
        });
        assert_eq!(data.groups.len(), 1);
        data.sanitize();
        assert_eq!(data.groups.len(), 3, "欠番ごとに 1 グループを作る");
        assert_eq!(
            data.tools[0].group(),
            Some(existing),
            "既存の参照はそのまま"
        );
        let repaired7 = data.tools[1].group().expect("補正される");
        assert_ne!(repaired7, 7);
        assert_eq!(
            data.tools[2].group(),
            Some(repaired7),
            "同じ欠番は同じグループ"
        );
        assert_eq!(
            data.groups
                .iter()
                .find(|g| g.id == repaired7)
                .unwrap()
                .kind(),
            ToolKind::Distance
        );
        let repaired8 = data.tools[3].group().expect("補正される");
        assert_eq!(
            data.groups
                .iter()
                .find(|g| g.id == repaired8)
                .unwrap()
                .kind(),
            ToolKind::Angle
        );
        assert_eq!(data.active_group, None, "結果リストの選択は変えない");
    }

    #[test]
    fn sanitize_drops_duplicate_group_ids() {
        let mut data = MeasureData::default();
        data.groups = vec![
            MeasureGroup {
                id: 1,
                name: "first".to_owned(),
                kind: Some(ToolKind::Distance),
            },
            MeasureGroup {
                id: 1,
                name: "second".to_owned(),
                kind: Some(ToolKind::Angle),
            },
        ];
        data.sanitize();
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.groups[0].name, "first");
    }

    /// 通常のデータは何も変わらない（保存 → 読み込みの往復で差が出ない）。
    #[test]
    fn sanitize_keeps_valid_data_unchanged() {
        let mut data = MeasureData::default();
        let g = data.group_for_new_measurement(ToolKind::Distance);
        data.tools.push(MeasureTool::Distance {
            id: 1,
            p1: pt(0.0, 0.0),
            p2: pt(10.0, 0.0),
            group: g,
            fit1: FitSettings::default(),
            fit2: FitSettings::default(),
        });
        data.active_group = Some(g);
        let before = data.clone();
        data.sanitize();
        assert_eq!(data, before);
    }

    // ------------------------------------------- `MeasureData` の互換性
    //
    // 測長データは `Command::Measure` にネストして `.nmjson` に入る。
    // 必須キー（既定値の無いフィールド）を欠かすとファイル全体が開けなく
    // なるので、どのキーが必須でどれが既定値か・既定値が何かをここで固定する。

    /// 必須キーをすべて持つ `MeasureData` の JSON（ツール無し。
    /// `active_group` / `link_fit` / `prefs.duplicate` は省略してあり、
    /// `prefs.snap` は明示的な false を入れてある）。
    const MEASURE_REQUIRED: &str = r#"{
    "prefs": {"angle": "four_dir", "snap": false},
    "groups": [],
    "dist_fit1": {"mode": "off", "width_px": 11, "length_px": 31},
    "dist_fit2": {"mode": "off", "width_px": 11, "length_px": 31},
    "boundary_fit": {"mode": "off", "width_px": 11, "length_px": 31},
    "tools": []
}"#;

    /// 必須キーが欠けると読めないこと（未知キーとして無視されるだけなので、
    /// キー名を変えて「欠けた」状態を作る）。
    #[test]
    fn measure_data_requires_dist_and_boundary_fits() {
        let no_dist1 = MEASURE_REQUIRED.replace("\"dist_fit1\"", "\"dist_fit1_unknown\"");
        let err = serde_json::from_str::<MeasureData>(&no_dist1).expect_err("dist_fit1 が無い");
        assert!(
            err.to_string().contains("missing field `dist_fit1`"),
            "{err}"
        );
        let no_boundary = MEASURE_REQUIRED.replace("\"boundary_fit\"", "\"boundary_fit_unknown\"");
        let err =
            serde_json::from_str::<MeasureData>(&no_boundary).expect_err("boundary_fit が無い");
        assert!(
            err.to_string().contains("missing field `boundary_fit`"),
            "{err}"
        );
        let no_tools = MEASURE_REQUIRED.replace("\"tools\"", "\"tools_unknown\"");
        let err = serde_json::from_str::<MeasureData>(&no_tools).expect_err("tools が無い");
        assert!(err.to_string().contains("missing field `tools`"), "{err}");
    }

    /// 省略できるキーは既定値で読めること。`Option` は serde が欠落を
    /// `None` にするので注釈不要、それ以外は `#[serde(default)]` の値になる。
    /// 既定値は `Default::default()` と一致しないことがある点に注意。
    #[test]
    fn measure_data_optional_field_defaults() {
        let data: MeasureData = serde_json::from_str(MEASURE_REQUIRED).expect("読める");
        assert_eq!(data.active_group, None, "Option のキー欠落は None");
        assert!(
            !data.link_fit,
            "link_fit の serde 既定は false（Default::default() の true とは別）"
        );
        assert!(!data.prefs.snap, "明示された snap: false はそのまま");
        assert_eq!(data.prefs.duplicate, GroupMode::Keep, "複製は「そのまま」");

        // snap キーが無いデータは on で読む（旧データ・手編集データ）。
        let no_snap = MEASURE_REQUIRED.replace(", \"snap\": false", "");
        let old: MeasureData = serde_json::from_str(&no_snap).expect("snap は省略できる");
        assert!(old.prefs.snap, "snap の serde 既定は on");
        assert!(MeasurePreferences::default().snap, "新規データの既定も on");

        assert!(MeasureData::default().link_fit, "新規データは link 有効");
        assert_eq!(GroupMode::default(), GroupMode::NewGroup);
    }

    /// フィッティング設定は領域サイズが必須で、符号だけ省略できること。
    /// 未知のフィット方式はファイル全体を落とすこと。
    #[test]
    fn fit_settings_requires_region_size_and_defaults_sign() {
        let err = serde_json::from_str::<FitSettings>(r#"{"mode": "gaussian", "length_px": 31}"#)
            .expect_err("width_px は必須");
        assert!(
            err.to_string().contains("missing field `width_px`"),
            "{err}"
        );
        let fit: FitSettings =
            serde_json::from_str(r#"{"mode": "gaussian", "width_px": 11, "length_px": 31}"#)
                .expect("sign は省略できる");
        assert_eq!(fit.sign, FitSign::Any, "sign の既定は無制約");
        let err = serde_json::from_str::<FitMode>(r#""lorentzian""#).expect_err("未知の方式");
        assert!(
            err.to_string().contains("unknown variant `lorentzian`"),
            "{err}"
        );
    }

    /// 旧バージョンのフィット方式 `derivative_gaussian`（微分してから
    /// ガウシアン）は、置き換え後の `gaussian_cdf` として読み込む。
    /// 保存し直すと新しい名前になる。
    #[test]
    fn derivative_gaussian_mode_loads_as_gaussian_cdf() {
        let fit: FitSettings = serde_json::from_str(
            r#"{"mode": "derivative_gaussian", "width_px": 11, "length_px": 31}"#,
        )
        .expect("旧方式を読める");
        assert_eq!(fit.mode, FitMode::GaussianCdf);
        let saved = serde_json::to_string(&fit).unwrap();
        assert!(saved.contains("\"gaussian_cdf\""), "{saved}");
    }

    /// 未知のツール種類は無視できず、ファイル全体が読めなくなること。
    #[test]
    fn measure_tool_unknown_kind_is_rejected() {
        let json = MEASURE_REQUIRED.replace(
            "\"tools\": []",
            r#""tools": [{"kind": "polyline", "id": 1}]"#,
        );
        let err = serde_json::from_str::<MeasureData>(&json).expect_err("未知の種類は読めない");
        assert!(
            err.to_string().contains("unknown variant `polyline`"),
            "{err}"
        );
    }

    /// 廃止した設定キー `new_measure` を持つ旧データも読めること（未知キーと
    /// して無視され、保存し直すと落ちる）。逆方向、つまり旧バージョンが
    /// 新しいデータを開く場合は必須キーなので `missing field` で開けない。
    #[test]
    fn measure_data_ignores_removed_new_measure_pref() {
        let json = MEASURE_REQUIRED.replace(
            "\"snap\": false",
            "\"snap\": false, \"new_measure\": \"new_group\"",
        );
        let data: MeasureData = serde_json::from_str(&json).expect("旧キーは無視される");
        let saved = serde_json::to_string(&data).unwrap();
        assert!(
            !saved.contains("new_measure"),
            "保存し直すと落ちる: {saved}"
        );
    }
}
