use crate::deps::*;

use std::cell::Cell;
use std::path::PathBuf;

use futures::{FutureExt, future::LocalBoxFuture};
use glib::closure_local;
use gtk::TextDirection;
use papers_document::{DocumentAnnotations, DocumentMode, LinkDest};
use papers_view::{JobLoad, JobPriority, SizingMode};

mod imp {
    use super::*;

    #[derive(Default, Debug, CompositeTemplate)]
    #[template(resource = "/org/gnome/papers/ui/tab.ui")]
    pub struct PpsTab {
        #[template_child]
        pub(super) stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub(super) loader_view: TemplateChild<PpsLoaderView>,
        #[template_child]
        pub(super) error_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub(super) password_view: TemplateChild<PpsPasswordView>,
        #[template_child]
        pub(super) document_view: TemplateChild<PpsDocumentView>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) error_alert: TemplateChild<adw::AlertDialog>,
        #[template_child]
        pub(super) tab_settings: TemplateChild<gio::Settings>,
        #[template_child]
        pub(super) tab_default_settings: TemplateChild<gio::Settings>,

        pub(super) mode: Cell<WindowRunMode>,
        pub(super) display_name: RefCell<String>,
        pub(super) edit_name: RefCell<String>,
        pub(super) metadata: RefCell<Option<papers_view::Metadata>>,
        pub(super) dest: RefCell<Option<papers_document::LinkDest>>,
        pub(super) monitor: RefCell<Option<PpsFileMonitor>>,

        pub(super) local_path: RefCell<Option<PathBuf>>,
        pub(super) file: RefCell<Option<gio::File>>,
        pub(super) uri_mtime: Cell<i64>,

        pub(super) load_job: RefCell<Option<papers_view::JobLoad>>,
        pub(super) load_job_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) reload_job: RefCell<Option<papers_view::JobLoad>>,
        pub(super) reload_job_handler: RefCell<Option<glib::SignalHandlerId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PpsTab {
        const NAME: &'static str = "PpsTab";
        type Type = super::PpsTab;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            PpsPasswordView::ensure_type();
            PpsLoaderView::ensure_type();
            PpsDocumentView::ensure_type();

            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PpsTab {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("title-changed").build(),
                    Signal::builder("close-confirmed").build(),
                    Signal::builder("request-presentation").build(),
                    Signal::builder("request-fullscreen").build(),
                ]
            })
        }

        fn dispose(&self) {
            self.clear_load_job();
            self.clear_reload_job();
            self.clear_local_uri();
        }
    }

    impl WidgetImpl for PpsTab {}
    impl BinImpl for PpsTab {}

    impl PpsTab {
        fn load_job(&self) -> Option<JobLoad> {
            self.load_job.borrow().clone()
        }

        fn parent_window(&self) -> Option<gtk::Window> {
            self.obj().native().and_downcast::<gtk::Window>()
        }

        fn clear_local_uri(&self) {
            if let Some(path) = self.local_path.take() {
                let _ = std::fs::remove_file(path);
            }
        }

        fn clear_load_job(&self) {
            if let Some(job) = self.load_job.take() {
                if !job.is_finished() {
                    job.cancel();
                }
                if let Some(id) = self.load_job_handler.take() {
                    job.disconnect(id);
                }
            }
        }

        fn clear_reload_job(&self) {
            if let Some(job) = self.reload_job.take() {
                if !job.is_finished() {
                    job.cancel();
                }
                if let Some(id) = self.reload_job_handler.take() {
                    job.disconnect(id);
                }
            }
        }

        pub(super) fn set_mode(&self, mode: WindowRunMode) {
            if self.mode.get() == mode {
                return;
            }
            self.mode.set(mode);

            match mode {
                WindowRunMode::Normal | WindowRunMode::Fullscreen => {
                    self.stack.set_visible_child_name("document");
                }
                WindowRunMode::PasswordView => self.stack.set_visible_child_name("password"),
                WindowRunMode::StartView => self.stack.set_visible_child_name("start"),
                WindowRunMode::LoaderView => self.stack.set_visible_child_name("loader"),
                WindowRunMode::ErrorView => self.stack.set_visible_child_name("error"),
                WindowRunMode::Presentation => self.stack.set_visible_child_name("document"),
            }
        }

        fn check_document_modified(&self) -> Option<String> {
            let document = self.document_view.model().document()?;

            let forms_modified = document
                .dynamic_cast_ref::<papers_document::DocumentForms>()
                .map(|d| d.document_is_modified())
                .unwrap_or_default();
            let annots_modified = document
                .dynamic_cast_ref::<DocumentAnnotations>()
                .map(|d| d.document_is_modified())
                .unwrap_or_default();

            match (forms_modified, annots_modified) {
                (true, true) => Some(gettext(
                    "Document contains new or modified annotations and form fields that have been filled out.",
                )),
                (true, false) => Some(gettext(
                    "Document contains form fields that have been filled out.",
                )),
                (false, true) => Some(gettext("Document contains new or modified annotations.")),
                (false, false) => None,
            }
        }

        fn check_document_modified_reload(&self) -> bool {
            let Some(secondary_text) = self.check_document_modified() else {
                return false;
            };
            let secondary_text_command =
                gettext("If you reload the document, changes will be permanently lost.");
            let text = gettext("File changed outside Document Viewer. Reload document?");

            let dialog = adw::AlertDialog::builder()
                .body(format!("{secondary_text} {secondary_text_command}"))
                .heading(text)
                .default_response("yes")
                .build();

            dialog.add_responses(&[("no", &gettext("_No")), ("yes", &gettext("_Reload"))]);
            dialog.set_response_appearance("yes", adw::ResponseAppearance::Destructive);

            dialog.connect_response(
                None,
                glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move |_, response| {
                        if response == "yes" {
                            glib::spawn_future_local(async move {
                                obj.reload_document().await;
                            });
                        }
                    }
                ),
            );

            dialog.present(Some(self.obj().as_ref()));
            true
        }

        fn show_error(&self, error: Option<&glib::Error>) {
            self.error_page.set_description(error.map(|e| e.message()));
            self.set_mode(WindowRunMode::ErrorView);
            self.obj().emit_by_name::<()>("title-changed", &[]);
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

        fn load_remote_failed(&self, error: &glib::Error) {
            let msg = self
                .local_path
                .borrow()
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| gettext("Failed to Load Remote File."));
            self.error_message(Some(error), &msg);
            self.clear_local_uri();
            self.uri_mtime.set(0);
        }

        async fn remote_file_copy_ready(
            &self,
            source: &gio::File,
            result: Result<(), glib::Error>,
        ) {
            let Err(e) = result else {
                if let Some(job) = self.load_job.borrow().as_ref() {
                    job.scheduler_push_job(JobPriority::PriorityNone);
                }

                if let Ok(info) = source
                    .query_info_future(
                        gio::FILE_ATTRIBUTE_TIME_MODIFIED,
                        gio::FileQueryInfoFlags::NONE,
                        glib::Priority::DEFAULT,
                    )
                    .await
                {
                    let mtime = info
                        .modification_date_time()
                        .map(|datetime| datetime.to_unix())
                        .unwrap_or_default();
                    self.uri_mtime.set(mtime);
                }
                return;
            };

            if e.matches(gio::IOErrorEnum::NotMounted) {
                let operation = gtk::MountOperation::new(self.parent_window().as_ref());
                if let Err(e) = source
                    .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation))
                    .await
                {
                    self.load_remote_failed(&e);
                } else {
                    self.load_remote_file(source).await;
                }
            } else if e.matches(gio::IOErrorEnum::Cancelled) {
                self.clear_load_job();
                self.clear_local_uri();
            } else {
                self.load_remote_failed(&e);
            }
        }

        fn load_remote_file<'a>(&'a self, file: &'a gio::File) -> LocalBoxFuture<'a, ()> {
            async move {
                if self.local_path.borrow().is_none() {
                    let base_name = self.edit_name.borrow().clone();
                    let template = format!("document.XXXXXX-{base_name}");
                    match papers_document::mkstemp(&template) {
                        Ok((_, temp_file)) => {
                            let file = gio::File::for_path(&temp_file);
                            if let Some(job) = self.load_job.borrow().as_ref() {
                                job.set_uri(&file.uri());
                            }
                            self.local_path.replace(Some(temp_file));
                        }
                        Err(e) => {
                            self.error_message(Some(&e), &gettext("Failed to Load Remote File."));
                            return;
                        }
                    }
                }

                let target_file = gio::File::for_path(self.local_path.borrow().as_ref().unwrap());
                self.loader_view.set_uri(file.uri());
                self.set_mode(WindowRunMode::LoaderView);

                let (result, mut stream) = file.copy_future(
                    &target_file,
                    gio::FileCopyFlags::OVERWRITE,
                    glib::Priority::DEFAULT,
                );

                use futures::stream::StreamExt;
                glib::spawn_future_local(glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    async move {
                        while let Some((n, total)) = stream.next().await {
                            if total < 0 {
                                return;
                            }
                            obj.loader_view.set_fraction(n as f64 / total as f64);
                        }
                    }
                ));

                let result = result.await;
                self.remote_file_copy_ready(file, result).await;
            }
            .boxed_local()
        }

        fn set_filenames(&self, file: &gio::File) {
            let attributes = [
                gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME.as_str(),
                gio::FILE_ATTRIBUTE_STANDARD_EDIT_NAME.as_str(),
            ]
            .join(",");
            let info = file.query_info(
                &attributes,
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            );

            let (display_name, edit_name) = match info {
                Ok(info) => {
                    let display_name = info.display_name().to_string();
                    let edit_name = if info.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_EDIT_NAME) {
                        info.edit_name().to_string()
                    } else {
                        display_name.clone()
                    };
                    (display_name, edit_name)
                }
                Err(e) => {
                    glib::g_warning!("", "Failed to query file info: {}", e.message());
                    let basename = file
                        .basename()
                        .map(|b| b.display().to_string())
                        .unwrap_or_else(|| gettext("Document"));
                    (basename.clone(), basename)
                }
            };

            self.display_name.replace(display_name.clone());
            self.edit_name.replace(edit_name.clone());
            self.document_view.set_filenames(&display_name, &edit_name);
            self.obj().emit_by_name::<()>("title-changed", &[]);
        }

        fn init_metadata_with_default_values(&self, file: &gio::File) {
            if !papers_view::Metadata::is_file_supported(file) {
                return;
            }

            let metadata = papers_view::Metadata::new(file);
            let boolean_properties = [
                "continuous",
                "dual-page",
                "dual-page-odd-left",
                "fullscreen",
                "window-maximized",
            ];

            for property in boolean_properties {
                if !metadata.has_key(property) {
                    metadata.set_boolean(property, self.tab_default_settings.boolean(property));
                }
            }

            if !metadata.has_key("rtl") {
                metadata.set_boolean(
                    "rtl",
                    gtk::Widget::default_direction() == TextDirection::Rtl,
                );
            }

            if !metadata.has_key("sizing-mode") {
                let enum_class = glib::EnumClass::new::<SizingMode>();
                let mode = self.tab_default_settings.enum_("sizing-mode");
                let mode = enum_class.value(mode).unwrap().nick();
                metadata.set_string("sizing-mode", mode);
            }

            if !metadata.has_key("zoom") {
                metadata.set_double("zoom", self.tab_default_settings.double("zoom"));
            }

            self.metadata.replace(Some(metadata));
        }

        fn reload_local(&self) {
            let Some(file) = self
                .local_path
                .borrow()
                .as_ref()
                .map(gio::File::for_path)
                .or(self.file.borrow().clone())
            else {
                return;
            };

            let uri = file.uri();
            let job = JobLoad::new();
            job.set_uri(&uri);

            let id = job.connect_finished(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                move |job| {
                    if job.is_succeeded().is_err() {
                        obj.clear_reload_job();
                        obj.dest.take();
                        return;
                    }
                    let document = job.loaded_document();
                    obj.document_view.reload_document(document.as_ref());
                    obj.clear_reload_job();
                }
            ));

            job.scheduler_push_job(JobPriority::PriorityNone);
            self.reload_job.replace(Some(job));
            self.reload_job_handler.replace(Some(id));
        }

        async fn copy_and_reload_local(&self, remote: &gio::File) {
            let target = gio::File::for_path(self.local_path.borrow().as_ref().unwrap());
            let (result, _) = remote.copy_future(
                &target,
                gio::FileCopyFlags::OVERWRITE,
                glib::Priority::DEFAULT,
            );

            if let Err(e) = result.await {
                if !e.matches(gio::IOErrorEnum::Cancelled) {
                    self.error_message(Some(&e), &gettext("Failed to Reload Document."));
                }
            } else {
                self.reload_local();
            }
        }

        async fn reload_remote(&self) {
            let Some(remote) = self.file.borrow().clone() else {
                return;
            };

            if let Ok(info) = remote
                .query_info_future(
                    gio::FILE_ATTRIBUTE_TIME_MODIFIED,
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::DEFAULT,
                )
                .await
                && let Some(time) = info.modification_date_time()
            {
                let mtime = time.to_unix();
                if self.uri_mtime.get() != mtime {
                    self.uri_mtime.set(mtime);
                    self.copy_and_reload_local(&remote).await;
                }
            }

            self.reload_local();
        }

        async fn reload_document(&self) {
            self.clear_reload_job();
            self.dest.take();

            if self.local_path.borrow().is_some() {
                self.reload_remote().await;
            } else {
                self.reload_local();
            }
        }

        fn file_changed(&self) {
            if !self.check_document_modified_reload() {
                glib::spawn_future_local(glib::clone!(
                    #[weak(rename_to = obj)]
                    self,
                    async move {
                        obj.reload_document().await;
                    }
                ));
            }
        }

        pub(super) fn open_copy(
            &self,
            document: &Document,
            metadata: Option<&papers_view::Metadata>,
            dest: Option<&LinkDest>,
            display_name: &str,
            edit_name: &str,
            night_mode: bool,
        ) {
            self.display_name.replace(display_name.to_owned());
            self.edit_name.replace(edit_name.to_owned());
            self.metadata.replace(metadata.cloned());
            self.file
                .replace(document.uri().map(|uri| gio::File::for_uri(&uri)));
            self.document_view.set_filenames(display_name, edit_name);
            self.document_view
                .open_document(document, metadata, dest, WindowRunMode::Normal);
            self.document_view.set_inverted_colors(night_mode);
            self.set_mode(WindowRunMode::Normal);
            self.obj().emit_by_name::<()>("title-changed", &[]);
        }

        pub(super) fn open(
            &self,
            file: &impl IsA<gio::File>,
            dest: Option<&papers_document::LinkDest>,
            mode: Option<WindowRunMode>,
        ) {
            self.clear_load_job();
            self.clear_local_uri();

            self.dest.replace(dest.cloned());

            let monitor = PpsFileMonitor::new(&file.uri());
            monitor.connect_closure(
                "changed",
                false,
                closure_local!(
                    #[weak_allow_none(rename_to = obj)]
                    self,
                    move |_: glib::Object| {
                        if let Some(obj) = obj {
                            obj.file_changed();
                        }
                    }
                ),
            );
            self.monitor.replace(Some(monitor));

            let path = file
                .path()
                .and_then(|p| glib::filename_to_uri(p, None).ok());
            let file_uri = file.uri();
            let uri = path
                .as_ref()
                .map(|gs| gs.as_str())
                .unwrap_or(file_uri.as_str());

            self.set_filenames(file.as_ref());
            self.init_metadata_with_default_values(file.as_ref());

            let load_job = papers_view::JobLoad::new();
            load_job.set_uri(uri);

            let dest = dest.cloned();

            let id = load_job.connect_finished(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                #[strong]
                mode,
                move |job| {
                    let uri = obj.obj().uri().unwrap_or_default();

                    match job.is_succeeded() {
                        Ok(()) => {
                            let document = job.loaded_document().unwrap();

                            let mut pending_mode = WindowRunMode::Normal;
                            if let Some(info) = document.info()
                                && let Some(page_mode) = info.start_mode()
                                && page_mode == DocumentMode::FullScreen
                            {
                                pending_mode = WindowRunMode::Presentation;
                            }

                            if let Some(m) = mode {
                                pending_mode = m;
                            }

                            obj.document_view.open_document(
                                &document,
                                obj.metadata.borrow().clone().as_ref(),
                                dest.as_ref(),
                                pending_mode,
                            );

                            obj.document_view
                                .set_inverted_colors(obj.tab_settings.boolean("night-mode"));

                            obj.set_mode(pending_mode);

                            match pending_mode {
                                WindowRunMode::Presentation => {
                                    obj.obj().emit_by_name::<()>("request-presentation", &[]);
                                }
                                WindowRunMode::Fullscreen => {
                                    obj.obj().emit_by_name::<()>("request-fullscreen", &[]);
                                }
                                _ => {}
                            }

                            if !uri.is_empty() {
                                gtk::RecentManager::default().add_item(&uri);
                            }

                            #[cfg(feature = "with-keyring")]
                            if let Some(password) = job.password() {
                                let flags = job.password_save();
                                glib::spawn_future_local(async move {
                                    if let Err(e) =
                                        crate::keyring::save_password(&uri, &password, flags).await
                                    {
                                        glib::g_warning!("", "Failed to save password: {e}");
                                    }
                                });
                            }

                            obj.clear_load_job();
                            obj.obj().emit_by_name::<()>("title-changed", &[]);
                        }
                        Err(e) => {
                            glib::spawn_future_local(glib::clone!(
                                #[weak]
                                job,
                                async move {
                                    if e.matches(papers_document::DocumentError::Encrypted) {
                                        obj.set_mode(WindowRunMode::PasswordView);

                                        #[cfg(feature = "with-keyring")]
                                        match crate::keyring::lookup_password(&uri).await {
                                            Ok(Some(password)) => {
                                                if job.password().is_some_and(|p| p == password) {
                                                    job.set_password(None);
                                                } else {
                                                    job.set_password(Some(&password));
                                                    job.scheduler_push_job(
                                                        JobPriority::PriorityNone,
                                                    );
                                                    return;
                                                }
                                            }
                                            Ok(None) => {}
                                            Err(e) => {
                                                glib::g_warning!(
                                                    "",
                                                    "Failed to lookup password: {e}"
                                                );
                                            }
                                        }

                                        let wrong_password = job.password().is_some();
                                        job.set_password(None);
                                        obj.password_view
                                            .set_filename(obj.display_name.borrow().as_str());
                                        obj.password_view.ask_password(wrong_password);
                                        obj.set_mode(WindowRunMode::PasswordView);
                                    } else {
                                        obj.show_error(Some(&e));
                                        obj.clear_load_job();
                                        obj.clear_local_uri();
                                    }
                                }
                            ));
                        }
                    }
                }
            ));

            self.load_job.replace(Some(load_job.clone()));
            self.load_job_handler.replace(Some(id));
            self.file.replace(Some(file.clone().into()));

            let file = file.clone();

            glib::spawn_future_local(glib::clone!(
                #[weak(rename_to = obj)]
                self,
                async move {
                    let is_gvfs = file
                        .uri_scheme()
                        .map(|scheme| {
                            matches!(
                                scheme.as_str(),
                                "afc"
                                    | "afp"
                                    | "dav"
                                    | "davs"
                                    | "ftp"
                                    | "google-drive"
                                    | "mtp"
                                    | "nfs"
                                    | "onedrive"
                                    | "sftp"
                                    | "smb"
                            )
                        })
                        .unwrap_or(false);

                    if path.is_none() || is_gvfs {
                        obj.load_remote_file(file.as_ref()).await;
                    } else {
                        let result = file.read_future(glib::Priority::DEFAULT).await;
                        match result {
                            Ok(stream) => {
                                if !stream.can_seek() {
                                    return obj.load_remote_file(file.as_ref()).await;
                                }
                                let seekable = stream.upcast_ref::<gio::Seekable>();
                                if seekable
                                    .seek(0, glib::SeekType::End, gio::Cancellable::NONE)
                                    .is_err()
                                {
                                    return obj.load_remote_file(file.as_ref()).await;
                                }

                                obj.loader_view.set_fraction(-1_f64);
                                obj.set_mode(WindowRunMode::LoaderView);
                                load_job.scheduler_push_job(JobPriority::PriorityNone);
                            }
                            Err(_) => {
                                obj.load_remote_file(file.as_ref()).await;
                            }
                        }
                    }
                }
            ));
        }

        pub(super) fn tab_title(&self) -> String {
            let name = self.display_name.borrow();
            if name.is_empty() {
                return gettext("New Tab");
            }
            if self.document_view.is_modified() {
                format!("• {name}")
            } else {
                name.clone()
            }
        }

        pub(super) fn window_title(&self) -> String {
            let title = self.document_view.window_title();
            if !title.is_empty() {
                return title;
            }
            let name = self.display_name.borrow();
            if !name.is_empty() {
                name.clone()
            } else {
                gettext("Papers")
            }
        }
    }

    #[gtk::template_callbacks]
    impl PpsTab {
        #[template_callback]
        fn loader_view_cancelled(&self) {
            self.clear_load_job();
            self.set_mode(WindowRunMode::StartView);
            self.obj().emit_by_name::<()>("title-changed", &[]);
        }

        #[template_callback]
        fn password_view_unlock(&self, password: &str, flags: gio::PasswordSave) {
            if let Some(load_job) = self.load_job() {
                load_job.set_password(Some(password));
                load_job.set_password_save(flags);
                load_job.scheduler_push_job(JobPriority::PriorityNone);
                self.set_mode(WindowRunMode::LoaderView);
            }
        }

        #[template_callback]
        fn password_view_cancelled(&self) {
            self.clear_load_job();
            self.clear_local_uri();
            self.set_mode(WindowRunMode::StartView);
            self.obj().emit_by_name::<()>("title-changed", &[]);
        }

        #[template_callback]
        fn on_document_title_changed(&self) {
            self.obj().emit_by_name::<()>("title-changed", &[]);
        }

        #[template_callback]
        fn on_document_close_confirmed(&self) {
            self.obj().emit_by_name::<()>("close-confirmed", &[]);
        }
    }
}

glib::wrapper! {
    pub struct PpsTab(ObjectSubclass<imp::PpsTab>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PpsTab {
    pub fn new() -> Self {
        glib::Object::builder().build()
    }

    pub fn document_view(&self) -> PpsDocumentView {
        self.imp().document_view.get()
    }

    pub fn document(&self) -> Option<Document> {
        self.imp().document_view.model().document()
    }

    pub fn uri(&self) -> Option<String> {
        self.imp().file.borrow().as_ref().map(|f| f.uri().into())
    }

    pub fn metadata(&self) -> Option<papers_view::Metadata> {
        self.imp().metadata.borrow().clone()
    }

    pub fn mode(&self) -> WindowRunMode {
        self.imp().mode.get()
    }

    pub fn is_empty(&self) -> bool {
        self.imp().document_view.is_empty() && self.imp().load_job.borrow().is_none()
    }

    pub fn tab_title(&self) -> String {
        self.imp().tab_title()
    }

    pub fn window_title(&self) -> String {
        self.imp().window_title()
    }

    pub fn open(
        &self,
        file: &gio::File,
        dest: Option<&papers_document::LinkDest>,
        mode: Option<WindowRunMode>,
    ) {
        self.imp().open(file, dest, mode);
    }

    pub fn open_copy(
        &self,
        document: &Document,
        metadata: Option<&papers_view::Metadata>,
        dest: Option<&LinkDest>,
        display_name: &str,
        edit_name: &str,
        night_mode: bool,
    ) {
        self.imp()
            .open_copy(document, metadata, dest, display_name, edit_name, night_mode);
    }

    pub fn handle_dest(&self, dest: &LinkDest) {
        self.imp().document_view.handle_dest(dest);
    }

    pub fn close_handled(&self) -> glib::Propagation {
        self.imp().document_view.close_handled()
    }

    pub fn set_inverted_colors(&self, inverted: bool) {
        self.imp().document_view.set_inverted_colors(inverted);
    }

    pub fn set_fullscreen_mode(&self, fullscreened: bool) {
        self.imp().document_view.set_fullscreen_mode(fullscreened);
    }

    pub fn set_bar_at_bottom(&self, at_bottom: bool) {
        self.imp().document_view.set_bar_at_bottom(at_bottom);
    }

    pub fn set_shows_new_tab(&self, show: bool) {
        self.imp().document_view.set_shows_new_tab(show);
    }

    pub fn set_pending_vim(&self, pending: &str) {
        self.imp().document_view.set_pending_vim(pending);
    }

    pub fn focus_view(&self) {
        if self.mode() == WindowRunMode::Normal || self.mode() == WindowRunMode::Fullscreen {
            self.imp().document_view.focus_view();
        }
    }

    pub fn execute_vim_command(&self, cmd: crate::vim::VimCommand) {
        self.imp().document_view.execute_vim_command(cmd);
    }
}

impl Default for PpsTab {
    fn default() -> Self {
        Self::new()
    }
}

