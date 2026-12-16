//! アプリ本体。ツールバー / タブ / 画像表示 / コマンドリストの組み立て。

use std::path::PathBuf;

use egui::Ui;

use rust_i18n::t;

use crate::command::{
    Command, CommandCategory, CommandItem, Filter, FilterKind, HistoryFile, IMAGE_EXTENSIONS,
    ResultFormat, load_image,
};
use crate::dialogs::{
    ExportDialog, ExportResultDialog, FilterDialog, LevelsDialog, RotateDialog, ScaleDialog,
    SettingsDialog,
};
use crate::document::{Document, SourceCache, prune_source_cache};
use crate::measure_mode::MeasureMode;
use crate::metadata;
use crate::settings::{AnnotationStyle, Settings, format_length};
use crate::stitch_mode::StitchMode;
use crate::view::ViewInfo;

/// UI の描画中に集めて、描画後にまとめて処理する要求。
/// （描画中は `self` の一部を借りているため、その場では実行できない）
enum Action {
    PickImage,
    OpenPath(PathBuf),
    NewScale,
    NewRotate,
    NewLevels,
    NewFilter(Filter),
    NewMeasure,
    NewStitch,
    NewExport,
    NewExportResult,
    EditCommand(usize),
    ToggleCommand(usize),
    DeleteCommand(usize),
    MoveCommand(usize, isize),
    SelectCommand(usize, SelectMode),
    ClearSelection,
    CopyCommands,
    PasteCommands,
    /// 画像出力・結果出力コマンドのファイル保存だけを行う（表示は常に最新）。
    ExportOutputs,
    ReloadSources,
    /// 上書き保存。ファイルが無ければ「名前を付けて保存」になる。
    Save,
    /// 名前を付けて保存...
    SaveAs,
    OpenHistory,
    /// 最近使ったファイルを開く（`settings.recent` の添字）。
    OpenRecent(usize),
    /// 最近使ったファイルの一覧を空にする。
    ClearRecent,
    ExportImage,
    OpenSettings,
    SwitchTab(usize),
    CloseTab(usize),
    Quit,
}

/// 保存のしかた。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    /// ファイルがあれば上書き、無ければ名前を付けて保存。
    Save,
    /// 常に保存先を尋ねる。
    SaveAs,
}

/// 保存していない変更があるまま閉じようとしている対象。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    Tab(usize),
    Quit,
}

/// 「保存しますか？」の確認待ち。`doc` が確認中のタブ。
#[derive(Clone, Copy)]
struct PendingClose {
    target: CloseTarget,
    doc: usize,
}

/// 保存確認の選択肢。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseChoice {
    Save,
    Discard,
    Cancel,
}

/// リストの行をクリックしたときの選択のしかた。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectMode {
    /// その行だけを選ぶ。
    Only,
    /// Ctrl クリック: 選択を足し引きする。
    Toggle,
    /// Shift クリック: 起点からの範囲を選ぶ。
    Range,
}

pub struct TemApp {
    docs: Vec<Document>,
    active: usize,
    /// デコード済みファイルの共有キャッシュ。再計算でディスクを叩き直さないため。
    cache: SourceCache,
    scale_dialog: ScaleDialog,
    rotate_dialog: RotateDialog,
    levels_dialog: LevelsDialog,
    filter_dialog: FilterDialog,
    export_dialog: ExportDialog,
    export_result_dialog: ExportResultDialog,
    measure_mode: MeasureMode,
    stitch_mode: StitchMode,
    /// アプリ全体の設定（表示桁数など）。eframe の persistence で保存される。
    settings: Settings,
    settings_dialog: SettingsDialog,
    help_open: bool,
    about_open: bool,
    /// ライセンス全文の表示。
    license_open: bool,
    /// .nmjson ファイル関連付けの案内ダイアログ。
    assoc_open: bool,
    /// 編集中にタブ切り替えを試みたときの警告。編集中なら切り替えず、
    /// ポップアップを出して操作を無効化する。
    tab_switch_warning: Option<usize>,
    /// 「保存しますか？」の確認待ち。確認が終わるまで閉じるのを保留する。
    pending_close: Option<PendingClose>,
    /// 終了の確認が済み、実際にウィンドウを閉じる段階か。
    /// 閉じる要求を横取りして確認を出し直さないための印。
    quit_confirmed: bool,
    status: String,
    error: Option<String>,
    /// コマンドのコピー用。タブをまたいで貼り付けられるようにアプリ側で持つ。
    clipboard: Vec<CommandItem>,
    /// ステータスバーは画像表示より先に描くので、1 フレーム前の値を使う。
    last_hover: ViewInfo,
}

impl TemApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup_files: Vec<PathBuf>) -> Self {
        crate::fonts::install_japanese_font(&cc.egui_ctx);
        // 保存済みの言語設定を翻訳へ反映し、ウィンドウタイトルも言語に合わせる。
        let mut settings = Settings::load(cc.storage);
        // 「最近使ったファイル」はコマンド履歴だけ。以前の版が記録した画像などを落とす。
        settings
            .recent
            .retain(|path| is_history_file(std::path::Path::new(path)));
        rust_i18n::set_locale(settings.language.code());
        cc.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(t!("app.title").into_owned()));
        let mut app = Self {
            docs: vec![Document::new(t!("tab.empty"))],
            active: 0,
            cache: SourceCache::new(),
            scale_dialog: ScaleDialog::default(),
            rotate_dialog: RotateDialog::default(),
            levels_dialog: LevelsDialog::default(),
            filter_dialog: FilterDialog::default(),
            export_dialog: ExportDialog::default(),
            export_result_dialog: ExportResultDialog::default(),
            measure_mode: MeasureMode::default(),
            stitch_mode: StitchMode::default(),
            settings,
            settings_dialog: SettingsDialog::default(),
            help_open: false,
            about_open: false,
            license_open: false,
            assoc_open: false,
            tab_switch_warning: None,
            pending_close: None,
            quit_confirmed: false,
            status: t!("status.initial").into_owned(),
            error: None,
            clipboard: Vec::new(),
            last_hover: ViewInfo::default(),
        };
        for path in startup_files {
            app.open_path(path);
        }
        app
    }

    fn doc(&self) -> &Document {
        &self.docs[self.active]
    }

    fn doc_mut(&mut self) -> &mut Document {
        &mut self.docs[self.active]
    }

    fn has_image(&self) -> bool {
        self.doc().result().is_some()
    }

    /// 開いたファイルを今のタブに入れてよいか（中身も未保存の変更も無いときだけ）。
    fn active_tab_is_reusable(&self) -> bool {
        let doc = self.doc();
        doc.is_empty() && !doc.is_modified()
    }

    // ------------------------------------------------------------- 描画

    fn ui_menu_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button(t!("menu.file").as_ref(), |ui| {
                    if ui.button(t!("menu.insert_image").as_ref()).clicked() {
                        actions.push(Action::PickImage);
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add(
                            egui::Button::new(t!("menu.open_history").as_ref())
                                .shortcut_text("Ctrl+O"),
                        )
                        .clicked()
                    {
                        actions.push(Action::OpenHistory);
                        ui.close();
                    }
                    ui.menu_button(t!("menu.recent").as_ref(), |ui| {
                        if self.settings.recent.is_empty() {
                            ui.add_enabled(
                                false,
                                egui::Button::new(t!("menu.recent_empty").as_ref()),
                            );
                        } else {
                            for (i, entry) in self.settings.recent.iter().enumerate() {
                                let path = std::path::Path::new(entry);
                                // パスは 1 行で出し、全体はツールチップで見せる。
                                // 折り返すとファイル名が読みにくいので折り返さない。
                                let label = recent_label(ui, path);
                                if ui
                                    .add(
                                        egui::Button::new(label)
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                    )
                                    .on_hover_text(path.to_string_lossy())
                                    .clicked()
                                {
                                    actions.push(Action::OpenRecent(i));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button(t!("menu.recent_clear").as_ref()).clicked() {
                                actions.push(Action::ClearRecent);
                                ui.close();
                            }
                        }
                    });
                    ui.separator();
                    if ui
                        .add(egui::Button::new(t!("menu.save").as_ref()).shortcut_text("Ctrl+S"))
                        .on_hover_text(t!("menu.save_hover").as_ref())
                        .clicked()
                    {
                        actions.push(Action::Save);
                        ui.close();
                    }
                    if ui
                        .add(
                            egui::Button::new(t!("menu.save_as").as_ref())
                                .shortcut_text("Ctrl+Shift+S"),
                        )
                        .clicked()
                    {
                        actions.push(Action::SaveAs);
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            self.has_image(),
                            egui::Button::new(t!("menu.export_image").as_ref()),
                        )
                        .clicked()
                    {
                        actions.push(Action::ExportImage);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(t!("menu.settings").as_ref()).clicked() {
                        actions.push(Action::OpenSettings);
                        ui.close();
                    }
                    if ui
                        .add(
                            egui::Button::new(t!("menu.close_tab").as_ref())
                                .shortcut_text("Ctrl+W"),
                        )
                        .clicked()
                    {
                        actions.push(Action::CloseTab(self.active));
                        ui.close();
                    }
                    if ui.button(t!("menu.quit").as_ref()).clicked() {
                        actions.push(Action::Quit);
                        ui.close();
                    }
                });

                ui.menu_button(t!("menu.command").as_ref(), |ui| {
                    ui.menu_button(t!("menu.input").as_ref(), |ui| {
                        if ui.button(t!("menu.insert_image").as_ref()).clicked() {
                            actions.push(Action::PickImage);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.scale_settings").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewScale);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.stitch").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewStitch);
                            ui.close();
                        }
                    });
                    ui.menu_button(t!("menu.preprocess").as_ref(), |ui| {
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.rotate").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewRotate);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.levels").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewLevels);
                            ui.close();
                        }
                        ui.menu_button(t!("menu.filter").as_ref(), |ui| {
                            for (name, kind) in [
                                (
                                    t!("menu.filter_gaussian").as_ref(),
                                    FilterKind::GaussianBlur,
                                ),
                                (t!("menu.filter_median").as_ref(), FilterKind::Median),
                                (t!("menu.filter_unsharp").as_ref(), FilterKind::UnsharpMask),
                            ] {
                                if ui
                                    .add_enabled(self.has_image(), egui::Button::new(name))
                                    .clicked()
                                {
                                    actions.push(Action::NewFilter(Filter::default_of(kind)));
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.menu_button(t!("menu.analysis").as_ref(), |ui| {
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.measure").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewMeasure);
                            ui.close();
                        }
                    });
                    ui.menu_button(t!("menu.output").as_ref(), |ui| {
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.image_output").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewExport);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                self.has_image(),
                                egui::Button::new(t!("menu.result_output").as_ref()),
                            )
                            .clicked()
                        {
                            actions.push(Action::NewExportResult);
                            ui.close();
                        }
                    });

                    ui.separator();
                    if ui
                        .add_enabled(
                            self.doc().has_selection(),
                            egui::Button::new(t!("menu.copy").as_ref()).shortcut_text("Ctrl+C"),
                        )
                        .clicked()
                    {
                        actions.push(Action::CopyCommands);
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.clipboard.is_empty(),
                            egui::Button::new(t!("menu.paste").as_ref()).shortcut_text("Ctrl+V"),
                        )
                        .on_hover_text(t!("menu.paste_hover").as_ref())
                        .clicked()
                    {
                        actions.push(Action::PasteCommands);
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            self.doc().has_selection(),
                            egui::Button::new(t!("menu.clear_selection").as_ref()),
                        )
                        .clicked()
                    {
                        actions.push(Action::ClearSelection);
                        ui.close();
                    }

                    ui.separator();
                    if ui
                        .add(
                            egui::Button::new(t!("menu.export_files").as_ref()).shortcut_text("F5"),
                        )
                        .on_hover_text(t!("menu.export_files_hover").as_ref())
                        .clicked()
                    {
                        actions.push(Action::ExportOutputs);
                        ui.close();
                    }
                    if ui
                        .button(t!("menu.reload_sources").as_ref())
                        .on_hover_text(t!("menu.reload_hover").as_ref())
                        .clicked()
                    {
                        actions.push(Action::ReloadSources);
                        ui.close();
                    }
                });

                ui.menu_button(t!("menu.help").as_ref(), |ui| {
                    if ui.button(t!("menu.how_to").as_ref()).clicked() {
                        self.help_open = true;
                        ui.close();
                    }
                    if ui.button(t!("menu.association").as_ref()).clicked() {
                        self.assoc_open = true;
                        ui.close();
                    }
                    if ui.button(t!("menu.about").as_ref()).clicked() {
                        self.about_open = true;
                        ui.close();
                    }
                    if ui.button(t!("menu.license").as_ref()).clicked() {
                        self.license_open = true;
                        ui.close();
                    }
                });
            });
        });
    }

    fn ui_tab_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        egui::Panel::top("tab_bar").show(ui, |ui| {
            egui::ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal(|ui| {
                    for i in 0..self.docs.len() {
                        let selected = i == self.active;
                        let title = self.docs[i].title.clone();
                        // 保存していない変更があるタブは、× の代わりに丸を出す。
                        let modified = self.docs[i].is_modified();
                        let path = self.docs[i].path().map(|p| p.to_path_buf());
                        let hover = match &path {
                            Some(path) => path.to_string_lossy().into_owned(),
                            None => t!("tab.untitled_hover").into_owned(),
                        };
                        let tab = ui.selectable_label(selected, title).on_hover_text(hover);
                        if tab.clicked() && !selected {
                            // 他のコマンド編集中は切り替えない（警告を出して操作を無効化）。
                            // 測長モードは変更が逐次反映されるので、切り替えて閉じてよい。
                            if self.dialog_open() && !self.measure_mode.open {
                                self.tab_switch_warning = Some(i);
                            } else {
                                actions.push(Action::SwitchTab(i));
                            }
                        }
                        if self.tab_close_button(ui, modified) {
                            actions.push(Action::CloseTab(i));
                        }
                        ui.separator();
                    }
                    if ui
                        .button("＋")
                        .on_hover_text(t!("tab.insert_hover").as_ref())
                        .clicked()
                    {
                        actions.push(Action::PickImage);
                    }
                });
            });
        });
    }

    /// タブ右端の閉じるボタン。保存していない変更があるときは × の代わりに
    /// 丸を描き、ホバー中だけ × に戻す（VS Code と同じ見え方）。
    /// 押すと閉じる（未保存なら保存するか確認する）。
    fn tab_close_button(&self, ui: &mut Ui, modified: bool) -> bool {
        let hint = if modified {
            t!("tab.close_unsaved_hover")
        } else {
            t!("tab.close_hover")
        };
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 14.0), egui::Sense::click());
        let resp = resp.on_hover_text(hint.as_ref());
        let hovered = resp.hovered();
        let (text, color) = match (modified, hovered) {
            (true, false) => ("●", ui.visuals().warn_fg_color),
            (_, true) => ("×", ui.visuals().strong_text_color()),
            (false, false) => ("×", ui.visuals().weak_text_color()),
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(11.0),
            color,
        );
        resp.clicked()
    }

    fn ui_status_bar(&mut self, ui: &mut Ui) {
        egui::Panel::bottom("status_bar").show(ui, |ui| {
            // 右に出す文字列は先に作る（両方の閉包で self を借りられないため）。
            let error = self.docs[self.active]
                .error
                .clone()
                .or_else(|| self.stitch_mode.error().map(|s| s.to_owned()))
                .or_else(|| self.error.clone());
            let message = match error {
                Some(err) => egui::RichText::new(err).color(egui::Color32::from_rgb(255, 120, 120)),
                None => egui::RichText::new(self.status.clone()).weak(),
            };

            // 左の情報を先に置き、右のメッセージは残った幅に詰める。
            egui::Sides::new().shrink_right().show(
                ui,
                |ui| self.ui_status_fields(ui),
                |ui| {
                    ui.add(egui::Label::new(message).truncate());
                },
            );
        });
    }

    fn ui_status_fields(&mut self, ui: &mut Ui) {
        let digits = self.settings.length_digits;
        if self.stitch_mode.open {
            ui.add(egui::Label::new(self.stitch_mode.status_line(digits)).truncate());
            ui.separator();
            return;
        }
        let doc = &self.docs[self.active];
        if let Some(frame) = doc.result() {
            let img = &frame.image;
            match frame.scale {
                Some(scale) => {
                    let (extent_unit, ex, ey) = scale.extent(img.width, img.height);
                    ui.label(format!(
                        "{} × {} px  ({} × {} {})",
                        img.width,
                        img.height,
                        format_length(ex, digits),
                        format_length(ey, digits),
                        extent_unit.label()
                    ));
                    ui.separator();
                    ui.label(format!("{:.0} %", doc.view.zoom * 100.0));
                    ui.separator();
                    ui.label(scale.describe(digits))
                        .on_hover_text(t!("status.scale_change_hover").as_ref());
                    ui.separator();
                    // カーソル位置は画素と実寸法の両方を出す。
                    let per_px = scale.per_px();
                    match (self.last_hover.hover_px, self.last_hover.hover_value) {
                        (Some((x, y)), Some(v)) => ui.monospace(format!(
                            "({x}, {y}) px = ({}, {}) {}  I={v}",
                            format_length(x as f64 * per_px, digits),
                            format_length(y as f64 * per_px, digits),
                            scale.unit.label()
                        )),
                        _ => ui.monospace("(-, -)"),
                    };
                }
                None => {
                    // スケール未設定の画像は、実寸法を出さず画素のまま扱う。
                    ui.label(format!("{} × {} px", img.width, img.height));
                    ui.separator();
                    ui.label(format!("{:.0} %", doc.view.zoom * 100.0));
                    ui.separator();
                    ui.label(t!("status.no_scale").as_ref())
                        .on_hover_text(t!("status.no_scale_hover").as_ref());
                    ui.separator();
                    match (self.last_hover.hover_px, self.last_hover.hover_value) {
                        (Some((x, y)), Some(v)) => ui.monospace(format!("({x}, {y}) px  I={v}")),
                        _ => ui.monospace("(-, -)"),
                    };
                }
            }
            ui.separator();
        }
    }

    fn ui_command_panel(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        // 測長モード中は右パネルを測長ツール UI に置き換える。
        if self.measure_mode.open {
            self.measure_mode.show_panel(
                ui,
                &mut self.docs[self.active],
                self.settings.length_digits,
            );
            return;
        }
        // 画像連結モード中は右パネルを連結 UI に置き換える。
        if self.stitch_mode.open {
            let active = self.active;
            let digits = self.settings.length_digits;
            self.stitch_mode
                .show_panel(ui, &mut self.docs[active], &mut self.cache, digits);
            return;
        }
        let has_selection = self.doc().has_selection();
        let can_paste = !self.clipboard.is_empty();

        egui::Panel::right("command_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .show(ui, |ui| {
                // パネル全体を 1 つのスクロール領域にまとめる。ウィンドウが
                // 低くてもヘッダーやコマンド履歴が見切れない。
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(egui::Button::new(t!("menu.export_files").as_ref()))
                                .on_hover_text(t!("panel.output_hover").as_ref())
                                .clicked()
                            {
                                actions.push(Action::ExportOutputs);
                            }
                            ui.label(t!("panel.processes").as_ref());
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    has_selection,
                                    egui::Button::new(t!("menu.copy").as_ref()).small(),
                                )
                                .on_hover_text(t!("panel.copy_hover").as_ref())
                                .clicked()
                            {
                                actions.push(Action::CopyCommands);
                            }
                            if ui
                                .add_enabled(
                                    can_paste,
                                    egui::Button::new(t!("menu.paste").as_ref()).small(),
                                )
                                .on_hover_text(t!("panel.paste_hover").as_ref())
                                .clicked()
                            {
                                actions.push(Action::PasteCommands);
                            }
                            if ui
                                .add_enabled(
                                    has_selection,
                                    egui::Button::new(t!("panel.clear_selection").as_ref()).small(),
                                )
                                .clicked()
                            {
                                actions.push(Action::ClearSelection);
                            }
                        });
                        ui.separator();

                        let doc = &mut self.docs[self.active];
                        if doc.commands.is_empty() {
                            ui.add_space(8.0);
                            ui.weak(t!("panel.no_commands").as_ref());
                            return;
                        }

                        let selection_fill = ui.visuals().selection.bg_fill;
                        let mut global = 0;
                        for cat in CommandCategory::ALL {
                            let count = doc.commands.list(cat).len();
                            ui.add_space(4.0);
                            // カテゴリの見出し。処理はこの並び（入力 → 前処理 →
                            // 解析 → 出力）で実行される。
                            let header = if count > 0 {
                                egui::RichText::new(cat.label()).strong()
                            } else {
                                egui::RichText::new(cat.label()).weak()
                            };
                            ui.label(header);

                            for local in 0..count {
                                let i = global + local;
                                let selected = doc.is_selected(i);
                                // 行の背景は中身の高さが決まってから塗るので、場所だけ先に確保する。
                                let backdrop = ui.painter().add(egui::Shape::Noop);

                                let row = ui.scope(|ui| {
                                    // 右の操作ボタンを先に確保し、余った幅にラベルを詰める。
                                    egui::Sides::new().shrink_left().show(
                                        ui,
                                        |ui| {
                                            let item = doc.commands.get_mut(i).expect("行は範囲内");
                                            let toggled = ui
                                                .checkbox(&mut item.enabled, "")
                                                .on_hover_text(t!("panel.disable_hover").as_ref())
                                                .changed();

                                            let label =
                                                item.command.label(self.settings.length_digits);
                                            let text = if item.enabled {
                                                egui::RichText::new(label)
                                            } else {
                                                egui::RichText::new(label).weak().strikethrough()
                                            };
                                            let resp = ui
                                                .add(
                                                    egui::Label::new(text)
                                                        .truncate()
                                                        .sense(egui::Sense::click()),
                                                )
                                                .on_hover_text(t!("panel.row_hover").as_ref());
                                            (toggled, resp)
                                        },
                                        |ui| {
                                            let mut moved = None;
                                            if ui
                                                .small_button("×")
                                                .on_hover_text(t!("panel.delete").as_ref())
                                                .clicked()
                                            {
                                                moved = Some(Action::DeleteCommand(i));
                                            }
                                            if ui
                                                .small_button("▼")
                                                .on_hover_text(t!("panel.move_down").as_ref())
                                                .clicked()
                                            {
                                                moved = Some(Action::MoveCommand(i, 1));
                                            }
                                            if ui
                                                .small_button("▲")
                                                .on_hover_text(t!("panel.move_up").as_ref())
                                                .clicked()
                                            {
                                                moved = Some(Action::MoveCommand(i, -1));
                                            }
                                            moved
                                        },
                                    )
                                });
                                let ((toggled, resp), moved) = row.inner;

                                if selected {
                                    ui.painter().set(
                                        backdrop,
                                        egui::Shape::rect_filled(
                                            row.response.rect.expand2(egui::vec2(2.0, 1.0)),
                                            3.0,
                                            selection_fill,
                                        ),
                                    );
                                }

                                if resp.double_clicked() {
                                    actions.push(Action::EditCommand(i));
                                } else if resp.clicked() {
                                    let mods = resp.ctx.input(|input| input.modifiers);
                                    let mode = if mods.shift {
                                        SelectMode::Range
                                    } else if mods.command || mods.ctrl {
                                        SelectMode::Toggle
                                    } else {
                                        SelectMode::Only
                                    };
                                    actions.push(Action::SelectCommand(i, mode));
                                }
                                if toggled {
                                    actions.push(Action::ToggleCommand(i));
                                }
                                actions.extend(moved);
                            }
                            global += count;
                        }

                        // リストの下の余白をクリックしたら選択を外す。
                        let rest = ui.available_size();
                        if rest.y > 0.0
                            && ui.allocate_response(rest, egui::Sense::click()).clicked()
                        {
                            actions.push(Action::ClearSelection);
                        }
                    });
            });
    }

    fn ui_help_windows(&mut self, ctx: &egui::Context) {
        let mut help_open = self.help_open;
        egui::Window::new(t!("help.title").as_ref())
            .open(&mut help_open)
            .resizable(true)
            .default_width(700.0)
            .show(ctx, |ui| {
                ui.label(t!("help.drag_drop").as_ref());
                ui.label(t!("help.history_files").as_ref());
                ui.label(t!("help.save_shortcuts").as_ref());
                ui.label(t!("help.zoom").as_ref());
                ui.label(t!("help.pan").as_ref());
                ui.label(t!("help.reopen_params").as_ref());
                ui.label(t!("help.disable_item").as_ref());
                ui.label(t!("help.select_rows").as_ref());
                ui.label(t!("help.copy_paste").as_ref());
                ui.label(t!("help.paste_position").as_ref());
                ui.label(t!("help.category_order").as_ref());
                ui.separator();
                ui.label(t!("help.live_update").as_ref());
                ui.label(t!("help.preview_note").as_ref());
                ui.label(t!("help.change_insert_file").as_ref());
                ui.label(t!("help.export_note").as_ref());
                ui.label(t!("help.reload_sources").as_ref());
                ui.separator();
                ui.label(t!("help.auto_scale").as_ref());
                ui.label(t!("help.manual_scale").as_ref());
                ui.separator();
                ui.label(t!("help.filters").as_ref());
                ui.separator();
                ui.label(t!("help.stitch_intro").as_ref());
                ui.label(t!("help.stitch_drag").as_ref());
                ui.label(t!("help.stitch_scale").as_ref());
                ui.label(t!("help.stitch_blend").as_ref());
                ui.label(t!("help.stitch_snap").as_ref());
                ui.label(t!("help.stitch_limit").as_ref());
                ui.separator();
                ui.label(t!("help.measure_intro").as_ref());
                ui.label(t!("help.measure_create").as_ref());
                ui.label(t!("help.measure_undo").as_ref());
                ui.label(t!("help.measure_snap").as_ref());
                ui.label(t!("help.measure_select_move").as_ref());
                ui.label(t!("help.measure_range_select").as_ref());
                ui.label(t!("help.measure_fitting").as_ref());
                ui.label(t!("help.measure_fit_edit").as_ref());
                ui.label(t!("help.measure_duplicate").as_ref());
                ui.label(t!("help.measure_duplicate_group").as_ref());
                ui.label(t!("help.measure_duplicate_ctrl").as_ref());
                ui.label(t!("help.measure_delete").as_ref());
                ui.label(t!("help.export_image_note").as_ref());
                ui.label(t!("help.export_result_note").as_ref());
                ui.label(t!("help.annotation_settings").as_ref());
                ui.label(t!("help.fit_region_note").as_ref());
                ui.label(t!("help.pan_zoom_again").as_ref());
            });
        self.help_open = help_open;

        let mut about_open = self.about_open;
        egui::Window::new(t!("about.title").as_ref())
            .open(&mut about_open)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("NanoMeasure {}", env!("CARGO_PKG_VERSION")));
                ui.label(t!("about.description").as_ref());
                ui.label(t!("about.bit_depth").as_ref());
                ui.label(t!("about.license").as_ref());
            });
        self.about_open = about_open;

        let mut license_open = self.license_open;
        egui::Window::new(t!("license.title").as_ref())
            .open(&mut license_open)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(400.0)
                    .show(ui, |ui| {
                        ui.monospace(include_str!("../LICENSE"));
                    });
            });
        self.license_open = license_open;

        let mut assoc_open = self.assoc_open;
        let mut save_requested = false;
        let mut close_requested = false;
        egui::Window::new(t!("assoc.title").as_ref())
            .open(&mut assoc_open)
            .resizable(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(t!("assoc.intro").as_ref());
                ui.add_space(4.0);
                ui.label(t!("assoc.step1").as_ref());
                ui.label(t!("assoc.step2").as_ref());
                ui.label(t!("assoc.step3").as_ref());
                if cfg!(debug_assertions) {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 170, 90),
                        t!("assoc.dev_warning").as_ref(),
                    );
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(t!("assoc.exe_label").as_ref());
                    match std::env::current_exe() {
                        Ok(exe) => {
                            ui.monospace(exe.to_string_lossy());
                        }
                        Err(_) => {
                            ui.weak(t!("assoc.exe_unavailable").as_ref());
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(t!("assoc.save_reg").as_ref()).clicked() {
                        save_requested = true;
                    }
                    if ui.button(t!("assoc.close").as_ref()).clicked() {
                        close_requested = true;
                    }
                });
            });
        self.assoc_open = assoc_open;
        if close_requested {
            self.assoc_open = false;
        }
        if save_requested {
            self.save_assoc_reg();
        }
    }

    // ------------------------------------------------------- アクション処理

    fn handle(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::PickImage => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter(t!("dialogs.filter_image").as_ref(), IMAGE_EXTENSIONS)
                    .set_title(t!("dialogs.title_insert").as_ref())
                    .pick_file()
                {
                    self.insert_image(path);
                }
            }
            Action::OpenPath(path) => self.open_path(path),
            Action::NewScale => {
                self.close_dialogs();
                let index = self.active;
                self.scale_dialog.open_new(&mut self.docs[index]);
            }
            Action::NewRotate => {
                self.close_dialogs();
                let index = self.active;
                self.rotate_dialog.open_new(&mut self.docs[index]);
            }
            Action::NewLevels => {
                self.close_dialogs();
                let index = self.active;
                self.levels_dialog.open_new(&mut self.docs[index]);
            }
            Action::NewFilter(filter) => {
                self.close_dialogs();
                let index = self.active;
                self.filter_dialog.open_new(&mut self.docs[index], filter);
            }
            Action::NewMeasure => {
                let index = self.active;
                self.close_dialogs();
                self.measure_mode.open_new(&mut self.docs[index], index);
            }
            Action::NewStitch => {
                let index = self.active;
                self.close_dialogs();
                if let Err(e) =
                    self.stitch_mode
                        .open_new(&mut self.docs[index], index, &mut self.cache)
                {
                    self.error = Some(e);
                }
            }
            Action::NewExport => {
                let index = self.active;
                self.close_dialogs();
                self.export_dialog.open_new(&mut self.docs[index]);
            }
            Action::NewExportResult => {
                let index = self.active;
                self.close_dialogs();
                self.export_result_dialog.open_new(&mut self.docs[index]);
            }
            Action::OpenSettings => self.settings_dialog.open = true,
            Action::EditCommand(i) => self.edit_command(i),
            Action::ToggleCommand(i) => self.doc_mut().invalidate_from(i),
            Action::DeleteCommand(i) => {
                self.close_dialogs();
                self.doc_mut().remove_command(i);
            }
            Action::MoveCommand(i, delta) => {
                self.close_dialogs();
                self.doc_mut().move_command(i, delta);
            }
            Action::SelectCommand(i, mode) => {
                let doc = self.doc_mut();
                match mode {
                    SelectMode::Only => doc.select_only(i),
                    SelectMode::Toggle => doc.toggle_selection(i),
                    SelectMode::Range => doc.select_range_to(i),
                }
            }
            Action::ClearSelection => self.doc_mut().clear_selection(),
            Action::CopyCommands => self.copy_commands(),
            Action::PasteCommands => self.paste_commands(),
            Action::ExportOutputs => {
                // 連結モード中は未確定の作業コピーを先に確定してから出力する。
                if self.stitch_mode.open {
                    self.close_dialogs();
                }
                // 表示は常に最新に保たれているので、ここではファイル出力だけを
                // 行う。万一未反映の変更が残っていれば、出力前に計算しておく。
                let active = self.active;
                if self.docs[active].is_dirty() {
                    self.docs[active].recompute(&mut self.cache);
                }
                self.run_exports();
                ctx.request_repaint();
            }
            Action::ReloadSources => {
                // 連結モード中は作業コピーを確定してから読み直す（セッションが
                // 古い入力フレームを持ち続けないようにする）。
                if self.stitch_mode.open {
                    self.close_dialogs();
                }
                // 元ファイルを読み直したいときだけキャッシュを捨てる。
                self.cache.clear();
                let active = self.active;
                self.docs[active].invalidate_all();
                self.docs[active].recompute(&mut self.cache);
                self.status = t!("status.reloaded").into_owned();
                ctx.request_repaint();
            }
            Action::Save => {
                if self.stitch_mode.open {
                    self.close_dialogs();
                }
                let index = self.active;
                self.save_doc(index, SaveKind::Save);
            }
            Action::SaveAs => {
                if self.stitch_mode.open {
                    self.close_dialogs();
                }
                let index = self.active;
                self.save_doc(index, SaveKind::SaveAs);
            }
            Action::OpenHistory => self.open_history(),
            Action::OpenRecent(index) => self.open_recent(index),
            Action::ClearRecent => {
                self.settings.clear_recent();
                self.status = t!("status.recent_cleared").into_owned();
            }
            Action::ExportImage => {
                if self.stitch_mode.open {
                    self.close_dialogs();
                }
                self.export_image();
            }
            Action::SwitchTab(i) => {
                // ダイアログ・測長モードは開いたタブのコマンド添字を持つので、
                // 切り替える前に（元のタブで）閉じる。測長モードの変更は
                // ライブ反映済みなので、ここで破棄せずそのまま残す。
                let measure_was_open = self.measure_mode.open;
                let stitch_was_open = self.stitch_mode.open;
                if self.dialog_open() {
                    self.close_dialogs();
                    self.status = if stitch_was_open {
                        t!("status.stitch_mode_ended").into_owned()
                    } else if measure_was_open {
                        t!("status.measure_mode_ended").into_owned()
                    } else {
                        t!("status.tab_switched_discard").into_owned()
                    };
                }
                self.active = i.min(self.docs.len() - 1);
            }
            Action::CloseTab(i) => self.begin_close(ctx, CloseTarget::Tab(i)),
            Action::Quit => self.begin_close(ctx, CloseTarget::Quit),
        }
    }

    /// 開いているダイアログ・測長モードを閉じる。測長モードの変更は既定で
    /// 反映済みなので破棄しない（明示的なキャンセルのときだけ戻す）。
    fn close_dialogs(&mut self) {
        let was_open = self.dialog_open();
        self.scale_dialog.open = false;
        self.rotate_dialog.open = false;
        self.levels_dialog.open = false;
        self.filter_dialog.open = false;
        self.export_dialog.open = false;
        self.export_result_dialog.open = false;
        // 測長モードは開いたタブのコマンド添字を持つので、コマンド構造を
        // 変更する操作の前に閉じる。変更は反映済みなのでそのまま残す。
        if self.measure_mode.open {
            let tab = self.measure_mode.tab;
            self.measure_mode.commit();
            if tab < self.docs.len() {
                // 確定後の値をタブの表示へ反映しておく。
                self.docs[tab].recompute(&mut self.cache);
            }
        }
        // 画像連結モードも、閉じる前に作業コピーをコマンドへ確定する。
        if self.stitch_mode.open {
            let tab = self.stitch_mode.tab;
            if tab < self.docs.len() {
                self.stitch_mode.commit(&mut self.docs[tab]);
                self.docs[tab].recompute(&mut self.cache);
            } else {
                self.stitch_mode.abort();
            }
        }
        if was_open {
            self.docs[self.active].recompute(&mut self.cache);
        }
    }

    /// 測長モードで編集中のコマンドの添字（`tab` のタブで編集中のときだけ）。
    /// そのコマンドは編集セッション側が描くので、確定済みの描画・出力から除く。
    fn measure_editing(&self, tab: usize) -> Option<usize> {
        (self.measure_mode.open && self.measure_mode.tab == tab).then_some(self.measure_mode.index)
    }

    /// パラメータ調整中はプレビューのため、結果を先に進めておく必要がある。
    fn dialog_open(&self) -> bool {
        self.scale_dialog.open
            || self.rotate_dialog.open
            || self.levels_dialog.open
            || self.filter_dialog.open
            || self.export_dialog.open
            || self.export_result_dialog.open
            || self.measure_mode.open
            || self.stitch_mode.open
    }

    fn copy_commands(&mut self) {
        let doc = self.doc();
        let picked: Vec<CommandItem> = doc
            .selected_indices()
            .into_iter()
            .filter_map(|i| doc.commands.get(i).cloned())
            .collect();
        if picked.is_empty() {
            return;
        }
        self.status = t!("status.copied_count", count = picked.len()).into_owned();
        self.clipboard = picked;
    }

    fn paste_commands(&mut self) {
        if self.clipboard.is_empty() {
            return;
        }
        // 編集中のダイアログは対象の添字を持っているので、行が動く前に閉じる。
        self.close_dialogs();
        let items = self.clipboard.clone();
        let count = items.len();
        let doc = self.doc_mut();
        // 貼り付けは各カテゴリのリスト末尾への追加（処理順はカテゴリで固定のため）。
        let indices = doc.extend_commands(items);
        // 貼り付けた行を選択し直しておくと、続けて貼っても位置が分かりやすい。
        doc.select_indices(indices);
        self.status = t!("status.pasted_count", count = count).into_owned();
    }

    fn edit_command(&mut self, index: usize) {
        self.close_dialogs();
        let doc = &mut self.docs[self.active];
        let Some(command) = doc.commands.get(index).map(|c| c.command.clone()) else {
            return;
        };
        match command {
            Command::SetScale { .. } => self.scale_dialog.open_edit(doc, index),
            Command::Rotate { .. } => self.rotate_dialog.open_edit(doc, index),
            Command::Levels { .. } => self.levels_dialog.open_edit(doc, index),
            Command::Filter { .. } => self.filter_dialog.open_edit(doc, index),
            Command::Measure { .. } => {
                let tab = self.active;
                self.measure_mode.open_edit(doc, tab, index)
            }
            Command::Stitch { .. } => {
                let tab = self.active;
                if let Err(e) = self.stitch_mode.open_edit(doc, tab, index, &mut self.cache) {
                    self.error = Some(e);
                }
            }
            Command::ExportImage { .. } => self.export_dialog.open_edit(doc, index),
            Command::ExportResult { .. } => self.export_result_dialog.open_edit(doc, index),
            Command::InsertImage { path } => {
                // 画像挿入の「パラメータ」は読み込むファイルそのもの。
                let mut dialog = rfd::FileDialog::new()
                    .add_filter(t!("dialogs.filter_image").as_ref(), IMAGE_EXTENSIONS)
                    .set_title(t!("dialogs.title_change_file").as_ref());
                if let Some(parent) = path.parent() {
                    dialog = dialog.set_directory(parent);
                }
                if let Some(new_path) = dialog.pick_file() {
                    // タブ名は、まだファイルに保存していないときだけ画像名にする
                    // （保存済みなら履歴ファイル名のまま）。
                    if doc.path().is_none() {
                        doc.title = file_label(&new_path);
                    }
                    if let Some(item) = doc.commands.get_mut(index) {
                        item.command = Command::InsertImage { path: new_path };
                    }
                    doc.invalidate_from(index);
                    doc.view.request_fit();
                    // ファイルの差し替えはすぐに表示へ反映する（出力は F5 のときだけ）。
                    doc.recompute(&mut self.cache);
                    prune_source_cache(&mut self.cache);
                }
            }
        }
    }

    /// 起動引数やドロップで渡されたパスを、拡張子で振り分けて開く。
    fn open_path(&mut self, path: PathBuf) {
        if is_history_file(&path) {
            self.open_history_path(path);
        } else {
            self.insert_image(path);
        }
    }

    fn insert_image(&mut self, path: PathBuf) {
        // 画像を確実に開けるか先に確かめてから、タブとコマンドを作る。
        if let Err(e) = load_image(&path, &mut self.cache) {
            self.error = Some(e);
            return;
        }
        self.error = None;
        self.close_dialogs();

        // TIFF タグから画素の実寸法が読めたら、スケール設定コマンドとして残す。
        // 読めなければ何も足さず、スケール未設定 (None) のまま扱う。
        let auto_scale = metadata::read_tiff_scale(&path);

        if !self.active_tab_is_reusable() {
            self.docs.push(Document::new(""));
            self.active = self.docs.len() - 1;
        }
        let doc = &mut self.docs[self.active];
        // タブ名は、まだファイルに保存していないときだけ画像名にする。
        if doc.path().is_none() {
            doc.title = file_label(&path);
        }
        doc.push_command(Command::InsertImage { path });
        if let Some(scale) = auto_scale {
            doc.push_command(Command::scale_from(scale));
        }
        doc.view.request_fit();

        self.status = match auto_scale {
            Some(scale) => t!(
                "status.inserted_with_scale",
                scale = scale.describe(self.settings.length_digits)
            )
            .into_owned(),
            None => t!("status.inserted_no_scale").into_owned(),
        };
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.docs.len() {
            return;
        }
        self.close_dialogs();
        self.docs.remove(index);
        prune_source_cache(&mut self.cache);
        if self.docs.is_empty() {
            self.docs.push(Document::new(t!("tab.empty")));
        }
        self.active = self.active.min(self.docs.len() - 1);
    }

    // ------------------------------------------------------ 保存と閉じる確認

    /// 未保存の変更があれば保存するか尋ねてから閉じる。無ければそのまま閉じる。
    fn begin_close(&mut self, ctx: &egui::Context, target: CloseTarget) {
        // プレビュー中の値を確定させてから、実際に保存される内容で確認する。
        if self.dialog_open() {
            self.close_dialogs();
        }
        match target {
            CloseTarget::Tab(index) => {
                if index >= self.docs.len() {
                    return;
                }
                if self.docs[index].is_modified() {
                    self.pending_close = Some(PendingClose { target, doc: index });
                } else {
                    self.close_tab(index);
                }
            }
            CloseTarget::Quit => match self.next_modified_from(0) {
                Some(doc) => self.pending_close = Some(PendingClose { target, doc }),
                None => self.quit_now(ctx),
            },
        }
    }

    /// `from` 以降で最初に未保存のタブ。
    fn next_modified_from(&self, from: usize) -> Option<usize> {
        (from..self.docs.len()).find(|&i| self.docs[i].is_modified())
    }

    /// 終了の確認が済んだのでウィンドウを閉じる。
    fn quit_now(&mut self, ctx: &egui::Context) {
        self.pending_close = None;
        self.quit_confirmed = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// 閉じる確認の選択を反映する。
    fn resolve_close(&mut self, ctx: &egui::Context, choice: CloseChoice) {
        let Some(pending) = self.pending_close else {
            return;
        };
        match choice {
            CloseChoice::Cancel => self.pending_close = None,
            CloseChoice::Discard => self.close_confirmed(ctx, pending),
            CloseChoice::Save => {
                if self.save_doc(pending.doc, SaveKind::Save) {
                    self.close_confirmed(ctx, pending);
                } else {
                    // 保存先の選択をキャンセルした・保存に失敗したので閉じない。
                    self.pending_close = None;
                }
            }
        }
    }

    /// 保存するか破棄することが決まった後の処理。
    fn close_confirmed(&mut self, ctx: &egui::Context, pending: PendingClose) {
        match pending.target {
            CloseTarget::Tab(index) => {
                self.pending_close = None;
                self.close_tab(index);
            }
            CloseTarget::Quit => match self.next_modified_from(pending.doc + 1) {
                Some(doc) => {
                    self.pending_close = Some(PendingClose {
                        target: CloseTarget::Quit,
                        doc,
                    });
                }
                None => self.quit_now(ctx),
            },
        }
    }

    /// 未保存のまま閉じようとしたときの保存確認。背後の UI は操作できない。
    fn ui_close_prompt(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_close else {
            return;
        };
        if pending.doc >= self.docs.len() {
            self.pending_close = None;
            return;
        }
        let name = self.docs[pending.doc].title.clone();
        let body = match pending.target {
            CloseTarget::Tab(_) => t!("close.body", name = name),
            CloseTarget::Quit => t!("close.body_quit", name = name),
        };
        let mut choice = None;
        let resp = egui::Modal::new(egui::Id::new("close_prompt")).show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.strong(t!("close.title").as_ref());
            ui.add_space(6.0);
            ui.label(body.as_ref());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(t!("close.save").as_ref()).clicked() {
                    choice = Some(CloseChoice::Save);
                }
                if ui.button(t!("close.discard").as_ref()).clicked() {
                    choice = Some(CloseChoice::Discard);
                }
                if ui.button(t!("close.cancel").as_ref()).clicked() {
                    choice = Some(CloseChoice::Cancel);
                }
            });
        });
        // ボタン以外（背景クリック・Esc）はキャンセル扱い。
        let dismissed = resp.should_close();
        if let Some(choice) = choice {
            self.resolve_close(ctx, choice);
        } else if dismissed {
            self.resolve_close(ctx, CloseChoice::Cancel);
        }
    }

    /// アクティブタブの出力コマンド（画像出力・結果出力）を処理順に実行する。
    /// 出力先は各コマンドのテンプレート（`{dir}` / `{filename}` は画像パスから解決）。
    fn run_exports(&mut self) {
        let doc = &self.docs[self.active];
        let skip = self.measure_editing(self.active);
        let digits = self.settings.length_digits;
        let style = AnnotationStyle::for_export(&self.settings);
        let mut saved = Vec::new();
        for (i, item) in doc.commands.iter().enumerate() {
            let result = match &item.command {
                Command::ExportImage { .. } => {
                    crate::export::save_image_export(doc, i, skip, digits, style)
                }
                Command::ExportResult { format, .. } => match format {
                    ResultFormat::Json => crate::export::save_result_json(doc, i),
                    ResultFormat::Csv => crate::export::save_result_csv(doc, i),
                },
                _ => continue,
            };
            match result {
                Ok(Some(path)) => saved.push(path),
                Ok(None) => {}
                Err(e) => {
                    self.error = Some(e);
                    return;
                }
            }
        }
        if saved.is_empty() {
            self.error = None;
            self.status = t!("status.no_output_target").into_owned();
            return;
        }
        self.error = None;
        let names: Vec<String> = saved.iter().map(|p| file_label(p)).collect();
        self.status = t!("status.saved_files", names = names.join(", ")).into_owned();
    }

    /// タブのコマンド履歴をファイルへ書く。「保存」でファイルがまだ無いときは
    /// 「名前を付けて保存」のダイアログを開く（VS Code と同じ挙動）。
    /// 保存できたら true（キャンセル・失敗は false）。
    fn save_doc(&mut self, index: usize, kind: SaveKind) -> bool {
        if index >= self.docs.len() {
            return false;
        }
        let path = match (kind, self.docs[index].path().map(|p| p.to_path_buf())) {
            (SaveKind::Save, Some(path)) => path,
            _ => {
                let mut dialog = rfd::FileDialog::new()
                    .add_filter(t!("dialogs.filter_history").as_ref(), &["nmjson"])
                    .set_file_name(self.suggested_history_name(index))
                    .set_title(t!("dialogs.title_save_history").as_ref());
                if let Some(dir) = self.history_directory(index) {
                    dialog = dialog.set_directory(dir);
                }
                let Some(path) = dialog.save_file() else {
                    return false;
                };
                // 拡張子を付け忘れたときは .nmjson を補う（次回から履歴として開けるように）。
                with_history_extension(path)
            }
        };
        let file = HistoryFile::new(self.docs[index].commands.iter().cloned().collect());
        match file.save(&path) {
            Ok(()) => {
                // 保存したファイルも「最近使ったファイル」として先頭に置く。
                self.remember_recent(&path);
                let doc = &mut self.docs[index];
                // タブ名は保存したファイル名になる（未保存の間は画像名のまま）。
                doc.title = file_label(&path);
                doc.mark_saved(Some(path.clone()));
                self.error = None;
                self.status = t!("status.saved_to", path = file_label(&path)).into_owned();
                true
            }
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    /// 「名前を付けて保存」の初期ファイル名。保存済みならその名前、
    /// 未保存なら読み込んでいる画像の名前から作る。
    fn suggested_history_name(&self, index: usize) -> String {
        if let Some(path) = self.docs[index].path() {
            return file_label(path);
        }
        let stem = inserted_image_path(&self.docs[index])
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if stem.is_empty() {
            "history.nmjson".to_owned()
        } else {
            format!("{stem}.nmjson")
        }
    }

    /// 「名前を付けて保存」の初期フォルダ。保存先 → 画像のフォルダの順に見る。
    fn history_directory(&self, index: usize) -> Option<PathBuf> {
        let doc = &self.docs[index];
        doc.path()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .or_else(|| {
                inserted_image_path(doc)
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
            })
    }

    /// ファイル関連付け用の .reg を rfd で保存する。実行ファイルのパスは
    /// その場で取得して埋め込む（アプリ自身はレジストリを書き換えない）。
    fn save_assoc_reg(&mut self) {
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(_) => {
                self.error = Some(t!("assoc.exe_unavailable").into_owned());
                return;
            }
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter(t!("dialogs.filter_reg").as_ref(), &["reg"])
            .set_file_name("nanomeasure_association.reg")
            .set_title(t!("assoc.title").as_ref())
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, crate::assoc::reg_file_bytes(&exe)) {
            Ok(()) => {
                self.error = None;
                self.status = t!("status.saved_to", path = file_label(&path)).into_owned();
            }
            Err(e) => {
                self.error = Some(
                    t!(
                        "cmd.cannot_save",
                        path = path.to_string_lossy(),
                        error = format!("{e}")
                    )
                    .into_owned(),
                );
            }
        }
    }

    fn open_history(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(t!("dialogs.filter_history").as_ref(), &["nmjson"])
            .set_title(t!("dialogs.title_open_history").as_ref())
            .pick_file()
        else {
            return;
        };
        self.open_history_path(path);
    }

    fn open_history_path(&mut self, path: PathBuf) {
        let file = match HistoryFile::load(&path) {
            Ok(f) => f,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        self.close_dialogs();

        // コマンド履歴（.nmjson）がこのタブのファイルなので、タブ名もその名前にする。
        let mut doc = Document::new(file_label(&path));
        doc.replace_commands(file.commands);
        doc.mark_saved(Some(path.clone()));
        doc.view.request_fit();
        self.remember_recent(&path);

        if self.active_tab_is_reusable() {
            self.docs[self.active] = doc;
        } else {
            self.docs.push(doc);
            self.active = self.docs.len() - 1;
        }
        self.error = None;
        self.status = t!("status.history_opened", name = file_label(&path)).into_owned();
    }

    /// 「最近使ったファイル」に積む。一覧に出すのはコマンド履歴（.nmjson）だけなので、
    /// 画像などは記録しない。
    fn remember_recent(&mut self, path: &std::path::Path) {
        if is_history_file(path) {
            self.settings.push_recent(path);
        }
    }

    /// 最近使ったファイルを開く。一覧はコマンド履歴だけなので、常に履歴として開く。
    /// 消えているファイルは一覧から外す。
    fn open_recent(&mut self, index: usize) {
        let Some(path) = self.settings.recent.get(index).map(PathBuf::from) else {
            return;
        };
        if !is_history_file(&path) || !path.is_file() {
            self.settings.remove_recent(&path);
            self.error =
                Some(t!("status.recent_missing", path = path.to_string_lossy()).into_owned());
            return;
        }
        self.open_history_path(path);
    }

    fn export_image(&mut self) {
        let Some(img) = self.doc().image().cloned() else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG", &["png"])
            .add_filter("TIFF", &["tif", "tiff"])
            .set_file_name("export.png")
            .set_title(t!("dialogs.title_export_image").as_ref())
            .save_file()
        else {
            return;
        };
        // 内部と同じ 16bit グレースケールのまま書き出す。
        match img.to_luma16_buffer().save(&path) {
            Ok(()) => {
                self.error = None;
                self.status = t!("status.exported_to", path = file_label(&path)).into_owned();
            }
            Err(e) => {
                self.error = Some(t!("status.export_failed", error = format!("{e}")).into_owned())
            }
        }
    }

    /// コピー / 貼り付け / 保存 / 出力のキーボード操作。
    /// ダイアログの入力欄と取り合わないよう、ダイアログ表示中は拾わない。
    fn handle_shortcuts(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.dialog_open() || self.pending_close.is_some() {
            return;
        }
        const COPY: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::C);
        const PASTE: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::V);
        const SAVE: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        let save_as = egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::S,
        );
        const OPEN: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::O);
        const CLOSE_TAB: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::W);
        const EXPORT_OUTPUTS: egui::KeyboardShortcut =
            egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::F5);

        if ctx.input_mut(|i| i.consume_shortcut(&COPY)) {
            actions.push(Action::CopyCommands);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&PASTE)) {
            actions.push(Action::PasteCommands);
        }
        // Ctrl+Shift+S を先に見る（Ctrl+S と取り違えないように）。
        if ctx.input_mut(|i| i.consume_shortcut(&save_as)) {
            actions.push(Action::SaveAs);
        } else if ctx.input_mut(|i| i.consume_shortcut(&SAVE)) {
            actions.push(Action::Save);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&OPEN)) {
            actions.push(Action::OpenHistory);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&CLOSE_TAB)) {
            actions.push(Action::CloseTab(self.active));
        }
        if ctx.input_mut(|i| i.consume_shortcut(&EXPORT_OUTPUTS)) {
            actions.push(Action::ExportOutputs);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if self.stitch_mode.open {
            // 連結モード中のドロップは追加画像として扱う。.nmjson は開かない。
            let mut images = Vec::new();
            for path in dropped {
                if is_history_file(&path) {
                    self.error = Some(t!("status.stitch_drop_history").into_owned());
                } else {
                    images.push(path);
                }
            }
            if !images.is_empty() {
                let added = self.stitch_mode.add_paths(images, &mut self.cache);
                if added > 0 {
                    self.status = t!("status.stitch_added", count = added).into_owned();
                }
            }
        } else {
            for path in dropped {
                actions.push(Action::OpenPath(path));
            }
        }

        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(screen, 0.0, egui::Color32::from_black_alpha(140));
            let hint = if self.stitch_mode.open {
                t!("view.drop_hint_stitch")
            } else {
                t!("status.drop_here")
            };
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                hint.as_ref(),
                egui::FontId::proportional(24.0),
                egui::Color32::WHITE,
            );
        }
    }
}

impl eframe::App for TemApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, crate::settings::SETTINGS_KEY, &self.settings);
    }

    /// persistence 有効化で egui 内部状態（スクロール位置など）まで
    /// 保存されないようにする。保存するのはアプリ設定だけ。
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();

        // 未保存の変更があるままウィンドウを閉じようとしたら、いったん止めて
        // 保存するか確認する（確認が済むと `quit_confirmed` でそのまま閉じる）。
        // 画像連結モードは作業コピーをセッション側に持つため、ドキュメントが
        // 未変更でも閉じる前に確定・確認が必要になる。
        if !self.quit_confirmed
            && ctx.input(|i| i.viewport().close_requested())
            && (self.stitch_mode.open || self.docs.iter().any(|d| d.is_modified()))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.begin_close(&ctx, CloseTarget::Quit);
        }

        self.handle_dropped_files(&ctx, &mut actions);

        // 測長モード中にタブが切り替わったら、変更を反映したまま終了する。
        if self.measure_mode.open && self.measure_mode.tab != self.active {
            self.close_dialogs();
            self.status = t!("status.measure_mode_ended").into_owned();
        }
        // 画像連結モードも同じ（通常はタブ切り替え自体を警告で止める）。
        if self.stitch_mode.open && self.stitch_mode.tab != self.active {
            self.close_dialogs();
            self.status = t!("status.stitch_mode_ended").into_owned();
        }

        // コマンドの変更（並べ替え・有効無効・削除・貼り付け・パラメータ編集）は
        // すべて次のフレームで即時反映する。ファイル出力だけを「出力」(F5) で行う。
        let doc = &mut self.docs[self.active];
        if doc.is_dirty() {
            doc.recompute(&mut self.cache);
        }

        self.handle_shortcuts(&ctx, &mut actions);
        // 測長モード中は Ctrl+Z / Shift+Ctrl+Z をツール操作の取り消しに使う。
        if self.measure_mode.open && self.measure_mode.tab < self.docs.len() {
            self.measure_mode
                .handle_shortcuts(&ctx, &mut self.docs[self.measure_mode.tab]);
        }
        // 画像連結モード中は Esc / 矢印キー / Delete を配置編集に使う。
        if self.stitch_mode.open {
            self.stitch_mode.handle_shortcuts(&ctx);
        }
        self.ui_menu_bar(ui, &mut actions);
        self.ui_tab_bar(ui, &mut actions);
        self.ui_status_bar(ui);
        self.ui_command_panel(ui, &mut actions);
        // 連結モードの OK・モード終了でコマンドが変わった場合に備え、
        // 中央表示を描く前にもう一度計算しておく。
        let doc = &mut self.docs[self.active];
        if doc.is_dirty() {
            doc.recompute(&mut self.cache);
        }

        // 表示は読み込んだ画像の輝度のまま（自動コントラストはしない）。
        let index = self.active;
        if self.stitch_mode.open {
            // 画像連結モード中は中央表示を配置エディタに置き換える。
            egui::CentralPanel::no_frame().show(ui, |ui| {
                self.stitch_mode.show_editor(ui);
            });
            self.last_hover = ViewInfo::default();
        } else {
            let range = self.docs[index].display_range();
            let generation = self.docs[index].generation;
            // 測長モード中は画像上の入力（左ドラッグの移動、右ドラッグのパン、
            // ズーム）をすべて measure_mode 側で処理する。
            let interactive = !self.measure_mode.open;
            let skip = self.measure_editing(index);
            let style = AnnotationStyle::for_screen(&self.settings, self.measure_mode.open);
            self.last_hover = egui::CentralPanel::no_frame()
                .show(ui, |ui| {
                    let doc = &mut self.docs[index];
                    let image = doc.image().cloned();
                    let mut info =
                        doc.view
                            .show(ui, image.as_ref(), generation, range, interactive);

                    // 測長オーバーレイ: 後段の回転等で画像が変わっていない
                    // 測長コマンドだけを、そのコマンドの画像座標系で描く。
                    // 測長モードで編集中のコマンドは draw_session 側が描くので
                    // ここではスキップする（二重描画を防ぐ）。
                    // 計算結果は再計算時の段に保持されたものを使う（毎フレーム
                    // フィッティングし直さない）。
                    if let Some(img) = &image {
                        let painter = ui.painter_at(info.vp);
                        for m in doc.measure_overlays(img, skip) {
                            crate::measure_mode::draw_computed(
                                &painter,
                                &info,
                                &m.computed,
                                m.scale,
                                self.settings.length_digits,
                                style,
                            );
                        }
                    }

                    // 測長モード中は編集セッションの描画とツール入力処理を重ねる。
                    if self.measure_mode.open {
                        let painter = ui.painter_at(info.vp);
                        self.measure_mode.draw_session(
                            &painter,
                            &info,
                            doc,
                            self.settings.length_digits,
                            style,
                        );
                        let hover = self.measure_mode.handle_overlay_input(ui, &info, doc);
                        info.hover_px = hover.hover_px;
                        info.hover_value = hover.hover_value;
                    }
                    info
                })
                .inner;
        }

        self.ui_help_windows(&ctx);

        let doc = &mut self.docs[index];
        let digits = self.settings.length_digits;
        self.scale_dialog.show(&ctx, doc, digits);
        self.rotate_dialog.show(&ctx, doc);
        self.levels_dialog.show(&ctx, doc);
        self.filter_dialog.show(&ctx, doc);
        self.export_dialog.show(&ctx, doc);
        self.export_result_dialog.show(&ctx, doc);
        self.settings_dialog.show(&ctx, &mut self.settings);
        if self.measure_mode.open {
            let tab = self.measure_mode.tab;
            if tab < self.docs.len() {
                self.measure_mode
                    .show_confirm_modal(&ctx, &mut self.docs[tab]);
                self.measure_mode.show_fit_popup(&ctx, &mut self.docs[tab]);
            }
        }
        if self.stitch_mode.open {
            let tab = self.stitch_mode.tab;
            if tab < self.docs.len() {
                self.stitch_mode
                    .show_confirm_modal(&ctx, &mut self.docs[tab]);
            }
        }
        // 編集中にタブ切り替えを試みたときの警告。編集が終わっていれば
        // 警告は消す（ポップアップを出しっぱなしにしない）。
        if self.tab_switch_warning.is_some() && !self.dialog_open() {
            self.tab_switch_warning = None;
        }
        if self.tab_switch_warning.is_some() {
            let mut close = false;
            egui::Window::new(t!("tabswitch.title").as_ref())
                .collapsible(false)
                .resizable(false)
                .show(&ctx, |ui| {
                    ui.label(t!("tabswitch.body1").as_ref());
                    ui.label(t!("tabswitch.body2").as_ref());
                    ui.add_space(8.0);
                    if ui.button(t!("tabswitch.close").as_ref()).clicked() {
                        close = true;
                    }
                });
            if close {
                self.tab_switch_warning = None;
            }
        }
        for action in actions {
            self.handle(&ctx, action);
        }
        // 未保存のまま閉じようとしたときの確認（他のどのウィンドウより手前に出す）。
        self.ui_close_prompt(&ctx);
    }
}

fn file_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// タブが読み込んでいる画像のパス（先頭の画像挿入コマンド）。
fn inserted_image_path(doc: &Document) -> Option<&std::path::Path> {
    doc.commands.iter().find_map(|c| match &c.command {
        Command::InsertImage { path } => Some(path.as_path()),
        _ => None,
    })
}

/// 保存先の拡張子を省略したときに .nmjson を補う。
fn with_history_extension(path: PathBuf) -> PathBuf {
    if path.extension().is_some() {
        path
    } else {
        path.with_extension("nmjson")
    }
}

/// 「最近使ったファイル」の 1 行。フルパスを 1 行で出し、幅に収まらない
/// ときはファイル名を残してフォルダ部分の途中を省略する。ファイル名は
/// 通常色、フォルダは弱い色で添える。全体はツールチップで見せる。
fn recent_label(ui: &Ui, path: &std::path::Path) -> egui::text::LayoutJob {
    let font = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .cloned()
        .unwrap_or_default();
    let full = path.to_string_lossy();
    let (dir, name) = split_recent_path(&full);
    let max_width = (ui.ctx().content_rect().width() - 140.0).clamp(220.0, 820.0);
    let display = elide_middle_path(dir, name, max_width, |text| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    });

    let mut job = egui::text::LayoutJob::default();
    // `display` は必ず `name` で終わるので、ファイル名だけ通常色にする。
    let split = display.len().saturating_sub(name.len());
    let (dir_part, name_part) = display.split_at(split);
    if !dir_part.is_empty() {
        job.append(
            dir_part,
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: ui.visuals().weak_text_color(),
                ..Default::default()
            },
        );
    }
    job.append(
        name_part,
        0.0,
        egui::TextFormat {
            font_id: font,
            color: ui.visuals().text_color(),
            ..Default::default()
        },
    );
    job
}

/// パス文字列を「フォルダ（末尾の区切りを含む）」と「ファイル名」に分ける。
/// 区切りが無ければ全体をファイル名として扱う。
fn split_recent_path(full: &str) -> (&str, &str) {
    match full.rfind(['\\', '/']) {
        Some(i) if i + 1 < full.len() => full.split_at(i + 1),
        _ => ("", full),
    }
}

/// フォルダ部分だけを途中省略し、ファイル名は必ず末尾に残す。
/// `measure` は描画幅を返す（テストでは文字数から計算した幅を渡す）。
fn elide_middle_path(
    dir: &str,
    name: &str,
    max_width: f32,
    measure: impl Fn(&str) -> f32,
) -> String {
    let full = format!("{dir}{name}");
    if measure(&full) <= max_width {
        return full;
    }
    let dir_chars: Vec<char> = dir.chars().collect();
    if dir_chars.is_empty() {
        return full;
    }

    let build = |keep: usize| -> String {
        let head_len = keep / 2;
        let tail_len = keep - head_len;
        if keep == 0 {
            return format!("…{name}");
        }
        let head: String = dir_chars[..head_len].iter().collect();
        let tail: String = dir_chars[dir_chars.len() - tail_len..].iter().collect();
        format!("{head}…{tail}{name}")
    };

    // 省略記号を付けてもファイル名が入らないほど狭い場合は、ファイル名を優先。
    if measure(&build(0)) > max_width {
        return name.to_owned();
    }

    // 幅に収まる最大の「残す文字数」を探す。build(0) は収まることが分かっている。
    let mut lo = 0usize;
    let mut hi = dir_chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if measure(&build(mid)) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    build(lo)
}

/// コマンド履歴ファイル（.nmjson）かどうか。
fn is_history_file(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("nmjson"))
}

#[cfg(test)]
mod i18n_tests {
    use rust_i18n::t;

    /// キーが欠けているとキー名そのものが表示されるので、全ロケールで
    /// 主要なキーが翻訳されていることを確かめる。
    #[test]
    fn keys_resolve_in_all_locales() {
        for locale in ["en", "ja", "kr", "cn", "tw"] {
            rust_i18n::set_locale(locale);
            for key in [
                "menu.file",
                "menu.save",
                "menu.export_files",
                "menu.export_files_hover",
                "menu.save_as",
                "menu.save_hover",
                "menu.recent",
                "menu.recent_empty",
                "menu.recent_clear",
                "menu.association",
                "tab.close_unsaved_hover",
                "tab.untitled_hover",
                "close.title",
                "close.body",
                "close.body_quit",
                "close.save",
                "close.discard",
                "close.cancel",
                "help.save_shortcuts",
                "panel.row_hover",
                "help.measure_duplicate",
                "help.history_files",
                "help.annotation_settings",
                "help.fit_region_note",
                "cmd.category.input",
                "cmd.measure",
                "cmd.stitch",
                "menu.stitch",
                "stitch.title",
                "stitch.base",
                "stitch.added",
                "stitch.drop_here",
                "stitch.browse",
                "stitch.blend",
                "stitch.snap",
                "stitch.snap_mode",
                "stitch.snap_kind_structure",
                "stitch.snap_kind_periodic",
                "stitch.snap_hint_structure",
                "stitch.snap_hint_periodic",
                "stitch.snap_structure_too_small",
                "stitch.snap_overlap",
                "stitch.output",
                "stitch.output_limit",
                "stitch.cancel_title",
                "stitch.cancel_confirm",
                "status.stitch_added",
                "status.stitch_mode_ended",
                "help.stitch_intro",
                "help.stitch_limit",
                "view.drop_hint_stitch",
                "dlg.ok",
                "dlg.browse",
                "dlg.use_current_zoom",
                "status.no_output_target",
                "settings.annotation_color",
                "settings.measurement_line_color",
                "settings.guide_color",
                "settings.annotation_background",
                "settings.show_numbers_outside_measure",
                "dlg.levels_histogram",
                "mm.tool.distance",
                "mm.tool.angle",
                "mm.hint_angle",
                "mm.shift_angle_hint",
                "mm.new_group_hover",
                "mm.merge_group",
                "mm.fit_off",
                "mm.csv_stats_header",
                "exp.no_image",
                "view.drop_hint",
                "fonts.not_found",
                "dialogs.filter_reg",
                "dialogs.title_choose_export",
                "dialogs.title_choose_result",
                "assoc.title",
                "assoc.intro",
                "assoc.step1",
                "assoc.step2",
                "assoc.step3",
                "assoc.dev_warning",
                "assoc.exe_label",
                "assoc.exe_unavailable",
                "assoc.save_reg",
                "assoc.close",
            ] {
                assert_ne!(t!(key).as_ref(), key, "locale {locale}: missing {key}");
            }
            let copied = t!("status.copied_count", count = 3).into_owned();
            assert!(!copied.contains("status.copied_count"));
            // 履歴フィルタは .nmjson 表記（旧 .json への後退防止）。
            let filter = t!("dialogs.filter_history").into_owned();
            assert!(
                filter.contains("nmjson"),
                "locale {locale}: filter_history に .nmjson が入ること: {filter}"
            );
        }
        // 他のテストに影響しないよう、既定の言語へ戻す。
        rust_i18n::set_locale(crate::settings::Language::default().code());
    }

    /// 履歴ファイル判定は .nmjson のみ（大文字小文字は無視）。
    #[test]
    fn is_history_file_matches_nmjson_only() {
        assert!(super::is_history_file(std::path::Path::new("a.nmjson")));
        assert!(super::is_history_file(std::path::Path::new("A.NMJSON")));
        assert!(!super::is_history_file(std::path::Path::new("a.json")));
        assert!(!super::is_history_file(std::path::Path::new("a.tif")));
        assert!(!super::is_history_file(std::path::Path::new("noext")));
    }
}

#[cfg(test)]
mod recent_path_tests {
    use super::{elide_middle_path, split_recent_path};

    /// テスト用の描画幅（1 文字 = 10 px）。
    fn width(text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    /// 最後の区切りでフォルダとファイル名に分かれること。
    #[test]
    fn path_splits_at_last_separator() {
        assert_eq!(
            split_recent_path(r"C:\Users\me\sample.nmjson"),
            (r"C:\Users\me\", "sample.nmjson")
        );
        assert_eq!(
            split_recent_path("C:/Users/me/sample.nmjson"),
            ("C:/Users/me/", "sample.nmjson")
        );
        // 区切りが無ければ全体がファイル名。
        assert_eq!(split_recent_path("sample.nmjson"), ("", "sample.nmjson"));
    }

    /// 幅に収まるときはフルパスのまま、収まらないときはフォルダの途中を
    /// 省略し、ファイル名は必ず残ること。
    #[test]
    fn middle_elision_keeps_file_name_and_fits_width() {
        let dir = r"C:\Users\hoge2\Documents\code\rust\nanomeasure\testdata\";
        let name = "sample.nmjson";
        let full = format!("{dir}{name}");

        // 余裕があれば省略しない。
        assert_eq!(elide_middle_path(dir, name, 2000.0, width), full);

        // 中途半端な幅では、収まりつつファイル名が残る。
        let out = elide_middle_path(dir, name, 300.0, width);
        assert!(width(&out) <= 300.0, "{out}");
        assert!(out.ends_with(name), "{out}");
        assert!(out.contains('…'), "{out}");
        assert!(full != out);

        // ファイル名だけで幅を超える場合は、省略記号を付けずファイル名を優先。
        let out = elide_middle_path(dir, name, width(name) + 5.0, width);
        assert_eq!(out, name);
    }
}
