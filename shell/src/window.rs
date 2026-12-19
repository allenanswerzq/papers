use crate::deps::*;

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use glib::{UserDirectory, VariantTy, closure_local};
use papers_document::{LinkAction, LinkActionType, LinkDest};

use crate::config::PROFILE;
use crate::vim::{VimCommand, VimOutcome, VimState, key_input_from_gdk, should_bypass_vim};

const VIM_PENDING_TIMEOUT_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowRunMode {
    #[default]
    StartView,
    Normal,
    Fullscreen,
    Presentation,
    LoaderView,
    ErrorView,
    PasswordView,
}

fn ui_config_path() -> PathBuf {
    glib::user_config_dir().join("papers").join("ui.conf")
}

fn load_bar_at_bottom() -> bool {
    let Ok(content) = std::fs::read_to_string(ui_config_path()) else {
        return true;
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == "bar_at_bottom"
        {
            return !value.trim().eq_ignore_ascii_case("false");
        }
    }
    true
}

fn save_bar_at_bottom(at_bottom: bool) {
    let path = ui_config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("bar_at_bottom={at_bottom}\n"));
}

mod imp {
    use super::*;

    #[derive(Default, Debug, CompositeTemplate)]
    #[template(resource = "/org/gnome/papers/ui/window.ui")]
    pub struct PpsWindow {
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) root_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) tab_bar: TemplateChild<PpsTabBar>,
        #[template_child]
        pub(super) tabs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) presentation: TemplateChild<papers_view::ViewPresentation>,
        #[template_child]
        pub(super) settings: TemplateChild<gio::Settings>,
        #[template_child]
        pub(super) default_settings: TemplateChild<gio::Settings>,
        #[template_child]
        pub(super) error_alert: TemplateChild<adw::AlertDialog>,

        pub(super) tabs: RefCell<Vec<PpsTab>>,
        pub(super) active_tab: Cell<usize>,
        pub(super) in_presentation: Cell<bool>,
        pub(super) bar_at_bottom: Cell<bool>,
        pub(super) closing_window: Cell<bool>,
        pub(super) window_size_bound: Cell<bool>,

        pub(super) vim_state: RefCell<VimState>,
        pub(super) vim_timeout: RefCell<Option<glib::SourceId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PpsWindow {
        const NAME: &'static str = "PpsWindow";
        type Type = super::PpsWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            gdk::FileList::ensure_type();

            papers_view::ViewPresentation::ensure_type();
            PpsTabBar::ensure_type();
            PpsTab::ensure_type();

            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PpsWindow {
        fn constructed(&self) {
            self.parent_constructed();

            #[allow(clippy::const_is_empty)]
            if !PROFILE.is_empty() {
                self.obj().add_css_class("devel");
            }

            self.bar_at_bottom.set(load_bar_at_bottom());
            self.setup_actions();
            self.setup_vim_controller();

            self.append_tab(true);

            let night_mode = self.settings.boolean("night-mode");
            self.obj()
                .change_action_state("night-mode", &night_mode.into());
        }

        fn dispose(&self) {
            self.cancel_vim_timeout();
            self.default_settings.apply();
        }
    }

    impl WidgetImpl for PpsWindow {}

    impl WindowImpl for PpsWindow {
        fn close_request(&self) -> glib::Propagation {
            if self.in_presentation.get() {
                self.stop_presentation();
            }

            let tabs: Vec<PpsTab> = self.tabs.borrow().clone();
            for (idx, tab) in tabs.iter().enumerate() {
                if tab.close_handled() == glib::Propagation::Stop {
                    self.select_tab(idx);
                    self.closing_window.set(true);
                    return glib::Propagation::Stop;
                }
            }

            self.closing_window.set(false);
            self.parent_close_request()
        }
    }

    impl ApplicationWindowImpl for PpsWindow {}

    impl AdwApplicationWindowImpl for PpsWindow {}

    impl PpsWindow {
        pub(super) fn active_tab_widget(&self) -> Option<PpsTab> {
            let tabs = self.tabs.borrow();
            tabs.get(self.active_tab.get()).cloned()
        }

        fn cancel_vim_timeout(&self) {
            if let Some(id) = self.vim_timeout.borrow_mut().take() {
                id.remove();
            }
        }

        fn clear_vim_state(&self) {
            self.cancel_vim_timeout();
            self.vim_state.borrow_mut().clear();
            if let Some(tab) = self.active_tab_widget() {
                tab.set_pending_vim("");
            }
        }

        fn sync_vim_pending_ui(&self) {
            let pending = self.vim_state.borrow().pending_display();
            if let Some(tab) = self.active_tab_widget() {
                tab.set_pending_vim(&pending);
            }

            self.cancel_vim_timeout();
            if !pending.is_empty() {
                let id = glib::timeout_add_local_once(
                    Duration::from_millis(VIM_PENDING_TIMEOUT_MS),
                    glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move || {
                            obj.vim_timeout.borrow_mut().take();
                            obj.vim_state.borrow_mut().clear();
                            if let Some(tab) = obj.active_tab_widget() {
                                tab.set_pending_vim("");
                            }
                        }
                    ),
                );
                self.vim_timeout.replace(Some(id));
            }
        }

        fn setup_vim_controller(&self) {
            let controller = gtk::EventControllerKey::new();
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
            controller.connect_key_pressed(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, keyval, _keycode, state| obj.handle_vim_key(keyval, state)
            ));
            self.obj().add_controller(controller);
        }

        fn handle_vim_key(
            &self,
            keyval: gdk::Key,
            state: gdk::ModifierType,
        ) -> glib::Propagation {
            if self.in_presentation.get() || self.obj().visible_dialog().is_some() {
                return glib::Propagation::Proceed;
            }

            let focus = GtkWindowExt::focus(self.obj().as_ref());
            if should_bypass_vim(focus.as_ref()) {
                return glib::Propagation::Proceed;
            }

            let active_tab = self.active_tab_widget();
            let mode = active_tab.as_ref().map(|t| t.mode()).unwrap_or_default();
            if mode == WindowRunMode::PasswordView {
                return glib::Propagation::Proceed;
            }

            let input = key_input_from_gdk(keyval, state);
            let outcome = self.vim_state.borrow_mut().handle_key(input);
            self.sync_vim_pending_ui();

            match outcome {
                VimOutcome::Pending | VimOutcome::Cleared => glib::Propagation::Stop,
                VimOutcome::Ignored => glib::Propagation::Proceed,
                VimOutcome::Handled(cmd) => match cmd {
                    VimCommand::NextTab(target) => {
                        self.next_tab(target);
                        glib::Propagation::Stop
                    }
                    VimCommand::PrevTab(count) => {
                        self.prev_tab(count);
                        glib::Propagation::Stop
                    }
                    VimCommand::ShowShortcuts => {
                        let _ = WidgetExt::activate_action(
                            self.obj().as_ref(),
                            "app.shortcuts",
                            None,
                        );
                        glib::Propagation::Stop
                    }
                    VimCommand::Escape => {
                        self.cmd_escape();
                        glib::Propagation::Stop
                    }
                    other => {
                        if matches!(mode, WindowRunMode::Normal | WindowRunMode::Fullscreen)
                            && let Some(tab) = active_tab
                        {
                            tab.execute_vim_command(other);
                            glib::Propagation::Stop
                        } else {
                            glib::Propagation::Proceed
                        }
                    }
                },
            }
        }

        fn sync_tab_chrome(&self) {
            let tabs = self.tabs.borrow();
            let titles: Vec<String> = tabs.iter().map(PpsTab::tab_title).collect();
            let multi = titles.len() > 1;
            let active = self.active_tab.get().min(titles.len().saturating_sub(1));
            self.active_tab.set(active);

            self.tab_bar.set_tabs(&titles, active);
            for tab in tabs.iter() {
                tab.set_shows_new_tab(!multi);
            }

            if let Some(tab) = tabs.get(active) {
                self.obj().set_title(Some(&tab.window_title()));
            }
        }

        fn append_tab(&self, select: bool) -> PpsTab {
            let tab = PpsTab::new();
            tab.set_bar_at_bottom(self.bar_at_bottom.get());
            tab.set_inverted_colors(self.settings.boolean("night-mode"));

            if let Some(state) = self.obj().action_state("fullscreen")
                && state.get::<bool>().unwrap_or_default()
            {
                tab.set_fullscreen_mode(true);
            }

            tab.connect_closure(
                "title-changed",
                false,
                closure_local!(
                    #[weak_allow_none(rename_to = obj)]
                    self,
                    move |_tab: PpsTab| {
                        if let Some(obj) = obj {
                            obj.sync_tab_chrome();
                        }
                    }
                ),
            );

            tab.connect_closure(
                "close-confirmed",
                false,
                closure_local!(
                    #[weak_allow_none(rename_to = obj)]
                    self,
                    move |tab: PpsTab| {
                        if let Some(obj) = obj {
                            obj.on_tab_close_confirmed(&tab);
                        }
                    }
                ),
            );

            tab.connect_closure(
                "request-presentation",
                false,
                closure_local!(
                    #[weak_allow_none(rename_to = obj)]
                    self,
                    move |tab: PpsTab| {
                        if let Some(obj) = obj
                            && obj.active_tab_widget().is_some_and(|active| active == tab)
                        {
                            obj.run_presentation();
                        }
                    }
                ),
            );

            tab.connect_closure(
                "request-fullscreen",
                false,
                closure_local!(
                    #[weak_allow_none(rename_to = obj)]
                    self,
                    move |tab: PpsTab| {
                        if let Some(obj) = obj
                            && obj.active_tab_widget().is_some_and(|active| active == tab)
                        {
                            let _ = WidgetExt::activate_action(
                                obj.obj().as_ref(),
                                "win.fullscreen",
                                None,
                            );
                        }
                    }
                ),
            );

            self.tabs_stack.add_child(&tab);
            let new_idx = {
                let mut tabs = self.tabs.borrow_mut();
                tabs.push(tab.clone());
                tabs.len() - 1
            };

            if select {
                self.clear_vim_state();
                self.active_tab.set(new_idx);
                self.tabs_stack.set_visible_child(&tab);
            }

            self.sync_tab_chrome();
            tab
        }

        fn select_tab(&self, index: usize) {
            let tab = {
                let tabs = self.tabs.borrow();
                tabs.get(index).cloned()
            };
            let Some(tab) = tab else {
                return;
            };

            self.clear_vim_state();
            self.active_tab.set(index);
            self.tabs_stack.set_visible_child(&tab);
            self.sync_tab_chrome();
            tab.focus_view();
        }

        fn next_tab(&self, target_1based: Option<u32>) {
            let len = self.tabs.borrow().len();
            if len <= 1 {
                return;
            }
            let target = match target_1based {
                Some(n) => {
                    let idx = (n as usize).saturating_sub(1);
                    if idx >= len {
                        return;
                    }
                    idx
                }
                None => (self.active_tab.get() + 1) % len,
            };
            self.select_tab(target);
        }

        fn prev_tab(&self, count: u32) {
            let len = self.tabs.borrow().len();
            if len <= 1 {
                return;
            }
            let step = (count as usize) % len;
            let current = self.active_tab.get();
            let target = (current + len - step) % len;
            self.select_tab(target);
        }

        fn close_tab(&self, index: usize) {
            let tab = {
                let tabs = self.tabs.borrow();
                tabs.get(index).cloned()
            };
            let Some(tab) = tab else {
                return;
            };

            self.closing_window.set(false);
            if tab.close_handled() == glib::Propagation::Stop {
                self.select_tab(index);
                return;
            }

            self.remove_tab_at(index);
        }

        fn on_tab_close_confirmed(&self, tab: &PpsTab) {
            let idx = self.tabs.borrow().iter().position(|t| t == tab);
            if let Some(idx) = idx {
                self.remove_tab_at(idx);
            }
            if self.closing_window.get() && !self.tabs.borrow().is_empty() {
                self.obj().close();
            }
        }

        fn remove_tab_at(&self, index: usize) {
            let removed = {
                let mut tabs = self.tabs.borrow_mut();
                if index >= tabs.len() {
                    return;
                }
                tabs.remove(index)
            };

            self.tabs_stack.remove(&removed);

            let remaining = self.tabs.borrow().len();
            if remaining == 0 {
                self.closing_window.set(false);
                self.obj().close();
                return;
            }

            let next_idx = index.min(remaining - 1);
            self.select_tab(next_idx);
        }

        fn toggle_bar_position(&self) {
            let next = !self.bar_at_bottom.get();
            self.bar_at_bottom.set(next);
            for tab in self.tabs.borrow().iter() {
                tab.set_bar_at_bottom(next);
            }
            save_bar_at_bottom(next);
        }

        fn setup_window_size(&self) {
            if self.window_size_bound.replace(true) {
                return;
            }

            let window = self.obj().clone();

            glib::timeout_add_local_once(
                Duration::from_millis(100),
                glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move || {
                        obj.default_settings.delay();
                        obj.default_settings
                            .bind("window-width", &window, "default-width")
                            .build();
                        obj.default_settings
                            .bind("window-height", &window, "default-height")
                            .build();
                        obj.default_settings
                            .bind("window-maximized", &window, "maximized")
                            .build();

                        glib::timeout_add_local_once(
                            Duration::from_millis(100),
                            glib::clone!(
                                #[weak(rename_to = obj)]
                                obj,
                                move || {
                                    let focus = GtkWindowExt::focus(obj.obj().as_ref());
                                    if !obj.in_presentation.get()
                                        && !should_bypass_vim(focus.as_ref())
                                        && let Some(tab) = obj.active_tab_widget()
                                    {
                                        tab.focus_view();
                                    }
                                }
                            ),
                        );
                    }
                ),
            );
        }

        pub(super) fn open(
            &self,
            file: &impl IsA<gio::File>,
            dest: Option<&LinkDest>,
            mode: Option<WindowRunMode>,
        ) {
            let uri = file.uri();

            let existing = {
                let tabs = self.tabs.borrow();
                tabs.iter()
                    .enumerate()
                    .find(|(_, t)| t.uri().as_deref() == Some(uri.as_str()))
                    .map(|(i, t)| (i, t.clone()))
            };

            if let Some((idx, tab)) = existing {
                self.select_tab(idx);
                if let Some(dest) = dest {
                    tab.handle_dest(dest);
                }
                return;
            }

            let target_tab = match self.active_tab_widget() {
                Some(tab) if tab.is_empty() && tab.mode() == WindowRunMode::StartView => tab,
                _ => self.append_tab(true),
            };

            self.setup_window_size();
            target_tab.open(file.as_ref(), dest, mode);
        }

        pub(super) fn open_copy(
            &self,
            metadata: Option<&papers_view::Metadata>,
            dest: Option<&LinkDest>,
            display_name: &str,
            edit_name: &str,
        ) {
            let Some(document) = self.active_tab_widget().and_then(|t| t.document()) else {
                return;
            };

            let tab = self.append_tab(true);
            tab.open_copy(
                &document,
                metadata,
                dest,
                display_name,
                edit_name,
                self.settings.boolean("night-mode"),
            );
            tab.focus_view();
        }

        fn run_presentation(&self) {
            let Some(tab) = self.active_tab_widget() else {
                return;
            };
            let model = tab.document_view().model();
            let Some(document) = model.document() else {
                return;
            };

            if let Some(state) = self.obj().action_state("fullscreen")
                && state.get::<bool>().unwrap_or_default()
            {
                self.obj().change_action_state("fullscreen", &false.into());
            }

            if let Some(action) = self
                .obj()
                .lookup_action("fullscreen")
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(false);
            }

            let page = model.page();
            let rotation = model.rotation();
            let inverted_colors = model.is_inverted_colors();

            self.presentation.set_document(Some(&document));
            self.presentation.set_current_page(page as u32);
            self.presentation.set_rotation(rotation);
            self.presentation.set_inverted_colors(inverted_colors);

            self.in_presentation.set(true);
            self.clear_vim_state();
            self.root_stack.set_visible_child_name("presentation");
            self.presentation.grab_focus();
            self.obj().fullscreen();
        }

        fn stop_presentation(&self) {
            if !self.in_presentation.get() {
                return;
            }

            let page = self.presentation.current_page();
            let rotation = self.presentation.rotation();

            if let Some(tab) = self.active_tab_widget() {
                let model = tab.document_view().model();
                model.set_page(page as i32);
                model.set_rotation(rotation as i32);
            }

            if let Some(action) = self
                .obj()
                .lookup_action("fullscreen")
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(true);
            }

            self.presentation
                .set_document(papers_document::Document::NONE);
            self.in_presentation.set(false);
            self.root_stack.set_visible_child_name("main");
            self.obj().unfullscreen();

            if let Some(tab) = self.active_tab_widget() {
                tab.focus_view();
            }
        }

        fn cmd_presentation(&self) {
            if self.in_presentation.get() {
                return;
            }
            self.run_presentation();
        }

        fn cmd_escape(&self) {
            if self.in_presentation.get() {
                self.stop_presentation();
                return;
            }

            if let Some(tab) = self.active_tab_widget() {
                let _ = tab.document_view().activate_action("doc.escape", None);
            }
        }

        fn set_night_mode(&self, night_mode: bool) {
            for tab in self.tabs.borrow().iter() {
                tab.set_inverted_colors(night_mode);
            }

            if self.in_presentation.get() {
                self.presentation.set_inverted_colors(night_mode);
            }

            crate::omarchy_theme::set_night_mode(night_mode);

            if self.settings.boolean("night-mode") != night_mode {
                let _ = self.settings.set_boolean("night-mode", night_mode);
            }
        }

        fn error_message(&self, error: Option<&glib::Error>, msg: &str) {
            let toast = adw::Toast::builder().timeout(20).title(msg).build();

            if let Some(error) = error {
                toast.set_button_label(Some(&gettext("View Details")));
                toast.connect_button_clicked(glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move |_| obj.error_alert.present(Some(obj.obj().as_ref()))
                ));
                self.error_alert.set_heading(Some(msg));
                self.error_alert.set_body(error.message());
            }

            self.toast_overlay.add_toast(toast);
        }

        fn settings_key_for_directory(dir: UserDirectory) -> String {
            match dir {
                UserDirectory::Pictures => "pictures-directory",
                _ => "document-directory",
            }
            .into()
        }

        fn file_dialog_restore_folder(&self, dialog: &gtk::FileDialog, dir: UserDirectory) {
            let settings = self.settings.get();
            let key = Self::settings_key_for_directory(dir);

            let folder = settings.get::<Option<String>>(&key).map(PathBuf::from);
            let folder = folder
                .or_else(|| glib::user_special_dir(dir))
                .unwrap_or_else(glib::home_dir);

            dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
        }

        fn file_dialog_save_folder(&self, file: Option<&gio::File>, dir: UserDirectory) {
            let folder = file.and_then(|f| f.parent());

            let path = folder
                .filter(|f| f.path() != glib::user_special_dir(dir))
                .and_then(|f| f.path())
                .and_then(|path| path.into_os_string().into_string().ok());

            let settings = self.settings.get();
            let key = Self::settings_key_for_directory(dir);

            let _ = settings.set(&key, path);
        }

        fn cmd_file_open(&self) {
            let dialog = gtk::FileDialog::builder().modal(true).build();

            papers_document::Document::factory_add_filters(&dialog, Document::NONE);
            self.file_dialog_restore_folder(&dialog, UserDirectory::Documents);

            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move {
                    let Ok(files) = dialog.open_multiple_future(Some(obj.obj().as_ref())).await
                    else {
                        return;
                    };

                    for f in files.iter::<gio::File>() {
                        if let Ok(file) = f {
                            obj.open(&file, None, None);
                        }
                    }

                    if files.n_items() > 0 {
                        let file = files.item(0).and_downcast::<gio::File>();
                        obj.file_dialog_save_folder(file.as_ref(), UserDirectory::Documents);
                    }
                }
            ));
        }

        fn setup_actions(&self) {
            let actions = [
                gio::ActionEntryBuilder::new("open")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.cmd_file_open();
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("new-tab")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.append_tab(true);
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("close")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.close_tab(obj.active_tab.get());
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("next-tab")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.next_tab(None);
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("prev-tab")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.prev_tab(1);
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("select-tab")
                    .parameter_type(Some(VariantTy::INT32))
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, param| {
                            if let Some(idx) = param.and_then(|v| v.get::<i32>())
                                && idx >= 0
                            {
                                obj.select_tab(idx as usize);
                            }
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("toggle-bar-position")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.toggle_bar_position();
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("fullscreen")
                    .state(false.into())
                    .change_state(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, action, state| {
                            let enabled = state.and_then(|v| v.get::<bool>()).unwrap_or(false);

                            for tab in obj.tabs.borrow().iter() {
                                tab.set_fullscreen_mode(enabled);
                            }

                            if enabled {
                                obj.obj().fullscreen();
                            } else {
                                obj.obj().unfullscreen();
                            }

                            if let Some(state) = state {
                                action.set_state(state);
                            }
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("escape")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.cmd_escape();
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("night-mode")
                    .state(false.into())
                    .change_state(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, action, state| {
                            let Some(state) = state else {
                                return;
                            };
                            let night_mode = state.get::<bool>().unwrap_or(false);

                            action.set_state(state);
                            obj.set_night_mode(night_mode);
                        }
                    ))
                    .build(),
                gio::ActionEntryBuilder::new("presentation")
                    .activate(glib::clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_, _, _| {
                            obj.cmd_presentation();
                        }
                    ))
                    .build(),
            ];

            self.obj().add_action_entries(actions);
        }

        fn launch_external_uri(&self, action: &LinkAction) {
            let context = WidgetExt::display(&self.obj().clone()).app_launch_context();
            let Some(uri) = action.uri() else {
                return;
            };
            let file = gio::File::for_uri(&uri);

            let uri = if file.uri_scheme().is_some() {
                uri.to_string()
            } else if uri.starts_with("www.") {
                format!("https://{uri}")
            } else {
                return;
            };

            debug!("Launch external uri: {uri}");

            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move {
                    if let Err(e) =
                        gio::AppInfo::launch_default_for_uri_future(&uri, Some(&context)).await
                    {
                        obj.error_message(Some(&e), &gettext("Unable to open external link"));
                    }
                }
            ));
        }
    }

    #[gtk::template_callbacks]
    impl PpsWindow {
        #[template_callback]
        fn window_fullscreened(&self) {
            let obj = self.obj();

            if !obj.is_fullscreen() {
                obj.change_action_state("fullscreen", &false.into());
            }
        }

        #[template_callback]
        fn night_mode_changed(&self) {
            let night_mode = self.settings.boolean("night-mode");

            let current = self
                .obj()
                .action_state("night-mode")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);

            if night_mode != current {
                self.obj()
                    .change_action_state("night-mode", &night_mode.into());
            }
        }

        #[template_callback]
        fn on_tab_selected(&self, index: u32) {
            self.select_tab(index as usize);
        }

        #[template_callback]
        fn on_tab_close_requested(&self, index: u32) {
            self.close_tab(index as usize);
        }

        #[template_callback]
        fn on_new_tab_requested(&self) {
            self.append_tab(true);
        }

        #[template_callback]
        fn external_link_clicked(&self, action: &LinkAction) {
            if action.action_type() == LinkActionType::ExternalUri {
                self.launch_external_uri(action);
            }
        }

        #[template_callback]
        fn presentation_finished(&self) {
            let _ = WidgetExt::activate_action(self.obj().as_ref(), "win.escape", None);
        }

        #[template_callback]
        fn drag_data_received(&self, value: glib::BoxedValue) -> bool {
            let Ok(file_list) = value.get_owned::<gdk::FileList>() else {
                return false;
            };

            for file in file_list.files() {
                self.open(&file, None, None);
            }

            true
        }
    }
}

glib::wrapper! {
    pub struct PpsWindow(ObjectSubclass<imp::PpsWindow>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gtk::Native, gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Root, gtk::ShortcutManager;
}

impl PpsWindow {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("application", gio::Application::default())
            .property("show-menubar", false)
            .build()
    }

    pub fn open(
        &self,
        file: &gio::File,
        dest: Option<&LinkDest>,
        mode: Option<WindowRunMode>,
    ) {
        self.imp().open(file, dest, mode);
    }

    pub fn document(&self) -> Option<papers_document::Document> {
        self.imp().active_tab_widget().and_then(|t| t.document())
    }

    pub fn metadata(&self) -> Option<papers_view::Metadata> {
        self.imp().active_tab_widget().and_then(|t| t.metadata())
    }

    pub fn print_range(&self, first_page: i32, last_page: i32) {
        if let Some(tab) = self.imp().active_tab_widget() {
            tab.document_view().print_range(first_page, last_page);
        }
    }

    pub fn open_copy(
        &self,
        metadata: Option<&papers_view::Metadata>,
        dest: Option<&LinkDest>,
        display_name: &str,
        edit_name: &str,
    ) {
        self.imp()
            .open_copy(metadata, dest, display_name, edit_name);
    }
}

impl Default for PpsWindow {
    fn default() -> Self {
        Self::new()
    }
}

