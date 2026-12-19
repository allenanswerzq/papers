use crate::deps::*;

mod imp {
    use super::*;

    #[derive(Default, Debug)]
    pub struct PpsTabBar {
        pub(super) badge_label: RefCell<Option<gtk::Label>>,
        pub(super) scroller: RefCell<Option<gtk::ScrolledWindow>>,
        pub(super) tabs_box: RefCell<Option<gtk::Box>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PpsTabBar {
        const NAME: &'static str = "PpsTabBar";
        type Type = super::PpsTabBar;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for PpsTabBar {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("tab-selected")
                        .param_types([u32::static_type()])
                        .build(),
                    Signal::builder("tab-close-requested")
                        .param_types([u32::static_type()])
                        .build(),
                    Signal::builder("new-tab-requested").build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            obj.set_orientation(gtk::Orientation::Horizontal);
            obj.set_spacing(8);
            obj.add_css_class("folio-tab-bar");
            obj.set_visible(false);

            // Tmux-style session badge on the left
            let badge = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(4)
                .valign(gtk::Align::Center)
                .can_focus(false)
                .focusable(false)
                .build();
            badge.add_css_class("folio-tab-badge");

            let badge_icon = gtk::Image::builder()
                .icon_name("x-office-document-symbolic")
                .pixel_size(11)
                .build();
            let badge_label = gtk::Label::builder()
                .label("1")
                .valign(gtk::Align::Center)
                .build();
            badge_label.add_css_class("folio-tab-badge-count");

            badge.append(&badge_icon);
            badge.append(&badge_label);
            obj.append(&badge);

            // Scrollable flat numbered tab strip
            let tabs_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(2)
                .valign(gtk::Align::Center)
                .build();

            let scroller = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Automatic)
                .vscrollbar_policy(gtk::PolicyType::Never)
                .hexpand(true)
                .focusable(false)
                .can_focus(false)
                .child(&tabs_box)
                .build();
            scroller.add_css_class("folio-tab-strip");
            obj.append(&scroller);

            // Right-side + button
            let new_btn = gtk::Button::builder()
                .icon_name("list-add-symbolic")
                .tooltip_text(gettext("New Tab (Ctrl+T)"))
                .valign(gtk::Align::Center)
                .can_focus(false)
                .focusable(false)
                .build();
            new_btn.add_css_class("flat");
            new_btn.add_css_class("folio-tab-new");
            new_btn.connect_clicked(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.emit_by_name::<()>("new-tab-requested", &[]);
                }
            ));
            obj.append(&new_btn);

            self.badge_label.replace(Some(badge_label));
            self.scroller.replace(Some(scroller));
            self.tabs_box.replace(Some(tabs_box));
        }
    }

    impl WidgetImpl for PpsTabBar {}
    impl BoxImpl for PpsTabBar {}

    impl PpsTabBar {
        pub(super) fn set_tabs(&self, titles: &[String], active_index: usize) {
            let obj = self.obj();
            let count = titles.len();
            obj.set_visible(count > 1);

            if let Some(badge) = self.badge_label.borrow().as_ref() {
                badge.set_text(&count.to_string());
            }

            let Some(tabs_box) = self.tabs_box.borrow().clone() else {
                return;
            };

            while let Some(child) = tabs_box.first_child() {
                tabs_box.remove(&child);
            }

            let pointer_cursor = gdk::Cursor::from_name("pointer", None);
            let mut active_widget: Option<gtk::Widget> = None;

            for (idx, title) in titles.iter().enumerate() {
                let is_active = idx == active_index;
                let item = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(0)
                    .valign(gtk::Align::Center)
                    .can_focus(false)
                    .focusable(false)
                    .build();
                item.add_css_class("folio-tab");
                if is_active {
                    item.add_css_class("active");
                }
                item.set_cursor(pointer_cursor.as_ref());

                let index_label = gtk::Label::builder()
                    .label(format!("{}:", idx + 1))
                    .valign(gtk::Align::Center)
                    .build();
                index_label.add_css_class("folio-tab-index");

                let title_label = gtk::Label::builder()
                    .label(title)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .max_width_chars(24)
                    .valign(gtk::Align::Center)
                    .tooltip_text(title)
                    .build();
                title_label.add_css_class("folio-tab-title");

                let close_btn = gtk::Button::builder()
                    .icon_name("window-close-symbolic")
                    .tooltip_text(gettext("Close Tab"))
                    .valign(gtk::Align::Center)
                    .can_focus(false)
                    .focusable(false)
                    .visible(false)
                    .build();
                close_btn.add_css_class("flat");
                close_btn.add_css_class("folio-tab-close");

                let tab_idx = idx as u32;
                close_btn.connect_clicked(glib::clone!(
                    #[weak]
                    obj,
                    move |_| {
                        obj.emit_by_name::<()>("tab-close-requested", &[&tab_idx]);
                    }
                ));

                // Show close button only on hover (matching FolioTabBar.qml)
                let motion = gtk::EventControllerMotion::new();
                motion.connect_enter(glib::clone!(
                    #[weak]
                    close_btn,
                    move |_, _, _| {
                        close_btn.set_visible(true);
                    }
                ));
                motion.connect_leave(glib::clone!(
                    #[weak]
                    close_btn,
                    move |_| {
                        close_btn.set_visible(false);
                    }
                ));
                item.add_controller(motion);

                // Left-click selects tab
                let left_click = gtk::GestureClick::builder().button(1).build();
                left_click.connect_released(glib::clone!(
                    #[weak]
                    obj,
                    move |_, _, _, _| {
                        obj.emit_by_name::<()>("tab-selected", &[&tab_idx]);
                    }
                ));
                item.add_controller(left_click);

                // Middle-click closes tab
                let mid_click = gtk::GestureClick::builder().button(2).build();
                mid_click.connect_released(glib::clone!(
                    #[weak]
                    obj,
                    move |_, _, _, _| {
                        obj.emit_by_name::<()>("tab-close-requested", &[&tab_idx]);
                    }
                ));
                item.add_controller(mid_click);

                item.append(&index_label);
                item.append(&title_label);
                item.append(&close_btn);
                tabs_box.append(&item);

                if is_active {
                    active_widget = Some(item.upcast());
                }
            }

            if let (Some(scroller), Some(active)) =
                (self.scroller.borrow().clone(), active_widget)
            {
                glib::idle_add_local_once(move || {
                    let hadj = scroller.hadjustment();
                    let Some(bounds) = active.compute_bounds(&tabs_box) else {
                        return;
                    };
                    let x = f64::from(bounds.x());
                    let w = f64::from(bounds.width());
                    let cur = hadj.value();
                    let page = hadj.page_size();
                    if x < cur {
                        hadj.set_value((x - 8.0).max(0.0));
                    } else if x + w > cur + page {
                        hadj.set_value((x + w - page + 8.0).min((hadj.upper() - page).max(0.0)));
                    }
                });
            }
        }
    }
}

glib::wrapper! {
    pub struct PpsTabBar(ObjectSubclass<imp::PpsTabBar>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl PpsTabBar {
    pub fn set_tabs(&self, titles: &[String], active_index: usize) {
        self.imp().set_tabs(titles, active_index);
    }
}

