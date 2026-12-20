//! Status page: how to use poe2-pricer, the checklist, and the hotkey setup view (preview,
//! install, report).

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use super::state::{self, Action, Level, StatusRow};
use super::{label, set_level};
use crate::config::{Config, TriggerMode};
use crate::desktop::backend::DesktopKind;
use crate::desktop::setup::{self, Options, SetupPaths, SetupReport};
use crate::ui::logic::format_hotkey;

/// Rows of the checklist: Desktop, Hotkeys, Game, Price data, Searches.
const ROWS: usize = 5;

struct RowWidgets {
    icon: gtk::Label,
    title: gtk::Label,
    detail: gtk::Label,
    button: gtk::Button,
    action: Cell<Option<Action>>,
}

/// Where the setup view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SetupStep {
    Closed,
    /// Working out the changes (dry run).
    Planning,
    /// Showing the changes; "Set up" applies them.
    Preview,
    Running,
    /// Showing what happened.
    Done,
}

pub(super) struct StatusPage {
    pub root: gtk::Stack,
    intro: gtk::Label,
    rows: Vec<RowWidgets>,
    on_action: OnceCell<Box<dyn Fn(Action)>>,
    // Setup view.
    pub(super) step: Cell<SetupStep>,
    target: RefCell<Option<(SetupPaths, DesktopKind)>>,
    setup_title: gtk::Label,
    setup_intro: gtk::Label,
    setup_spinner: gtk::Spinner,
    pub(super) changes: gtk::Box,
    notes: gtk::Box,
    manual: gtk::Box,
    manual_text: gtk::Label,
    copy: gtk::Button,
    setup_error: gtk::Label,
    cancel: gtk::Button,
    pub(super) confirm: gtk::Button,
    on_setup_closed: OnceCell<Box<dyn Fn()>>,
    /// Bumped when the setup view closes, so a late answer from a dry run is dropped.
    generation: Cell<u64>,
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let s = gtk::ScrolledWindow::new();
    s.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    s.set_child(Some(child));
    s
}

fn page_box() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 14);
    b.add_css_class("app-page");
    b
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

/// Run `setup::install` on a thread with its own tokio runtime (it talks to the compositor
/// and the daemon socket); the answer arrives on the returned channel.
fn install(
    paths: SetupPaths,
    desktop: DesktopKind,
    dry_run: bool,
) -> async_channel::Receiver<Result<SetupReport, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("poe2-pricer-setup".into()).spawn(move || {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| {
                let opts = Options { dry_run, ..Options::default() };
                rt.block_on(setup::install(&paths, opts, desktop, &mut std::io::sink()))
            })
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send_blocking(result);
    });
    if let Err(e) = spawned {
        tracing::error!("cannot start the setup thread: {e}");
    }
    rx
}

impl StatusPage {
    pub fn new() -> Rc<StatusPage> {
        let root = gtk::Stack::new();
        root.set_transition_type(gtk::StackTransitionType::Crossfade);

        // Checklist.
        let page = page_box();
        let intro = label("", &["app-lead"]);
        page.append(&intro);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list.add_css_class("app-list");
        let rows: Vec<RowWidgets> = (0..ROWS)
            .map(|_| {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.add_css_class("status-row");
                let icon = label("", &["status-icon"]);
                icon.set_wrap(false);
                icon.set_xalign(0.5);
                icon.set_valign(gtk::Align::Start);
                let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
                text.set_hexpand(true);
                let title = label("", &["row-title"]);
                let detail = label("", &["row-detail"]);
                detail.set_selectable(true);
                detail.set_focusable(false);
                text.append(&title);
                text.append(&detail);
                let button = gtk::Button::with_label("");
                button.set_valign(gtk::Align::Center);
                button.set_visible(false);
                row.append(&icon);
                row.append(&text);
                row.append(&button);
                list.append(&row);
                RowWidgets { icon, title, detail, button, action: Cell::new(None) }
            })
            .collect();
        page.append(&list);
        page.append(&label(
            "Closing this window stops poe2-pricer. You can move it to another workspace instead.",
            &["muted", "small"],
        ));
        root.add_named(&scrolled(&page), Some("list"));

        // Setup view.
        let setup = page_box();
        let setup_title = label("", &["page-title"]);
        let setup_intro = label("", &["app-lead"]);
        let setup_spinner = gtk::Spinner::new();
        setup_spinner.set_halign(gtk::Align::Start);
        let changes = gtk::Box::new(gtk::Orientation::Vertical, 6);
        changes.add_css_class("app-list");
        changes.add_css_class("change-list");
        let notes = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let manual = gtk::Box::new(gtk::Orientation::Vertical, 8);
        manual.append(&label("Add these lines yourself:", &["row-title"]));
        let manual_text = label("", &["code"]);
        manual_text.set_selectable(true);
        manual.append(&manual_text);
        let copy = gtk::Button::with_label("Copy lines");
        copy.set_halign(gtk::Align::Start);
        manual.append(&copy);
        manual.set_visible(false);
        let setup_error = label("", &["error-line"]);
        setup_error.set_selectable(true);
        setup_error.set_visible(false);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("Cancel");
        let confirm = gtk::Button::with_label("Set up");
        confirm.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&confirm);
        for w in [
            setup_title.upcast_ref::<gtk::Widget>(),
            setup_intro.upcast_ref(),
            setup_spinner.upcast_ref(),
            changes.upcast_ref(),
            notes.upcast_ref(),
            manual.upcast_ref(),
            setup_error.upcast_ref(),
            buttons.upcast_ref(),
        ] {
            setup.append(w);
        }
        root.add_named(&scrolled(&setup), Some("setup"));
        root.set_visible_child_name("list");

        let page = Rc::new(StatusPage {
            root,
            intro,
            rows,
            on_action: OnceCell::new(),
            step: Cell::new(SetupStep::Closed),
            target: RefCell::new(None),
            setup_title,
            setup_intro,
            setup_spinner,
            changes,
            notes,
            manual,
            manual_text,
            copy,
            setup_error,
            cancel,
            confirm,
            on_setup_closed: OnceCell::new(),
            generation: Cell::new(0),
        });

        for (i, r) in page.rows.iter().enumerate() {
            let weak = Rc::downgrade(&page);
            r.button.connect_clicked(move |_| {
                let Some(p) = weak.upgrade() else { return };
                if let (Some(action), Some(f)) = (p.rows[i].action.get(), p.on_action.get()) {
                    f(action);
                }
            });
        }
        let weak = Rc::downgrade(&page);
        page.cancel.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.close_setup();
            }
        });
        let weak = Rc::downgrade(&page);
        page.confirm.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                match p.step.get() {
                    SetupStep::Preview => p.run_setup(),
                    _ => p.close_setup(),
                }
            }
        });
        let text = page.manual_text.clone();
        page.copy.connect_clicked(move |b| {
            b.clipboard().set_text(&text.text());
            b.set_label("Copied");
        });
        page
    }

    pub fn set_on_action(&self, f: impl Fn(Action) + 'static) {
        let _ = self.on_action.set(Box::new(f));
    }

    /// Called when the setup view closes (the binds may have changed).
    pub fn set_on_setup_closed(&self, f: impl Fn() + 'static) {
        let _ = self.on_setup_closed.set(Box::new(f));
    }

    fn set_intro(&self, trigger: TriggerMode, cfg: &Config) {
        let text = match trigger {
            TriggerMode::Hotkey => format!(
                "Hover an item in Path of Exile 2 and press {} to price it. {} opens the details view, \
                 where you can change the search.",
                format_hotkey(&cfg.hotkey_check),
                format_hotkey(&cfg.hotkey_details)
            ),
            TriggerMode::Copy => {
                "Hover an item in Path of Exile 2 and press Ctrl+Alt+C. The price card opens \
                                  as soon as the item is copied."
                    .to_string()
            }
        };
        self.intro.set_text(&text);
    }

    /// The core has not reported yet.
    pub fn show_waiting(&self, cfg: &Config) {
        self.set_intro(TriggerMode::Hotkey, cfg);
        let titles = ["Desktop", "Hotkeys", "Game", "Price data", "Searches"];
        let rows: Vec<StatusRow> = titles
            .into_iter()
            .map(|title| StatusRow {
                title, level: Level::Pending, detail: "Checking…".into(), action: None
            })
            .collect();
        self.set_rows(&rows);
    }

    pub fn show_rows(&self, rows: &[StatusRow], trigger: TriggerMode, cfg: &Config) {
        self.set_intro(trigger, cfg);
        self.set_rows(rows);
    }

    fn set_rows(&self, rows: &[StatusRow]) {
        for (w, r) in self.rows.iter().zip(rows) {
            w.icon.set_text(r.level.symbol());
            set_level(&w.icon, r.level);
            w.title.set_text(r.title);
            if w.detail.text() != r.detail {
                w.detail.set_text(&r.detail);
            }
            w.action.set(r.action);
            w.button.set_visible(r.action.is_some());
            if let Some(a) = r.action {
                w.button.set_label(a.label());
            }
        }
    }

    pub fn in_setup(&self) -> bool {
        self.step.get() != SetupStep::Closed
    }

    /// Open the setup view and work out what setup would change.
    pub fn start_setup(self: &Rc<Self>, paths: SetupPaths, desktop: DesktopKind) {
        if self.in_setup() {
            return;
        }
        *self.target.borrow_mut() = Some((paths.clone(), desktop));
        self.set_step(SetupStep::Planning);
        self.root.set_visible_child_name("setup");
        let rx = install(paths, desktop, true);
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(result) = rx.recv().await else { return };
            let Some(p) = weak.upgrade() else { return };
            if p.generation.get() != generation {
                return;
            }
            match result {
                Ok(report) => p.show_preview(&report),
                Err(e) => p.show_setup_error(&e),
            }
        });
    }

    fn run_setup(self: &Rc<Self>) {
        let Some((paths, desktop)) = self.target.borrow().clone() else { return };
        self.set_step(SetupStep::Running);
        let rx = install(paths, desktop, false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(result) = rx.recv().await else { return };
            let Some(p) = weak.upgrade() else { return };
            match result {
                Ok(report) => p.show_report(&report),
                Err(e) => p.show_setup_error(&e),
            }
        });
    }

    /// Leave the setup view; false when it was not open.
    pub fn cancel_setup(&self) -> bool {
        if !self.in_setup() || self.step.get() == SetupStep::Running {
            return false;
        }
        self.close_setup();
        true
    }

    fn close_setup(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.set_step(SetupStep::Closed);
        self.root.set_visible_child_name("list");
        if let Some(f) = self.on_setup_closed.get() {
            f();
        }
    }

    fn set_step(&self, step: SetupStep) {
        self.step.set(step);
        let busy = matches!(step, SetupStep::Planning | SetupStep::Running);
        self.setup_spinner.set_visible(busy);
        self.setup_spinner.set_spinning(busy);
        self.confirm.set_sensitive(!busy);
        self.cancel.set_sensitive(step != SetupStep::Running);
        self.cancel.set_visible(step != SetupStep::Done);
        match step {
            SetupStep::Closed => {}
            SetupStep::Planning => {
                self.setup_title.set_text("Set up hotkeys");
                self.setup_intro.set_text("Checking what needs to change…");
                self.confirm.set_label("Set up");
                clear(&self.changes);
                clear(&self.notes);
                self.changes.set_visible(false);
                self.manual.set_visible(false);
                self.setup_error.set_visible(false);
            }
            SetupStep::Preview => self.confirm.set_label("Set up"),
            SetupStep::Running => self.setup_intro.set_text("Setting up…"),
            SetupStep::Done => self.confirm.set_label("Done"),
        }
        if step != SetupStep::Closed {
            self.confirm.grab_focus();
        }
    }

    fn fill(&self, report: &SetupReport, home: &std::path::Path) -> usize {
        clear(&self.changes);
        clear(&self.notes);
        let lines: Vec<String> =
            report.changes.iter().filter_map(|c| state::describe_change(c, home)).collect();
        for l in &lines {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let bullet = label("•", &["bullet"]);
            bullet.set_valign(gtk::Align::Start);
            let text = label(l, &["change-text"]);
            text.set_hexpand(true);
            row.append(&bullet);
            row.append(&text);
            self.changes.append(&row);
        }
        self.changes.set_visible(!lines.is_empty());
        let notices = state::notices(&report.changes, &report.notices);
        for n in &notices {
            let first = n.lines().next().unwrap_or_default();
            self.notes.append(&label(&state::sentence(first), &["muted", "small"]));
        }
        let manual = state::manual_lines(&notices);
        self.manual_text.set_text(&manual.join("\n"));
        self.copy.set_label("Copy lines");
        self.manual.set_visible(!manual.is_empty());
        lines.len()
    }

    fn home(&self) -> std::path::PathBuf {
        self.target.borrow().as_ref().map(|(p, _)| p.home.clone()).unwrap_or_default()
    }

    /// The dry run finished: list what setup will do.
    pub fn show_preview(&self, report: &SetupReport) {
        self.set_step(SetupStep::Preview);
        let n = self.fill(report, &self.home());
        if n == 0 {
            self.setup_intro.set_text("Everything is already in place. Nothing needs to change.");
            self.set_step(SetupStep::Done);
        } else {
            self.setup_intro.set_text("Setup will make these changes.");
        }
    }

    /// Setup ran: say what it did.
    pub fn show_report(&self, report: &SetupReport) {
        self.set_step(SetupStep::Done);
        self.setup_title.set_text("Hotkeys set up");
        self.setup_intro.set_text("Done. These changes were made:");
        if self.fill(report, &self.home()) == 0 {
            self.setup_intro.set_text("Done. Nothing needed to change.");
        }
    }

    fn show_setup_error(&self, message: &str) {
        self.set_step(SetupStep::Done);
        self.confirm.set_label("Close");
        self.setup_intro.set_text("Setup could not finish. Nothing more was changed.");
        self.setup_error.set_text(&state::sentence(message));
        self.setup_error.set_visible(true);
    }
}
