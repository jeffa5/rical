//! The Storage view: where the space in the mailbox goes. A tab with the
//! mailbox cut by one slice at a time (folder, sender, age, size…), each
//! row narrowing to its messages, and the biggest messages of what is
//! picked. It only reads the header index; nothing here changes mail.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use adw::prelude::*;
use chrono::{Local, TimeZone as _};
use gtk::{gdk, gio, glib};
use rical_maildir::storage::{self, Breakdown, Filter, Found, Order, Slice};
use rical_ui::{binds::Lookup, keys::key_of, palette};

use crate::{
    cmds,
    run::{REGISTRY, StateValues},
    state::SharedState,
    window::Window,
};

/// "1.2 GB", "340 KB": the size of mail as people count it.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 || v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn count_text(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn date_text(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%-d %b %Y").to_string())
        .unwrap_or_default()
}

/// What the filter picks, as the words on its chips.
fn chips(f: &Filter, root: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(list) = &f.folders {
        let names: Vec<String> = list
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        out.push(format!("in {}", names.join(", ")));
    }
    if let Some(s) = &f.sender {
        out.push(format!("from {s}"));
    }
    if let Some(d) = &f.domain {
        out.push(format!("from @{d}"));
    }
    match (f.since, f.before) {
        (Some(a), Some(b)) => out.push(format!("dated {} – {}", date_text(a), date_text(b - 1))),
        (Some(a), None) => out.push(format!("since {}", date_text(a))),
        (None, Some(b)) => out.push(format!("before {}", date_text(b))),
        _ => {}
    }
    match (f.larger, f.smaller) {
        (Some(a), Some(b)) => out.push(format!("{} to {}", size_text(a), size_text(b))),
        (Some(a), None) => out.push(format!("over {}", size_text(a))),
        (None, Some(b)) => out.push(format!("under {}", size_text(b))),
        _ => {}
    }
    for (v, yes, no) in [
        (f.attachments, "with attachments", "no attachments"),
        (f.unread, "unread", "read"),
        (f.flagged, "flagged", "not flagged"),
        (f.answered, "answered", "not answered"),
    ] {
        if let Some(on) = v {
            out.push((if on { yes } else { no }).to_owned());
        }
    }
    if f.duplicates {
        out.push("also somewhere else".to_owned());
    }
    out
}

pub struct Storage {
    /// What the tab shows.
    pub root: gtk::Box,
    page: RefCell<Option<adw::TabPage>>,
    main: Rc<Window>,
    state: SharedState,
    slice: Cell<Slice>,
    /// The filter now, and the ones before it (what `widen` goes back to).
    filter: RefCell<Filter>,
    before: RefCell<Vec<Filter>>,
    rows: RefCell<Breakdown>,
    slice_buttons: Vec<(Slice, gtk::ToggleButton)>,
    summary: gtk::Label,
    scanning: gtk::Label,
    chips: gtk::FlowBox,
    list: gtk::ListBox,
    more: gtk::Label,
    biggest: gtk::ListBox,
    biggest_title: gtk::Label,
    status: gtk::Label,
    /// How far a scan has got (folders done), and of how many; 0 of 0 when none runs.
    progress: Arc<(AtomicUsize, AtomicUsize)>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    pub history: RefCell<Vec<String>>,
    pending_keys: RefCell<Vec<rical_ui::binds::Key>>,
    quiet: Cell<bool>,
    me: RefCell<std::rc::Weak<Storage>>,
}

const SHOWN: usize = 300;
const BIGGEST: usize = 60;

/// Open the Storage tab (or go to it).
pub fn open(win: &Rc<Window>) {
    if let Some(s) = win.storage.borrow().clone() {
        s.show_tab();
        return;
    }
    let s = Storage::new(win);
    let page = win.tabs.append(&s.root);
    page.set_title("Storage");
    page.set_icon(Some(&gio::ThemedIcon::new("drive-harddisk-symbolic")));
    *s.page.borrow_mut() = Some(page.clone());
    *win.storage.borrow_mut() = Some(s.clone());
    win.tabs.set_selected_page(&page);
    s.refresh();
    // what was never counted is counted now, in the background
    if s.unscanned() > 0 {
        s.scan();
    }
}

impl Storage {
    fn new(main: &Rc<Window>) -> Rc<Storage> {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(8)
            .margin_start(16)
            .margin_end(16)
            .build();

        let summary = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["title-2"])
            .build();
        let scanning = gtk::Label::builder()
            .xalign(1.0)
            .css_classes(["dim-label", "caption"])
            .build();
        let top = gtk::Box::builder().spacing(12).build();
        top.append(&summary);
        top.append(&scanning);
        root.append(&top);

        let bar = gtk::Box::builder()
            .spacing(0)
            .css_classes(["linked"])
            .halign(gtk::Align::Start)
            .build();
        let mut slice_buttons: Vec<(Slice, gtk::ToggleButton)> = Vec::new();
        for s in Slice::ALL {
            let b = gtk::ToggleButton::builder()
                .label(match s {
                    Slice::Folder => "Folders",
                    Slice::Sender => "Senders",
                    Slice::Domain => "Domains",
                    Slice::Year => "Years",
                    Slice::Age => "Age",
                    Slice::Size => "Size",
                    Slice::Attachments => "Attachments",
                    Slice::State => "State",
                })
                .focus_on_click(false)
                .build();
            if let Some((_, first)) = slice_buttons.first() {
                b.set_group(Some(first));
            }
            bar.append(&b);
            slice_buttons.push((s, b));
        }
        root.append(&bar);

        let chips = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(12)
            .column_spacing(6)
            .row_spacing(4)
            .homogeneous(false)
            .halign(gtk::Align::Start)
            .build();
        root.append(&chips);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["boxed-list"])
            .build();
        list.set_can_focus(false);
        let more = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["dim-label", "caption"])
            .margin_top(6)
            .visible(false)
            .build();
        let left = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        left.append(&list);
        left.append(&more);
        let left_scroll = gtk::ScrolledWindow::builder()
            .child(&left)
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let biggest_title = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        let biggest = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        biggest.set_can_focus(false);
        let right = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        right.append(&biggest_title);
        right.append(&biggest);
        let right_scroll = gtk::ScrolledWindow::builder()
            .child(&right)
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let panes = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&left_scroll)
            .end_child(&right_scroll)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .vexpand(true)
            .wide_handle(true)
            .build();
        root.append(&panes);

        let status = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["dim-label", "caption"])
            .build();
        root.append(&status);

        let s = Rc::new(Storage {
            root,
            page: RefCell::new(None),
            state: main.state.clone(),
            main: main.clone(),
            slice: Cell::new(Slice::Folder),
            filter: RefCell::new(Filter::default()),
            before: RefCell::new(Vec::new()),
            rows: RefCell::new(Breakdown::default()),
            slice_buttons,
            summary,
            scanning,
            chips,
            list,
            more,
            biggest,
            biggest_title,
            status,
            progress: Arc::new((AtomicUsize::new(0), AtomicUsize::new(0))),
            stop: Arc::default(),
            history: RefCell::default(),
            pending_keys: RefCell::default(),
            quiet: Cell::new(false),
            me: RefCell::default(),
        });
        *s.me.borrow_mut() = Rc::downgrade(&s);
        for (slice, b) in &s.slice_buttons {
            let weak = Rc::downgrade(&s);
            let slice = *slice;
            b.connect_toggled(move |b| {
                if let Some(s) = weak.upgrade()
                    && b.is_active()
                    && !s.quiet.get()
                {
                    s.slice.set(slice);
                    s.refresh();
                }
            });
        }
        let weak = Rc::downgrade(&s);
        s.list.connect_row_activated(move |_, _| {
            if let Some(s) = weak.upgrade() {
                s.narrow();
            }
        });
        s
    }

    pub fn show_tab(&self) {
        if let Some(p) = self.page.borrow().as_ref() {
            self.main.tabs.set_selected_page(p);
        }
    }

    pub fn page(&self) -> Option<adw::TabPage> {
        self.page.borrow().clone()
    }

    fn toast(&self, text: &str) {
        self.main.toast(text);
    }

    fn cache_dir(&self) -> Option<std::path::PathBuf> {
        crate::load::cache_dir()
    }

    fn mail_root(&self) -> std::path::PathBuf {
        self.state.borrow().root.clone()
    }

    /// How many folders the index has not read yet.
    fn unscanned(&self) -> usize {
        let Some(dir) = self.cache_dir() else {
            return 0;
        };
        let known = storage::scanned(&dir);
        self.state
            .borrow()
            .folders
            .iter()
            .filter(|f| !known.contains(&f.path))
            .count()
    }

    /// Read every folder the index has not seen, then again what changed,
    /// in the background.
    fn scan(self: &Rc<Self>) {
        let Some(dir) = self.cache_dir() else {
            return;
        };
        if self.progress.1.load(Ordering::Relaxed) > 0 {
            return;
        }
        let folders = self.state.borrow().folders.clone();
        self.progress.0.store(0, Ordering::Relaxed);
        self.progress.1.store(folders.len(), Ordering::Relaxed);
        self.stop.store(false, Ordering::Relaxed);
        let (progress, stop) = (self.progress.clone(), self.stop.clone());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let job = gio::spawn_blocking(move || {
                storage::scan(&dir, &folders, |done, total| {
                    progress.0.store(done, Ordering::Relaxed);
                    progress.1.store(total, Ordering::Relaxed);
                    !stop.load(Ordering::Relaxed)
                });
            });
            // show how far it has got while it reads
            let ticker = {
                let weak = weak.clone();
                glib::timeout_add_local(Duration::from_millis(400), move || match weak.upgrade() {
                    Some(s) if s.progress.1.load(Ordering::Relaxed) > 0 => {
                        s.show_progress();
                        s.refresh();
                        glib::ControlFlow::Continue
                    }
                    _ => glib::ControlFlow::Break,
                })
            };
            let _ = job.await;
            ticker.remove();
            if let Some(s) = weak.upgrade() {
                s.progress.1.store(0, Ordering::Relaxed);
                s.show_progress();
                s.refresh();
            }
        });
        self.show_progress();
    }

    fn show_progress(&self) {
        let (done, total) = (
            self.progress.0.load(Ordering::Relaxed),
            self.progress.1.load(Ordering::Relaxed),
        );
        self.scanning.set_label(&if total > 0 {
            format!("Counting folders… {done} of {total}")
        } else {
            let n = self.state.borrow().folders.len();
            format!("{} of {n} folders counted", n - self.unscanned())
        });
    }

    /// Everything drawn again from the index: the totals, the rows of the
    /// slice, the chips, the biggest messages.
    pub fn refresh(self: &Rc<Self>) {
        let Some(dir) = self.cache_dir() else {
            self.summary.set_label("No header index to read");
            return;
        };
        let now = chrono::Utc::now().timestamp();
        let filter = self.filter.borrow().clone();
        let slice = self.slice.get();
        let b = storage::breakdown(&dir, &filter, slice, now, SHOWN);
        let root = self.mail_root();

        self.summary.set_label(&format!(
            "{} · {} messages",
            size_text(b.bytes),
            count_text(b.messages)
        ));
        self.show_progress();

        self.quiet.set(true);
        for (s, btn) in &self.slice_buttons {
            btn.set_active(*s == slice);
        }
        self.quiet.set(false);

        // chips
        while let Some(c) = self.chips.first_child() {
            self.chips.remove(&c);
        }
        let words = chips(&filter, &root);
        self.chips.set_visible(!words.is_empty());
        for w in &words {
            let l = gtk::Label::builder()
                .label(w)
                .css_classes(["pill", "caption"])
                .build();
            self.chips.insert(&l, -1);
        }

        // rows
        let selected = self.list.selected_row().map(|r| r.index()).unwrap_or(0);
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let max = b.rows.iter().map(|r| r.bytes).max().unwrap_or(1).max(1);
        for r in &b.rows {
            let label = if slice == Slice::Folder {
                std::path::Path::new(&r.key)
                    .strip_prefix(&root)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| r.label.clone())
            } else {
                r.label.clone()
            };
            self.list.append(&row_widget(
                &label,
                r.bytes,
                r.messages,
                r.bytes as f64 / max as f64,
                b.bytes,
            ));
        }
        self.more.set_visible(b.more > 0);
        self.more.set_label(&format!(
            "and {} more, smaller than these",
            count_text(b.more as u64)
        ));
        if let Some(row) = self
            .list
            .row_at_index(selected.min(b.rows.len().saturating_sub(1) as i32))
        {
            self.list.select_row(Some(&row));
        }
        *self.rows.borrow_mut() = b;

        // the biggest messages of what is picked
        let found = storage::messages(&dir, &filter, Order::Biggest, BIGGEST);
        self.biggest_title.set_label(&if filter.is_empty() {
            "Biggest messages".to_owned()
        } else {
            "Biggest of these".to_owned()
        });
        while let Some(c) = self.biggest.first_child() {
            self.biggest.remove(&c);
        }
        for m in &found {
            self.biggest.append(&message_widget(m));
        }

        let hint = if self.before.borrow().is_empty() {
            "j k move · Enter narrows to the row · Tab or 1–8 changes how it is cut"
        } else {
            "j k move · Enter narrows · Backspace widens · Tab or 1–8 changes how it is cut"
        };
        self.status.set_label(hint);
    }

    fn move_row(&self, by: &str) {
        let n = self.rows.borrow().rows.len() as i32;
        if n == 0 {
            return;
        }
        let at = self.list.selected_row().map_or(0, |r| r.index());
        let to = match by {
            "next" => (at + 1).min(n - 1),
            "prev" => (at - 1).max(0),
            "first" => 0,
            "last" => n - 1,
            "page-down" => (at + 10).min(n - 1),
            "page-up" => (at - 10).max(0),
            _ => at,
        };
        if let Some(row) = self.list.row_at_index(to) {
            self.list.select_row(Some(&row));
            // keep it in view
            row.grab_focus();
            self.list.set_can_focus(false);
        }
    }

    /// Pick the messages of the selected row.
    fn narrow(self: &Rc<Self>) {
        let Some(at) = self.list.selected_row().map(|r| r.index() as usize) else {
            return;
        };
        let Some(row) = self.rows.borrow().rows.get(at).cloned() else {
            return;
        };
        let now = chrono::Utc::now().timestamp();
        let slice = self.slice.get();
        let current = self.filter.borrow().clone();
        let next = storage::narrow(&current, slice, &row.key, now);
        if next == current {
            return;
        }
        self.before.borrow_mut().push(current);
        *self.filter.borrow_mut() = next;
        // the same cut would only show the one row: go on to another
        self.slice.set(match slice {
            Slice::Folder => Slice::Sender,
            Slice::Sender | Slice::Domain => Slice::Year,
            _ => Slice::Folder,
        });
        self.list.select_row(self.list.row_at_index(0).as_ref());
        self.refresh();
    }

    fn widen(self: &Rc<Self>, all: bool) {
        let prev = if all {
            let first = self.before.borrow().first().cloned();
            self.before.borrow_mut().clear();
            first
        } else {
            self.before.borrow_mut().pop()
        };
        match prev {
            Some(f) => {
                *self.filter.borrow_mut() = f;
                self.refresh();
            }
            None => self.toast("Nothing is narrowed"),
        }
    }

    fn set_slice(self: &Rc<Self>, which: &str) -> Result<(), String> {
        let all = Slice::ALL;
        let at = all.iter().position(|s| *s == self.slice.get()).unwrap_or(0);
        let to = match which {
            "next" => all[(at + 1) % all.len()],
            "prev" => all[(at + all.len() - 1) % all.len()],
            name => match name.parse::<usize>() {
                Ok(n) if (1..=all.len()).contains(&n) => all[n - 1],
                _ => Slice::parse(name).ok_or_else(|| {
                    format!(
                        "no way of cutting it called “{name}” ({})",
                        all.map(Slice::name).join(", ")
                    )
                })?,
            },
        };
        self.slice.set(to);
        self.list.select_row(self.list.row_at_index(0).as_ref());
        self.refresh();
        Ok(())
    }

    pub fn execute(self: &Rc<Self>, line: &str) -> Result<(), String> {
        let p = REGISTRY
            .parse(line, cmds::STORAGE)
            .map_err(|e| e.to_string())?;
        match p.spec {
            "storage" => self.refresh(),
            "slice" => self.set_slice(p.arg(0).unwrap_or("next"))?,
            "row" => self.move_row(p.arg(0).unwrap_or("next")),
            "narrow" => self.narrow(),
            "widen" => self.widen(p.arg(0) == Some("all")),
            "scan" => {
                if self.progress.1.load(Ordering::Relaxed) > 0 {
                    return Err("already counting".into());
                }
                self.scan();
            }
            "tab" => self.main.tab_command(p.arg(0).unwrap_or("next"))?,
            "tab-close" => self.close_tab(),
            "settings" => crate::prefs::show(&self.main),
            "about" => self.main.execute("about")?,
            "help" => {
                rical_ui::help::dialog(&cmds::HELP, &self.main.binds, "storage")
                    .present(Some(&self.main.window));
            }
            "quit" => self.main.execute("quit")?,
            other => return Err(format!("“{other}” is for the list of mail")),
        }
        Ok(())
    }

    fn close_tab(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(p) = self.page.borrow().clone() {
            self.main.tabs.close_page(&p);
        }
    }

    /// Keys here are bindings, as in the list: nothing is typed.
    pub fn handle_key(
        self: &Rc<Self>,
        keyval: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        if self.main.window.visible_dialog().is_some() {
            return Proceed;
        }
        let Some(key) = key_of(keyval, mods) else {
            return Proceed;
        };
        let mut pending = self.pending_keys.borrow_mut();
        pending.push(key.clone());
        let look = |p: &[rical_ui::binds::Key]| match self.main.binds.lookup("storage", p) {
            Lookup::None => self.main.binds.lookup("global", p),
            found => found,
        };
        let mut found = look(&pending);
        if matches!(found, Lookup::None) && pending.len() > 1 {
            pending.clear();
            pending.push(key);
            found = look(&pending);
        }
        match found {
            Lookup::Found(action) => {
                pending.clear();
                drop(pending);
                for line in &action.run {
                    if let Err(e) = self.execute(line) {
                        self.toast(&e);
                        return Stop;
                    }
                }
                if let Some(text) = &action.prefill {
                    palette::open(self, text);
                }
                Stop
            }
            Lookup::Prefix => Stop,
            Lookup::None => {
                pending.clear();
                Proceed
            }
        }
    }
}

impl palette::Host for Storage {
    fn anchor(&self) -> gtk::Widget {
        self.summary.clone().upcast()
    }

    fn window(&self) -> adw::ApplicationWindow {
        self.main.window.clone()
    }

    fn complete(&self, line: &str) -> rical_ui::command::Completion {
        let state = self.state.borrow();
        REGISTRY.complete(line, cmds::STORAGE, &StateValues(&state))
    }

    fn execute(self: &Rc<Self>, line: &str) -> Result<(), String> {
        Storage::execute(self, line)
    }

    fn history(&self) -> &RefCell<Vec<String>> {
        &self.history
    }

    fn focus_view(&self) {}

    fn placeholder(&self) -> &'static str {
        "command, e.g. slice sender, narrow, widen, scan"
    }
}

fn row_widget(label: &str, bytes: u64, messages: u64, share: f64, total: u64) -> gtk::Widget {
    let name = gtk::Label::builder()
        .label(label)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    let size = gtk::Label::builder()
        .label(size_text(bytes))
        .xalign(1.0)
        .width_chars(8)
        .css_classes(["numeric"])
        .build();
    let of = if total > 0 {
        format!("{:.0}%", bytes as f64 * 100.0 / total as f64)
    } else {
        String::new()
    };
    let detail = gtk::Label::builder()
        .label(format!(
            "{} message{} · {of}",
            count_text(messages),
            if messages == 1 { "" } else { "s" }
        ))
        .xalign(1.0)
        .css_classes(["dim-label", "caption", "numeric"])
        .build();
    let level = gtk::LevelBar::builder()
        .min_value(0.0)
        .max_value(1.0)
        .value(share.clamp(0.0, 1.0))
        .hexpand(true)
        .build();
    let top = gtk::Box::builder().spacing(12).build();
    top.append(&name);
    top.append(&size);
    let under = gtk::Box::builder().spacing(12).build();
    under.append(&level);
    under.append(&detail);
    let b = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    b.append(&top);
    b.append(&under);
    b.upcast()
}

fn message_widget(m: &Found) -> gtk::Widget {
    let size = gtk::Label::builder()
        .label(size_text(m.size))
        .xalign(1.0)
        .width_chars(8)
        .css_classes(if m.flagged {
            vec!["numeric", "warning"]
        } else {
            vec!["numeric"]
        })
        .valign(gtk::Align::Start)
        .build();
    let subject = gtk::Label::builder()
        .label(if m.subject.is_empty() {
            "(no subject)"
        } else {
            &m.subject
        })
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let from = gtk::Label::builder()
        .label(format!("{} · {}", m.from, date_text(m.date)))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "caption"])
        .build();
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    text.append(&subject);
    text.append(&from);
    let row = gtk::Box::builder()
        .spacing(12)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    row.append(&size);
    row.append(&text);
    row.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_counts_read_like_people_write_them() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(900), "900 B");
        assert_eq!(size_text(2048), "2.0 KB");
        assert_eq!(size_text(150 * 1024), "150 KB");
        assert_eq!(size_text(5 * 1024 * 1024 + 300 * 1024), "5.3 MB");
        assert_eq!(size_text(6_900_000_000), "6.4 GB");
        assert_eq!(count_text(48921), "48,921");
        assert_eq!(count_text(12), "12");
        assert_eq!(count_text(1000), "1,000");
    }
}
