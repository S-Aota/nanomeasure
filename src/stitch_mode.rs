//! 画像連結モード。右パネルの専用 UI と、中央の配置エディタ。
//!
//! 測長モードと同じく、モード中は `command_panel` を置き換え、中央の画像表示を
//! 専用エディタにする。編集内容はセッション内の作業コピーに持ち、OK・モード
//! 終了時にコマンドへ確定する（ドラッグのたびに巨大な合成画像を作らないため）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Color32, Context, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};

use rust_i18n::t;

use crate::command::{Command, IMAGE_EXTENSIONS, load_image};
use crate::dialogs::set_command;
use crate::document::{Document, SourceCache};
use crate::frame::{Frame, Scale};
use crate::gray::Gray16;
use crate::metadata;
use crate::stitch::{
    self, BlendMode, Layout, MAX_ADDED_IMAGES, OUTPUT_LIMIT_CHOICES, RectI, SnapKind, StitchData,
    StitchImage,
};
use crate::stitch_snap::{self, SnapOutcome};
use crate::view;

/// プレビューを作り直すまでの静止時間（秒）。
const PREVIEW_SETTLE: f64 = 0.15;
/// 生画像テクスチャを作り直すまでの静止時間（秒）。
const TEXTURE_SETTLE: f32 = 0.15;

/// 選択中の追加画像の枠。測長モードのオレンジと同じ色。
const COLOR_SELECTED: Color32 = Color32::from_rgb(255, 150, 60);
/// 実寸一致のバッジ。
const COLOR_ALIGNED: Color32 = Color32::from_rgb(90, 200, 120);
/// px 等倍のバッジ。
const COLOR_ORIGINAL: Color32 = Color32::from_rgb(240, 170, 70);
/// エラーのバッジ・メッセージ。
const COLOR_ERROR: Color32 = Color32::from_rgb(255, 120, 120);

#[derive(Clone, Copy)]
struct DragState {
    index: usize,
    start_offset: [i64; 2],
    /// 押した位置の canvas 座標。
    start_canvas: (f64, f64),
}

struct RawTex {
    level: u32,
    handle: egui::TextureHandle,
}

struct PreviewState {
    image: Arc<Gray16>,
    factor: u32,
    generation: u64,
    tex: Option<(u64, egui::TextureHandle)>,
}

struct EditorView {
    zoom: f32,
    pan: Vec2,
    needs_fit: bool,
    settle: f32,
    last_zoom: f32,
}

impl Default for EditorView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            needs_fit: true,
            settle: 0.0,
            last_zoom: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapRef {
    Base,
    Added(usize),
}

#[derive(Default)]
pub struct StitchMode {
    pub open: bool,
    /// 編集対象のタブとコマンド行。
    pub tab: usize,
    index: usize,
    created: bool,
    original: Option<Command>,
    data: StitchData,
    base: Option<Frame>,
    base_path: Option<PathBuf>,
    base_from_stitch: bool,
    /// `data.images` と同じ並び。読み込み失敗は `None`。
    images: Vec<Option<Arc<Gray16>>>,
    /// 実寸を揃えるように拡大縮小した画像（失敗・エラー時は `None`）。
    resized: Vec<Option<Arc<Gray16>>>,
    layout: Option<Layout>,
    selected: Option<usize>,
    drag: Option<DragState>,
    view: EditorView,
    base_tex: Option<RawTex>,
    tex: Vec<Option<RawTex>>,
    preview: Option<PreviewState>,
    preview_dirty: bool,
    last_change: f64,
    confirm_cancel: bool,
    error: Option<String>,
    status: Option<String>,
    /// スナップボタンの直下に出す、直前のスナップ結果／失敗理由。
    snap_feedback: Option<String>,
}

impl StitchMode {
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    // ------------------------------------------------------ 開く・閉じる

    /// 新しい画像連結コマンドを作り、モードに入る。
    pub fn open_new(
        &mut self,
        doc: &mut Document,
        tab: usize,
        cache: &mut SourceCache,
    ) -> Result<(), String> {
        if doc.is_dirty() {
            doc.recompute(cache);
        }
        let index = doc.push_command(Command::Stitch {
            data: StitchData::default(),
        });
        let Some(input) = doc.input_to(index).cloned() else {
            doc.remove_command(index);
            return Err(t!("cmd.no_input").into_owned());
        };
        self.start(doc, tab, index, true, input, StitchData::default(), cache);
        Ok(())
    }

    /// 既存の画像連結コマンドを編集する。
    pub fn open_edit(
        &mut self,
        doc: &mut Document,
        tab: usize,
        index: usize,
        cache: &mut SourceCache,
    ) -> Result<(), String> {
        if doc.is_dirty() {
            doc.recompute(cache);
        }
        let Some(Command::Stitch { data }) = doc.commands.get(index).map(|c| c.command.clone())
        else {
            return Err(t!("stitch.err_not_stitch").into_owned());
        };
        let Some(input) = doc.input_to(index).cloned() else {
            return Err(t!("cmd.no_input").into_owned());
        };
        self.start(doc, tab, index, false, input, data, cache);
        Ok(())
    }

    fn start(
        &mut self,
        doc: &Document,
        tab: usize,
        index: usize,
        created: bool,
        input: Frame,
        data: StitchData,
        cache: &mut SourceCache,
    ) {
        self.base_path = doc.image_path_at(index).map(|p| p.to_path_buf());
        self.base_from_stitch = doc
            .commands
            .iter()
            .take(index)
            .any(|c| matches!(&c.command, Command::Stitch { .. }));
        self.base = Some(input);
        self.data = data;
        self.original = doc.commands.get(index).map(|c| c.command.clone());
        self.tab = tab;
        self.index = index;
        self.created = created;
        self.open = true;
        self.selected = None;
        self.drag = None;
        self.confirm_cancel = false;
        self.error = None;
        self.status = None;
        self.snap_feedback = None;
        self.base_tex = None;
        self.tex.clear();
        self.preview = None;
        self.preview_dirty = true;
        self.last_change = 0.0;
        self.view = EditorView::default();
        self.reload_images(cache);
    }

    /// 変更を作業コピーからコマンドへ反映して閉じる。
    pub fn commit(&mut self, doc: &mut Document) {
        if !self.open {
            return;
        }
        set_command(
            doc,
            self.index,
            Command::Stitch {
                data: self.data.clone(),
            },
        );
        self.close();
    }

    /// 変更を破棄して閉じる（新規分はコマンドを削除する）。
    pub fn revert(&mut self, doc: &mut Document) {
        if !self.open {
            return;
        }
        if self.created {
            doc.remove_command(self.index);
        } else if let Some(original) = self.original.take() {
            set_command(doc, self.index, original);
        }
        self.close();
    }

    /// タブが消えたときなど、doc に触れずに閉じる。
    pub fn abort(&mut self) {
        self.close();
    }

    fn close(&mut self) {
        // セッションが握っている拡大縮小後の画像・GPU テクスチャを解放する。
        *self = Self::default();
    }

    // ------------------------------------------------------ 画像の読み込み

    fn reload_images(&mut self, cache: &mut SourceCache) {
        self.images.clear();
        self.resized.clear();
        self.tex.clear();
        for i in 0..self.data.images.len() {
            let path = self.data.images[i].path.clone();
            match load_image(&path, cache) {
                Ok(img) => self.images.push(Some(img)),
                Err(_) => self.images.push(None),
            }
            self.resized.push(None);
            self.tex.push(None);
        }
        self.refresh_layout_and_resize();
    }

    fn base_nm(&self) -> Option<f64> {
        self.base
            .as_ref()
            .and_then(|f| f.scale)
            .map(|s| s.nm_per_px)
    }

    fn base_rect(&self) -> RectI {
        self.base
            .as_ref()
            .map(|f| RectI::new(0, 0, f.image.width, f.image.height))
            .unwrap_or_default()
    }

    fn dims(&self) -> Vec<Option<(u32, u32)>> {
        self.images
            .iter()
            .map(|o| o.as_ref().map(|img| (img.width, img.height)))
            .collect()
    }

    fn resolve_layout(&self) -> Layout {
        let base_size = self
            .base
            .as_ref()
            .map(|f| (f.image.width, f.image.height))
            .unwrap_or((0, 0));
        let base_scale = self.base.as_ref().and_then(|f| f.scale);
        stitch::resolve_layout(&self.data, base_size, base_scale, &self.dims())
    }

    /// レイアウトを再計算し、必要な画像だけリサイズする。
    fn refresh_layout_and_resize(&mut self) {
        let layout = self.resolve_layout();
        for (i, li) in layout.images.iter().enumerate() {
            if li.error.is_some() || self.images.get(i).is_none_or(|o| o.is_none()) {
                self.resized[i] = None;
                continue;
            }
            let need = match &self.resized[i] {
                Some(r) => (r.width, r.height) != li.scaled,
                None => true,
            };
            if !need {
                continue;
            }
            if (li.ratio - 1.0).abs() < 1e-9 {
                self.resized[i] = self.images[i].clone();
            } else if let Some(img) = &self.images[i] {
                self.resized[i] = Some(Arc::new(stitch::resize_to_canvas(img, li.ratio)));
            }
        }
        self.layout = Some(layout);
    }

    /// 位置だけを反映したレイアウト再計算。戻り値は「bbox が上限内か」。
    fn refresh_layout(&mut self) -> bool {
        let layout = self.resolve_layout();
        let ok = !layout.bbox_over_limit;
        self.layout = Some(layout);
        ok
    }

    fn mark_preview_dirty(&mut self, now: f64) {
        self.preview_dirty = true;
        self.last_change = now;
    }

    fn mark_preview_dirty_now(&mut self) {
        self.preview_dirty = true;
        self.last_change = 0.0;
    }

    // ------------------------------------------------------ パネル

    pub fn show_panel(
        &mut self,
        ui: &mut Ui,
        doc: &mut Document,
        cache: &mut SourceCache,
        digits: u8,
    ) {
        if !self.open {
            return;
        }
        if !matches!(
            doc.commands.get(self.index).map(|c| &c.command),
            Some(Command::Stitch { .. })
        ) {
            self.close();
            return;
        }

        let mut confirmed = false;
        let mut cancel_requested = false;
        egui::Panel::right("command_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .show(ui, |ui| {
                egui::Panel::bottom("stitch_confirm_buttons").show(ui, |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let can = self.can_commit();
                        if ui
                            .add_enabled(can, egui::Button::new(t!("dlg.ok").as_ref()))
                            .clicked()
                        {
                            confirmed = true;
                        }
                        if ui.button(t!("dlg.cancel").as_ref()).clicked() {
                            cancel_requested = true;
                        }
                    });
                    ui.weak(t!("stitch.live_hint").as_ref());
                    ui.add_space(2.0);
                });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.panel_body(ui, cache, digits);
                    });
            });

        if confirmed {
            self.commit(doc);
        } else if cancel_requested {
            self.confirm_cancel = true;
        }
    }

    fn panel_body(&mut self, ui: &mut Ui, cache: &mut SourceCache, digits: u8) {
        let now = ui.input(|i| i.time);
        ui.add_space(4.0);
        ui.strong(t!("stitch.title").as_ref());
        ui.separator();

        // ---- 基準画像
        ui.strong(t!("stitch.base").as_ref());
        ui.label(self.base_label());
        if let Some(base) = &self.base {
            ui.label(
                t!(
                    "stitch.base_size",
                    w = base.image.width,
                    h = base.image.height
                )
                .as_ref(),
            );
            match base.scale {
                Some(scale) => {
                    ui.label(t!("stitch.base_scale", scale = scale.describe(digits)).as_ref())
                }
                None => ui.colored_label(COLOR_ORIGINAL, t!("stitch.base_no_scale").as_ref()),
            };
            if base.scale.is_some() {
                ui.weak(t!("stitch.output_scale_same").as_ref());
            } else {
                ui.weak(t!("stitch.output_scale_none").as_ref());
            }
        }
        ui.separator();

        // ---- 追加画像
        ui.strong(t!("stitch.added").as_ref());
        if self.data.images.is_empty() {
            ui.weak(t!("stitch.no_images").as_ref());
        }
        let mut row_action: Option<(usize, RowAction)> = None;
        for i in 0..self.data.images.len() {
            let (badge, color, tip) = self.scale_badge(i, digits);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(badge).small().color(color))
                    .on_hover_text(tip);
                let name = file_label(&self.data.images[i].path);
                let selected = self.selected == Some(i);
                let full = self.data.images[i].path.to_string_lossy().into_owned();
                if ui
                    .selectable_label(selected, name)
                    .on_hover_text(full)
                    .clicked()
                {
                    self.selected = Some(i);
                    self.snap_feedback = None;
                }
                if i > 0
                    && ui
                        .small_button("▲")
                        .on_hover_text(t!("stitch.move_up").as_ref())
                        .clicked()
                {
                    row_action = Some((i, RowAction::Move(-1)));
                }
                if i + 1 < self.data.images.len()
                    && ui
                        .small_button("▼")
                        .on_hover_text(t!("stitch.move_down").as_ref())
                        .clicked()
                {
                    row_action = Some((i, RowAction::Move(1)));
                }
                if ui
                    .small_button("×")
                    .on_hover_text(t!("stitch.remove").as_ref())
                    .clicked()
                {
                    row_action = Some((i, RowAction::Remove));
                }
            });
            if let Some(li) = self.layout.as_ref().and_then(|l| l.images.get(i))
                && let Some(err) = &li.error
            {
                ui.colored_label(COLOR_ERROR, err);
            }
        }
        if let Some((i, action)) = row_action {
            match action {
                RowAction::Move(delta) => self.move_image(i, delta, now),
                RowAction::Remove => self.remove_image(i, now),
            }
        }

        // ---- 追加ゾーン
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.0), Sense::click());
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let color = if hovering {
            COLOR_SELECTED
        } else {
            ui.visuals().weak_text_color()
        };
        ui.painter().rect(
            rect,
            4.0,
            ui.visuals().extreme_bg_color,
            Stroke::new(1.0, color),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            t!("stitch.drop_here").as_ref(),
            FontId::proportional(13.0),
            color,
        );
        if resp.clicked() {
            self.browse(cache, now);
        }
        if ui.button(t!("stitch.browse").as_ref()).clicked() {
            self.browse(cache, now);
        }
        ui.separator();

        // ---- スナップ方式（ユーザーが選択。初期値は構造スナップ）
        ui.strong(t!("stitch.snap_mode").as_ref());
        for kind in SnapKind::ALL {
            if ui
                .radio_value(&mut self.data.snap_kind, kind, kind.label().as_ref())
                .changed()
            {
                self.snap_feedback = None;
            }
        }
        ui.weak(self.data.snap_kind.hint().as_ref());
        if let Some((pct, structure_ok)) = self.snap_info() {
            ui.weak(t!("stitch.snap_overlap", overlap = format!("{pct:.0}")).as_ref());
            if self.data.snap_kind == SnapKind::Structure && !structure_ok {
                ui.colored_label(COLOR_ERROR, t!("stitch.snap_structure_too_small").as_ref());
            }
        }
        ui.separator();

        // ---- 選択画像とスナップ
        ui.strong(t!("stitch.selected").as_ref());
        if let Some(sel) = self.selected {
            if sel < self.data.images.len() {
                ui.label(file_label(&self.data.images[sel].path));
                let mut off = self.data.images[sel].offset;
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.label(t!("stitch.offset").as_ref());
                    ui.label("x");
                    changed |= ui
                        .add(egui::DragValue::new(&mut off[0]).speed(1.0))
                        .changed();
                    ui.label("y");
                    changed |= ui
                        .add(egui::DragValue::new(&mut off[1]).speed(1.0))
                        .changed();
                    ui.label("px");
                });
                if changed {
                    self.set_offset(sel, off, now);
                }
                let enabled = self.drag.is_none()
                    && self
                        .layout
                        .as_ref()
                        .and_then(|l| l.images.get(sel))
                        .is_some_and(|li| li.error.is_none());
                if ui
                    .add_enabled(enabled, egui::Button::new(t!("stitch.snap").as_ref()))
                    .on_hover_text(t!("stitch.snap_hover").as_ref())
                    .clicked()
                {
                    self.do_snap(now);
                }
                if let Some(feedback) = &self.snap_feedback {
                    ui.label(egui::RichText::new(feedback).small());
                }
            }
        } else {
            ui.weak(t!("stitch.no_selection").as_ref());
        }
        ui.separator();

        // ---- 重ね方
        ui.strong(t!("stitch.blend").as_ref());
        for mode in BlendMode::ALL {
            if ui
                .radio_value(&mut self.data.blend, mode, mode.label().as_ref())
                .changed()
            {
                self.mark_preview_dirty(now);
            }
            ui.weak(mode.hint().as_ref());
        }
        ui.separator();

        // ---- 出力情報
        if let Some(layout) = &self.layout {
            let (w, h) = layout.output;
            let mpx = layout.output_pixels as f64 / 1_000_000.0;
            ui.label(t!("stitch.output", w = w, h = h, mpx = format!("{mpx:.1}")).as_ref());
            if layout.bbox_over_limit {
                if self.data.images.is_empty() {
                    ui.colored_label(
                        COLOR_ERROR,
                        t!("stitch.output_floor", limit = self.data.limit_mpx()).as_ref(),
                    );
                } else {
                    ui.colored_label(
                        COLOR_ERROR,
                        t!("stitch.output_over", limit = self.data.limit_mpx()).as_ref(),
                    );
                }
            }
            if layout.total_over_limit {
                ui.colored_label(COLOR_ERROR, t!("stitch.err_total_sources").as_ref());
            }
        }
        ui.horizontal(|ui| {
            ui.label(t!("stitch.output_limit").as_ref());
            let mut current = self.data.max_output_pixels;
            egui::ComboBox::from_id_salt("stitch_output_limit")
                .selected_text(format!("{} Mpx", current / 1_000_000))
                .show_ui(ui, |ui| {
                    for &v in &OUTPUT_LIMIT_CHOICES {
                        ui.selectable_value(&mut current, v, format!("{} Mpx", v / 1_000_000));
                    }
                });
            if current != self.data.max_output_pixels {
                self.data.max_output_pixels = current;
                self.refresh_layout_and_resize();
                self.mark_preview_dirty(now);
            }
        });
        ui.weak(t!("stitch.output_limit_hint").as_ref());

        if let Some(err) = &self.error {
            ui.colored_label(COLOR_ERROR, err);
        }
        if let Some(layout) = &self.layout {
            for err in &layout.errors {
                ui.colored_label(COLOR_ERROR, err);
            }
        }
        if let Some(status) = &self.status {
            ui.weak(status);
        }
        ui.add_space(4.0);
    }

    fn base_label(&self) -> String {
        if self.base_from_stitch {
            return t!("stitch.base_previous").into_owned();
        }
        self.base_path
            .as_ref()
            .map(|p| file_label(p))
            .unwrap_or_else(|| t!("stitch.base_image").into_owned())
    }

    /// 追加画像のスケール状態バッジ（文字列, 色, ツールチップ）。
    fn scale_badge(&self, i: usize, digits: u8) -> (String, Color32, String) {
        let im = &self.data.images[i];
        let base_nm = self.base_nm();
        let base_text = self
            .base
            .as_ref()
            .and_then(|f| f.scale)
            .map(|s| s.describe(digits))
            .unwrap_or_else(|| "px".to_owned());
        let added_text = im
            .nm_per_px
            .map(|nm| Scale::new(nm).describe(digits))
            .unwrap_or_else(|| "px".to_owned());
        if self.images.get(i).is_some_and(|o| o.is_none()) {
            return (
                t!("stitch.scale_missing").into_owned(),
                COLOR_ERROR,
                im.path.to_string_lossy().into_owned(),
            );
        }
        let Some(added_nm) = im.nm_per_px else {
            let text = if base_nm.is_some() {
                t!("stitch.scale_original")
            } else {
                t!("stitch.scale_no_base")
            };
            return (
                text.into_owned(),
                COLOR_ORIGINAL,
                format!("追加: {added_text}\n基準: {base_text}"),
            );
        };
        if base_nm.is_none() {
            return (
                t!("stitch.scale_no_base").into_owned(),
                COLOR_ORIGINAL,
                format!("追加: {added_text}\n基準: {base_text}"),
            );
        }
        let Some(requested) = stitch::requested_ratio(base_nm, Some(added_nm)) else {
            return (
                t!("stitch.scale_original").into_owned(),
                COLOR_ORIGINAL,
                format!("追加: {added_text}\n基準: {base_text}"),
            );
        };
        if stitch::ratio_in_range(requested) {
            let (w, h) = self
                .layout
                .as_ref()
                .and_then(|l| l.images.get(i))
                .map(|li| li.scaled)
                .unwrap_or((0, 0));
            (
                t!("stitch.scale_aligned", ratio = format!("{requested:.3}")).into_owned(),
                COLOR_ALIGNED,
                t!(
                    "stitch.scale_tooltip",
                    added = added_text,
                    base = base_text,
                    w = w,
                    h = h
                )
                .into_owned(),
            )
        } else {
            (
                t!("stitch.scale_invalid", ratio = format!("{requested:.2}")).into_owned(),
                COLOR_ERROR,
                format!("追加: {added_text}\n基準: {base_text}"),
            )
        }
    }

    fn browse(&mut self, cache: &mut SourceCache, now: f64) {
        let Some(paths) = rfd::FileDialog::new()
            .add_filter(t!("dialogs.filter_image").as_ref(), IMAGE_EXTENSIONS)
            .set_title(t!("dialogs.title_stitch_add").as_ref())
            .pick_files()
        else {
            return;
        };
        self.add_paths(paths, cache);
        self.mark_preview_dirty(now);
    }

    /// 追加画像を読み込んでリストへ入れる。戻り値は追加できた枚数。
    pub fn add_paths(&mut self, paths: Vec<PathBuf>, cache: &mut SourceCache) -> usize {
        let mut added = 0;
        for path in paths {
            if self.data.images.len() >= MAX_ADDED_IMAGES {
                self.error = Some(
                    t!(
                        "stitch.err_too_many",
                        max = MAX_ADDED_IMAGES,
                        total = MAX_ADDED_IMAGES + 1
                    )
                    .into_owned(),
                );
                break;
            }
            if !is_image_path(&path) {
                self.error =
                    Some(t!("stitch.err_not_image", path = path.to_string_lossy()).into_owned());
                continue;
            }
            let img = match load_image(&path, cache) {
                Ok(img) => img,
                Err(e) => {
                    self.error = Some(e);
                    continue;
                }
            };
            let nm = metadata::read_tiff_scale(&path).map(|s| s.nm_per_px);
            let ratio = stitch::requested_ratio(self.base_nm(), nm)
                .filter(|r| stitch::ratio_in_range(*r))
                .unwrap_or(1.0);
            let scaled = stitch::scaled_dimensions(img.width, img.height, ratio);
            let bbox = self
                .layout
                .as_ref()
                .map(|l| l.bbox)
                .unwrap_or_else(|| self.base_rect());
            let offset = stitch::default_offset(self.base_rect(), bbox, scaled);
            self.data.images.push(StitchImage {
                path,
                offset,
                nm_per_px: nm,
            });
            self.images.push(Some(img));
            self.resized.push(None);
            self.tex.push(None);
            added += 1;
            self.selected = Some(self.data.images.len() - 1);
            self.snap_feedback = None;
            // 複数枚をまとめて追加したとき、次の既定位置が前の追加画像の
            // 右側に来るようにレイアウトを更新しておく。
            self.refresh_layout();
        }

        if added > 0 {
            self.refresh_layout_and_resize();
            // 既定位置が上限を超える場合は、重なりなし→原点の順で逃がす。
            let last = self.data.images.len() - 1;
            if self.layout.as_ref().is_some_and(|l| l.bbox_over_limit) {
                let bbox = self
                    .layout
                    .as_ref()
                    .map(|l| l.bbox)
                    .unwrap_or_else(|| self.base_rect());
                let alternatives = [[bbox.right(), self.data.images[last].offset[1]], [0, 0]];
                for off in alternatives {
                    self.data.images[last].offset = off;
                    self.refresh_layout();
                    if !self.layout.as_ref().is_some_and(|l| l.bbox_over_limit) {
                        break;
                    }
                }
            }
            self.mark_preview_dirty_now();
            self.view.needs_fit = true;
            self.status = Some(t!("status.stitch_added", count = added).into_owned());
        }
        added
    }

    fn remove_image(&mut self, i: usize, now: f64) {
        if i >= self.data.images.len() {
            return;
        }
        self.data.images.remove(i);
        if i < self.images.len() {
            self.images.remove(i);
        }
        if i < self.resized.len() {
            self.resized.remove(i);
        }
        if i < self.tex.len() {
            self.tex.remove(i);
        }
        self.selected = match self.selected {
            Some(s) if s == i => None,
            Some(s) if s > i => Some(s - 1),
            other => other,
        };
        self.snap_feedback = None;
        self.refresh_layout_and_resize();
        self.mark_preview_dirty(now);
        self.status = Some(t!("status.stitch_removed").into_owned());
    }

    fn move_image(&mut self, i: usize, delta: isize, now: f64) {
        let j = i as isize + delta;
        if i >= self.data.images.len() || j < 0 || j as usize >= self.data.images.len() {
            return;
        }
        let j = j as usize;
        self.data.images.swap(i, j);
        self.images.swap(i, j);
        self.resized.swap(i, j);
        self.tex.swap(i, j);
        self.selected = match self.selected {
            Some(s) if s == i => Some(j),
            Some(s) if s == j => Some(i),
            other => other,
        };
        self.snap_feedback = None;
        self.refresh_layout();
        self.mark_preview_dirty(now);
    }

    fn set_offset(&mut self, i: usize, offset: [i64; 2], now: f64) {
        if i >= self.data.images.len() {
            return;
        }
        self.data.images[i].offset = offset;
        self.snap_feedback = None;
        self.refresh_layout();
        self.mark_preview_dirty(now);
    }

    /// ドラッグ中の移動。上限を超えない候補だけを採用する。
    fn drag_move(&mut self, i: usize, new: [i64; 2], now: f64) {
        if i >= self.data.images.len() {
            return;
        }
        self.snap_feedback = None;
        let old = self.data.images[i].offset;
        for off in [new, [new[0], old[1]], [old[0], new[1]]] {
            self.data.images[i].offset = off;
            if self.refresh_layout() {
                self.mark_preview_dirty(now);
                return;
            }
        }
        self.data.images[i].offset = old;
        self.refresh_layout();
        self.status = Some(t!("stitch.overflow_drag", limit = self.data.limit_mpx()).into_owned());
        self.mark_preview_dirty(now);
    }

    fn can_commit(&self) -> bool {
        let Some(layout) = &self.layout else {
            return false;
        };
        if self.base.is_none() || !layout.is_valid() {
            return false;
        }
        if self.data.images.len() > MAX_ADDED_IMAGES {
            return false;
        }
        for (i, li) in layout.images.iter().enumerate() {
            if li.error.is_some()
                || self.images.get(i).is_none_or(|o| o.is_none())
                || self.resized.get(i).is_none_or(|o| o.is_none())
            {
                return false;
            }
        }
        true
    }

    // ------------------------------------------------------ スナップ

    fn pick_reference(
        &self,
        selected: usize,
        layout: &Layout,
    ) -> Option<(SnapRef, Arc<Gray16>, RectI)> {
        let sel_rect = layout.images.get(selected)?.rect;
        if sel_rect.is_empty() {
            return None;
        }
        let mut cands: Vec<(i128, i128, SnapRef, Arc<Gray16>, RectI)> = Vec::new();
        if let Some(base) = &self.base {
            let r = layout.base;
            let overlap = sel_rect.intersection(&r).map(|x| x.area()).unwrap_or(0);
            cands.push((
                overlap,
                sel_rect.edge_gap_sq(&r),
                SnapRef::Base,
                base.image.clone(),
                r,
            ));
        }
        for j in 0..layout.images.len() {
            if j == selected {
                continue;
            }
            let li = &layout.images[j];
            if li.error.is_some() || li.rect.is_empty() {
                continue;
            }
            let Some(img) = self.resized.get(j).and_then(|o| o.clone()) else {
                continue;
            };
            if (img.width as i64, img.height as i64) != (li.rect.w, li.rect.h) {
                continue;
            }
            let overlap = sel_rect
                .intersection(&li.rect)
                .map(|x| x.area())
                .unwrap_or(0);
            cands.push((
                overlap,
                sel_rect.edge_gap_sq(&li.rect),
                SnapRef::Added(j),
                img,
                li.rect,
            ));
        }
        let max_overlap = cands.iter().map(|c| c.0).max().unwrap_or(0);
        let mut chosen: Option<usize> = None;
        for (k, c) in cands.iter().enumerate() {
            let better = match chosen {
                None => true,
                Some(b) => {
                    if max_overlap > 0 {
                        c.0 > 0 && c.0 > cands[b].0
                    } else {
                        c.1 < cands[b].1
                    }
                }
            };
            if better {
                chosen = Some(k);
            }
        }
        let c = cands.get(chosen?)?;
        Some((c.2, c.3.clone(), c.4))
    }

    /// 選択画像と基準画像の重なり割合と、構造スナップを評価できる重なりか。
    /// 表示用の情報で、方式の自動選択には使わない。
    fn snap_info(&self) -> Option<(f32, bool)> {
        let sel = self.selected?;
        let layout = self.layout.as_ref()?;
        let sel_rect = layout.images.get(sel)?.rect;
        let (_, _, ref_rect) = self.pick_reference(sel, layout)?;
        let overlap = sel_rect
            .intersection(&ref_rect)
            .map(|r| r.area())
            .unwrap_or(0);
        let smaller = sel_rect.area().min(ref_rect.area()).max(1);
        let pct = (overlap as f64 / smaller as f64 * 100.0) as f32;
        let structure_ok = stitch_snap::structure_available(sel_rect, ref_rect);
        Some((pct, structure_ok))
    }

    fn snap_failure(&mut self, message: String) {
        self.error = Some(message.clone());
        self.snap_feedback = Some(message);
        self.status = None;
    }

    fn do_snap(&mut self, now: f64) {
        let Some(sel) = self.selected else {
            return;
        };
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let Some(sel_rect) = layout.images.get(sel).map(|li| li.rect) else {
            return;
        };
        if layout.images[sel].error.is_some() || sel_rect.is_empty() {
            self.snap_failure(t!("stitch.snap_unavailable").into_owned());
            return;
        }
        let Some(sel_img) = self.resized.get(sel).and_then(|o| o.clone()) else {
            self.snap_failure(t!("stitch.snap_unavailable").into_owned());
            return;
        };
        if (sel_img.width as i64, sel_img.height as i64) != (sel_rect.w, sel_rect.h) {
            self.snap_failure(t!("stitch.snap_unavailable").into_owned());
            return;
        }
        let Some((_, ref_img, ref_rect)) = self.pick_reference(sel, &layout) else {
            self.snap_failure(t!("stitch.snap_no_reference").into_owned());
            return;
        };
        // 方式はユーザーの選択に従う（自動で他方へ切り替えない）。
        let kind = self.data.snap_kind;
        let Some(outcome) = stitch_snap::snap(&sel_img, &ref_img, sel_rect, ref_rect, kind) else {
            self.snap_failure(t!("stitch.snap_none").into_owned());
            return;
        };
        let old = self.data.images[sel].offset;
        let new = [
            old[0].saturating_add(outcome.delta[0]),
            old[1].saturating_add(outcome.delta[1]),
        ];
        self.data.images[sel].offset = new;
        if !self.refresh_layout() {
            self.data.images[sel].offset = old;
            self.refresh_layout();
            self.snap_failure(t!("stitch.snap_invalid").into_owned());
            return;
        }
        self.error = None;
        let message = snap_status_text(&outcome);
        self.status = Some(message.clone());
        self.snap_feedback = Some(message);
        self.mark_preview_dirty(now);
    }

    // ------------------------------------------------------ エディタ

    pub fn show_editor(&mut self, ui: &mut Ui) {
        let vp = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(vp, Sense::click_and_drag());
        let painter = ui.painter_at(vp);
        painter.rect_filled(vp, 0.0, Color32::from_gray(24));

        let Some(base) = self.base.clone() else {
            painter.text(
                vp.center(),
                egui::Align2::CENTER_CENTER,
                t!("stitch.err_no_base").as_ref(),
                FontId::proportional(16.0),
                Color32::from_gray(140),
            );
            return;
        };

        // ズームが止まってからの経過時間（生画像テクスチャの再生成に使う）。
        let dt = ui.ctx().input(|i| i.stable_dt).min(0.1);
        if (self.view.zoom - self.view.last_zoom).abs() > f32::EPSILON {
            self.view.settle = 0.0;
            self.view.last_zoom = self.view.zoom;
        } else {
            self.view.settle += dt;
        }

        let bbox = self
            .layout
            .as_ref()
            .map(|l| l.bbox)
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| self.base_rect());
        if self.view.needs_fit {
            self.view.fit(vp, bbox);
        }

        self.handle_editor_input(ui, &resp, vp);
        let now = ui.input(|i| i.time);
        if self.preview_dirty && self.drag.is_none() {
            // 初回（プレビューが無い）は待たずに作る。ドラッグ直後など
            // 古いプレビューがあるときだけ 150ms 待つ。
            if self.preview.is_none() || now - self.last_change >= PREVIEW_SETTLE {
                self.rebuild_preview();
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(150));
            }
        }
        self.draw_editor(ui, &painter, vp, &base);

        if self.drag.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if resp.hovered()
            && let Some(pos) = resp.hover_pos()
            && self.hit_test(self.view.screen_to_canvas(vp, pos)).is_some()
        {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
    }

    fn handle_editor_input(&mut self, ui: &mut Ui, resp: &egui::Response, vp: Rect) {
        // パン（右・中ドラッグ）。
        if resp.dragged_by(egui::PointerButton::Secondary) {
            self.view.pan += resp.drag_delta();
        }
        if resp.dragged_by(egui::PointerButton::Middle) {
            self.view.pan += resp.drag_delta();
        }
        // ホイールズーム。
        if resp.hovered() {
            let (scroll, pinch) = ui
                .ctx()
                .input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let mut factor = pinch;
            if scroll != 0.0 {
                factor *= (scroll * 0.0022).exp();
            }
            if factor != 1.0 {
                let anchor = resp.hover_pos().unwrap_or(vp.center());
                self.view.zoom_about(vp, anchor, factor);
            }
        }

        let now = ui.ctx().input(|i| i.time);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            let press = ui
                .ctx()
                .input(|i| i.pointer.press_origin())
                .or_else(|| resp.interact_pointer_pos());
            if let Some(p) = press {
                let c = self.view.screen_to_canvas(vp, p);
                if let Some(i) = self.hit_test(c) {
                    self.selected = Some(i);
                    self.snap_feedback = None;
                    self.drag = Some(DragState {
                        index: i,
                        start_offset: self.data.images[i].offset,
                        start_canvas: c,
                    });
                } else {
                    self.selected = None;
                    self.snap_feedback = None;
                }
            }
        }
        if let Some(drag) = self.drag {
            if resp.dragged_by(egui::PointerButton::Primary)
                && let Some(p) = resp.interact_pointer_pos()
            {
                let c = self.view.screen_to_canvas(vp, p);
                let new = [
                    drag.start_offset[0] + (c.0 - drag.start_canvas.0).round() as i64,
                    drag.start_offset[1] + (c.1 - drag.start_canvas.1).round() as i64,
                ];
                self.drag_move(drag.index, new, now);
            }
            if resp.drag_stopped_by(egui::PointerButton::Primary) {
                self.drag = None;
                self.mark_preview_dirty(now);
            }
        } else if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let c = self.view.screen_to_canvas(vp, p);
            self.selected = self.hit_test(c);
            self.snap_feedback = None;
        }
    }

    fn hit_test(&self, p: (f64, f64)) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let (x, y) = (p.0.floor() as i64, p.1.floor() as i64);
        for i in (0..layout.images.len()).rev() {
            if layout.images[i].rect.contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    fn canvas_rect(&self, vp: Rect, r: RectI) -> Rect {
        Rect::from_min_max(
            self.view.canvas_to_screen(vp, (r.x as f64, r.y as f64)),
            self.view
                .canvas_to_screen(vp, (r.right() as f64, r.bottom() as f64)),
        )
    }

    fn draw_editor(&mut self, ui: &mut Ui, painter: &egui::Painter, vp: Rect, base: &Frame) {
        let dragging = self.drag.is_some();
        let preview_ok = !dragging
            && !self.preview_dirty
            && self.preview.is_some()
            && self
                .preview
                .as_ref()
                .is_some_and(|p| (p.factor as f32) * self.view.zoom <= 2.0);
        if preview_ok {
            self.draw_preview(ui, painter, vp);
        } else {
            self.draw_raw(ui, painter, vp, base);
        }
        self.draw_borders(painter, vp);
    }

    fn draw_preview(&mut self, ui: &mut Ui, painter: &egui::Painter, vp: Rect) {
        let bbox = self
            .layout
            .as_ref()
            .map(|l| l.bbox)
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| self.base_rect());
        let screen = self.canvas_rect(vp, bbox);
        let Some(preview) = &mut self.preview else {
            return;
        };
        let need = preview
            .tex
            .as_ref()
            .is_none_or(|(g, _)| *g != preview.generation);
        if need {
            let color = preview
                .image
                .to_display_image(1, 0, preview.image.max_value());
            let options = egui::TextureOptions {
                magnification: egui::TextureFilter::Nearest,
                minification: egui::TextureFilter::Linear,
                ..Default::default()
            };
            match &mut preview.tex {
                Some((g, tex)) => {
                    tex.set(color, options);
                    *g = preview.generation;
                }
                None => {
                    let tex = ui.ctx().load_texture(
                        format!("stitch_preview_{}", preview.generation),
                        color,
                        options,
                    );
                    preview.tex = Some((preview.generation, tex));
                }
            }
        }
        if let Some((_, tex)) = &preview.tex {
            painter.image(
                tex.id(),
                screen,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }

    fn draw_raw(&mut self, ui: &mut Ui, painter: &egui::Painter, vp: Rect, base: &Frame) {
        let max_side = ui.ctx().input(|i| i.max_texture_side) as u32;
        // 基準画像。
        let base_rect = self.base_rect();
        if base_rect.is_empty() {
            return;
        }
        let base_zoom = self.view.zoom;
        self.ensure_raw_tex(ui, max_side, BaseTexSlot::Base, &base.image, base_zoom);
        if let Some(tex) = &self.base_tex {
            painter.image(
                tex.handle.id(),
                self.canvas_rect(vp, base_rect),
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        let Some(layout) = self.layout.clone() else {
            return;
        };
        let selected = self.selected;
        let mut indices: Vec<usize> = (0..layout.images.len()).collect();
        // 選択画像を最後に描いて見失わないようにする。
        if let Some(sel) = selected {
            indices.retain(|&i| i != sel);
            indices.push(sel);
        }
        for i in indices {
            let li = &layout.images[i];
            if li.rect.is_empty() {
                continue;
            }
            let Some(img) = self.images.get(i).and_then(|o| o.clone()) else {
                continue;
            };
            let effective_zoom = self.view.zoom * li.ratio.max(1e-6) as f32;
            self.ensure_raw_tex(ui, max_side, BaseTexSlot::Added(i), &img, effective_zoom);
            if let Some(tex) = self.tex.get(i).and_then(|t| t.as_ref()) {
                painter.image(
                    tex.handle.id(),
                    self.canvas_rect(vp, li.rect),
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
    }

    fn ensure_raw_tex(
        &mut self,
        ui: &mut Ui,
        max_side: u32,
        slot: BaseTexSlot,
        img: &Arc<Gray16>,
        effective_zoom: f32,
    ) {
        let level = view::ideal_level(effective_zoom, img.width, img.height, max_side);
        let existing = match slot {
            BaseTexSlot::Base => self.base_tex.as_ref(),
            BaseTexSlot::Added(i) => self.tex.get(i).and_then(|t| t.as_ref()),
        };
        if let Some(tex) = existing
            && tex.level == level
        {
            return;
        }
        // 既存テクスチャがある場合は、ズームが落ち着くまで引き伸ばして使う。
        if existing.is_some() && self.view.settle < TEXTURE_SETTLE {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
            return;
        }
        let color = img.to_display_image(level, 0, img.max_value());
        let options = egui::TextureOptions {
            magnification: egui::TextureFilter::Nearest,
            minification: egui::TextureFilter::Linear,
            ..Default::default()
        };
        let name = match slot {
            BaseTexSlot::Base => format!("stitch_base_{}", self.index),
            BaseTexSlot::Added(i) => format!("stitch_src_{}_{}", self.index, i),
        };
        match slot {
            BaseTexSlot::Base => match self.base_tex.as_mut() {
                Some(tex) => {
                    tex.handle.set(color, options);
                    tex.level = level;
                }
                None => {
                    let handle = ui.ctx().load_texture(name, color, options);
                    self.base_tex = Some(RawTex { level, handle });
                }
            },
            BaseTexSlot::Added(i) => {
                if i >= self.tex.len() {
                    return;
                }
                match self.tex[i].as_mut() {
                    Some(tex) => {
                        tex.handle.set(color, options);
                        tex.level = level;
                    }
                    None => {
                        let handle = ui.ctx().load_texture(name, color, options);
                        self.tex[i] = Some(RawTex { level, handle });
                    }
                }
            }
        }
    }

    fn draw_borders(&self, painter: &egui::Painter, vp: Rect) {
        let Some(layout) = &self.layout else {
            return;
        };
        // 基準画像の枠。
        let base = self.canvas_rect(vp, layout.base);
        painter.rect_stroke(
            base,
            0.0,
            Stroke::new(1.0, Color32::from_gray(120)),
            egui::StrokeKind::Outside,
        );
        draw_tag(
            painter,
            base.left_top() + Vec2::new(3.0, 3.0),
            t!("stitch.base_tag").as_ref(),
            Color32::from_gray(180),
        );

        for (i, li) in layout.images.iter().enumerate() {
            if li.rect.is_empty() {
                continue;
            }
            let rect = self.canvas_rect(vp, li.rect);
            let selected = self.selected == Some(i);
            let stroke = if selected {
                Stroke::new(2.5, COLOR_SELECTED)
            } else {
                Stroke::new(1.0, Color32::from_gray(150))
            };
            painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Outside);
            let (short, color) = self.badge_short(i);
            draw_tag(
                painter,
                rect.left_top() + Vec2::new(3.0, 3.0),
                short.as_ref(),
                color,
            );
        }
    }

    fn badge_short(&self, i: usize) -> (String, Color32) {
        let im = &self.data.images[i];
        if self.images.get(i).is_some_and(|o| o.is_none()) {
            return ("!".to_owned(), COLOR_ERROR);
        }
        let Some(base_nm) = self.base_nm() else {
            return ("px".to_owned(), COLOR_ORIGINAL);
        };
        let Some(added_nm) = im.nm_per_px else {
            return ("px".to_owned(), COLOR_ORIGINAL);
        };
        let Some(r) = stitch::requested_ratio(Some(base_nm), Some(added_nm)) else {
            return ("px".to_owned(), COLOR_ORIGINAL);
        };
        if !stitch::ratio_in_range(r) {
            return ("!".to_owned(), COLOR_ERROR);
        }
        (format!("×{r:.2}"), COLOR_ALIGNED)
    }

    fn rebuild_preview(&mut self) {
        let Some(layout) = &self.layout else {
            self.preview = None;
            self.preview_dirty = false;
            return;
        };
        if !layout.is_valid() {
            self.preview = None;
            self.preview_dirty = false;
            return;
        }
        let Some(base) = &self.base else {
            self.preview = None;
            self.preview_dirty = false;
            return;
        };
        let mut sources = vec![base.image.clone()];
        let mut rects = vec![layout.base];
        for i in 0..layout.images.len() {
            let Some(img) = self.resized.get(i).and_then(|o| o.clone()) else {
                self.preview = None;
                self.preview_dirty = false;
                return;
            };
            sources.push(img);
            rects.push(layout.images[i].rect);
        }
        let factor = stitch::preview_factor(layout.bbox);
        let generation = self.preview.as_ref().map(|p| p.generation + 1).unwrap_or(1);
        self.preview =
            stitch::build_preview(&sources, &rects, self.data.blend).map(|image| PreviewState {
                image,
                factor,
                generation,
                tex: None,
            });
        self.preview_dirty = false;
    }

    // ------------------------------------------------------ キーボード

    pub fn handle_shortcuts(&mut self, ctx: &Context) {
        if !self.open || self.confirm_cancel || ctx.egui_wants_keyboard_input() {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.selected = None;
            self.snap_feedback = None;
        }
        let Some(sel) = self.selected else {
            return;
        };
        if sel >= self.data.images.len() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let (left, right, up, down, delete, shift) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::Delete),
                i.modifiers.shift,
            )
        });
        if delete {
            self.remove_image(sel, now);
            return;
        }
        let step = if shift { 10 } else { 1 };
        let mut off = self.data.images[sel].offset;
        if left {
            off[0] -= step;
        }
        if right {
            off[0] += step;
        }
        if up {
            off[1] -= step;
        }
        if down {
            off[1] += step;
        }
        if off != self.data.images[sel].offset {
            self.drag_move(sel, off, now);
        }
    }

    // ------------------------------------------------------ 確認モーダル

    pub fn show_confirm_modal(&mut self, ctx: &Context, doc: &mut Document) {
        if !self.confirm_cancel || !self.open {
            return;
        }
        let mut confirmed = false;
        let mut keep = false;
        egui::Modal::new(egui::Id::new("stitch_cancel_confirm")).show(ctx, |ui| {
            ui.strong(t!("stitch.cancel_title").as_ref());
            ui.add_space(4.0);
            ui.label(t!("stitch.cancel_confirm").as_ref());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(t!("mm.yes").as_ref()).clicked() {
                    confirmed = true;
                }
                if ui.button(t!("mm.no").as_ref()).clicked() {
                    keep = true;
                }
            });
        });
        if confirmed || keep {
            self.confirm_cancel = false;
        }
        if confirmed {
            self.revert(doc);
        }
    }

    pub fn status_line(&self, digits: u8) -> String {
        let base = self
            .base
            .as_ref()
            .and_then(|f| f.scale)
            .map(|s| s.describe(digits))
            .unwrap_or_else(|| t!("status.no_scale").into_owned());
        let count = self.data.images.len();
        let (w, h) = self.layout.as_ref().map(|l| l.output).unwrap_or((0, 0));
        let selected = self
            .selected
            .and_then(|i| self.data.images.get(i))
            .map(|im| {
                t!(
                    "stitch.status_selected",
                    name = file_label(&im.path),
                    x = im.offset[0],
                    y = im.offset[1]
                )
                .into_owned()
            })
            .unwrap_or_else(|| t!("stitch.no_selection").into_owned());
        t!(
            "stitch.status_line",
            base = base,
            count = count,
            w = w,
            h = h,
            selected = selected
        )
        .into_owned()
    }
}

enum BaseTexSlot {
    Base,
    Added(usize),
}

enum RowAction {
    Move(isize),
    Remove,
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| IMAGE_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn snap_status_text(outcome: &SnapOutcome) -> String {
    let dx = outcome.delta[0];
    let dy = outcome.delta[1];
    let score = format!("{:.2}", outcome.score);
    match outcome.kind {
        SnapKind::Structure => t!(
            "stitch.snap_done_structure",
            dx = dx,
            dy = dy,
            score = score
        )
        .into_owned(),
        SnapKind::Periodic => {
            t!("stitch.snap_done_periodic", dx = dx, dy = dy, score = score).into_owned()
        }
    }
}

fn draw_tag(painter: &egui::Painter, pos: Pos2, text: &str, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(11.0), color);
    let rect = Rect::from_min_size(pos, galley.size() + Vec2::new(6.0, 2.0));
    painter.rect_filled(rect, 2.0, Color32::from_black_alpha(170));
    painter.galley(pos + Vec2::new(3.0, 1.0), galley, color);
}

impl EditorView {
    fn fit(&mut self, vp: Rect, bbox: RectI) {
        if bbox.is_empty() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
            self.needs_fit = false;
            self.last_zoom = 1.0;
            self.settle = 0.0;
            return;
        }
        let bw = bbox.w as f32;
        let bh = bbox.h as f32;
        let zoom = (vp.width() / bw).min(vp.height() / bh) * 0.92;
        self.zoom = zoom.clamp(view::MIN_ZOOM, view::MAX_ZOOM);
        self.pan = Vec2::new(
            (vp.width() - bw * self.zoom) / 2.0,
            (vp.height() - bh * self.zoom) / 2.0,
        ) - Vec2::new(bbox.x as f32, bbox.y as f32) * self.zoom;
        self.needs_fit = false;
        self.last_zoom = self.zoom;
        self.settle = 0.0;
    }

    fn canvas_to_screen(&self, vp: Rect, p: (f64, f64)) -> Pos2 {
        vp.min + self.pan + Vec2::new(p.0 as f32, p.1 as f32) * self.zoom
    }

    fn screen_to_canvas(&self, vp: Rect, pos: Pos2) -> (f64, f64) {
        let v = (pos - vp.min - self.pan) / self.zoom;
        (v.x as f64, v.y as f64)
    }

    fn zoom_about(&mut self, vp: Rect, anchor: Pos2, factor: f32) {
        let new_zoom = (self.zoom * factor).clamp(view::MIN_ZOOM, view::MAX_ZOOM);
        let rel = anchor - vp.min;
        let canvas = (rel - self.pan) / self.zoom;
        self.pan = rel - canvas * new_zoom;
        self.zoom = new_zoom;
    }
}
