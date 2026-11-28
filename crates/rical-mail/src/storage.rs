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
use rical_maildir::storage::{self, Breakdown, Extra, Filter, Found, Order, Slice};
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

/// A chip's way of switching its own part of the filter off.
type Drop = fn(&mut Filter);

/// What the filter picks, as the words on its chips.
fn chips(f: &Filter, root: &std::path::Path) -> Vec<String> {
    removable(f, root).into_iter().map(|(w, _)| w).collect()
}

/// The chips, each with what clicking it removes.
fn removable(f: &Filter, root: &std::path::Path) -> Vec<(String, Drop)> {
    let mut out: Vec<(String, Drop)> = Vec::new();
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
        out.push((format!("in {}", names.join(", ")), |f| f.folders = None));
    }
    if let Some(s) = &f.sender {
        out.push((format!("from {s}"), |f| f.sender = None));
    }
    if let Some(d) = &f.domain {
        out.push((format!("from @{d}"), |f| f.domain = None));
    }
    let dated: Drop = |f| {
        f.since = None;
        f.before = None;
    };
    match (f.since, f.before) {
        (Some(a), Some(b)) => out.push((
            format!("dated {} – {}", date_text(a), date_text(b - 1)),
            dated,
        )),
        (Some(a), None) => out.push((format!("since {}", date_text(a)), dated)),
        (None, Some(b)) => out.push((format!("before {}", date_text(b)), dated)),
        _ => {}
    }
    let sized: Drop = |f| {
        f.larger = None;
        f.smaller = None;
    };
    match (f.larger, f.smaller) {
        (Some(a), Some(b)) => out.push((format!("{} to {}", size_text(a), size_text(b)), sized)),
        (Some(a), None) => out.push((format!("over {}", size_text(a)), sized)),
        (None, Some(b)) => out.push((format!("under {}", size_text(b)), sized)),
        _ => {}
    }
    let flags: [(Option<bool>, &str, &str, Drop); 4] = [
        (f.attachments, "with attachments", "no attachments", |f| {
            f.attachments = None
        }),
        (f.unread, "unread", "read", |f| f.unread = None),
        (f.flagged, "flagged", "not flagged", |f| f.flagged = None),
        (f.answered, "answered", "not answered", |f| {
            f.answered = None
        }),
    ];
    for (v, yes, no, drop) in flags {
        if let Some(on) = v {
            out.push(((if on { yes } else { no }).to_owned(), drop));
        }
    }
    if f.duplicates {
        out.push(("also somewhere else".to_owned(), |f| f.duplicates = false));
    }
    if let Some(l) = &f.list {
        let words = if l.is_empty() {
            "not from a list".to_owned()
        } else {
            format!("list {l}")
        };
        out.push((words, |f| f.list = None));
    }
    if let Some(b) = f.bulk {
        let words = (if b { "bulk mail" } else { "not bulk mail" }).to_owned();
        out.push((words, |f| f.bulk = None));
    }
    if let Some(k) = &f.kind {
        let words = format!("with {}", storage::kind_label(k).to_lowercase());
        out.push((words, |f| f.kind = None));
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
    clear_button: gtk::Button,
    list: gtk::ListBox,
    more: gtk::Label,
    biggest: gtk::ListBox,
    biggest_title: gtk::Label,
    /// What the right-hand list shows, row for row.
    found: RefCell<Vec<Found>>,
    /// The right-hand list has the keys, not the breakdown.
    on_messages: Cell<bool>,
    status: gtk::Label,
    /// How far a scan has got (folders done), and of how many; 0 of 0 when none runs.
    progress: Arc<(AtomicUsize, AtomicUsize, AtomicUsize)>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    pub history: RefCell<Vec<String>>,
    pending_keys: RefCell<Vec<rical_ui::binds::Key>>,
    quiet: Cell<bool>,
    /// Leave the Trash folders out of every total and list.
    hide_trash: Cell<bool>,
    trash_toggle: gtk::CheckButton,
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
        let trash_toggle = gtk::CheckButton::builder()
            .label("Hide Trash")
            .tooltip_text("Leave the Trash folders out of the totals and lists (T)")
            .valign(gtk::Align::Center)
            .build();
        top.append(&trash_toggle);
        top.append(&scanning);
        root.append(&top);

        let bar = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(11)
            .column_spacing(4)
            .row_spacing(4)
            .homogeneous(false)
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
                    Slice::Attachments => "Attached",
                    Slice::List => "Lists",
                    Slice::Type => "Files",
                    Slice::Ideas => "Ideas",
                    Slice::State => "State",
                })
                .focus_on_click(false)
                .build();
            bar.insert(&b, -1);
            if let Some(child) = b.parent() {
                child.set_focusable(false);
            }
            slice_buttons.push((s, b));
        }
        root.append(&bar);

        bar.set_can_focus(false);
        let chips = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(12)
            .column_spacing(6)
            .row_spacing(4)
            .homogeneous(false)
            .halign(gtk::Align::Start)
            .build();
        let clear_button = gtk::Button::builder()
            .label("Clear Filters")
            .tooltip_text("Back to everything (H)")
            .css_classes(["flat", "caption"])
            .valign(gtk::Align::Start)
            .visible(false)
            .focusable(false)
            .build();
        let chip_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chip_row.append(&chips);
        chip_row.append(&clear_button);
        root.append(&chip_row);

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
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["boxed-list"])
            .build();
        biggest.set_can_focus(false);
        let right = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        biggest_title.set_hexpand(true);
        let review_button = gtk::Button::builder()
            .label("Review in a Tab")
            .tooltip_text("Look at these messages one by one in a tab of their own (r)")
            .build();
        let clean_button = gtk::Button::builder()
            .label("Clean Up…")
            .tooltip_text("Move all of these to the Trash, after asking (d)")
            .css_classes(["destructive-action"])
            .build();
        let head = gtk::Box::builder().spacing(6).build();
        head.append(&biggest_title);
        head.append(&review_button);
        head.append(&clean_button);
        right.append(&head);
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
            clear_button,
            list,
            more,
            biggest,
            biggest_title,
            found: RefCell::default(),
            on_messages: Cell::new(false),
            status,
            progress: Arc::new((
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
            )),
            stop: Arc::default(),
            history: RefCell::default(),
            pending_keys: RefCell::default(),
            quiet: Cell::new(false),
            hide_trash: Cell::new(false),
            trash_toggle,
            me: RefCell::default(),
        });
        *s.me.borrow_mut() = Rc::downgrade(&s);
        let weak = Rc::downgrade(&s);
        s.trash_toggle.connect_toggled(move |t| {
            if let Some(s) = weak.upgrade()
                && !s.quiet.get()
            {
                s.set_hide_trash(t.is_active());
            }
        });
        {
            let weak = Rc::downgrade(&s);
            s.clear_button.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.widen(true);
                }
            });
        }
        for (button, line) in [(&review_button, "review"), (&clean_button, "cleanup")] {
            let weak = Rc::downgrade(&s);
            button.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade()
                    && let Err(e) = s.execute(line)
                {
                    s.toast(&e);
                }
            });
        }
        let weak = Rc::downgrade(&s);
        s.biggest.connect_row_activated(move |_, row| {
            if let Some(s) = weak.upgrade() {
                s.open_review(row.index() as usize);
            }
        });
        // a click in either list is where the keys go
        for (list, messages) in [(&s.list, false), (&s.biggest, true)] {
            let click = gtk::GestureClick::new();
            let weak = Rc::downgrade(&s);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(s) = weak.upgrade() {
                    s.set_pane(messages);
                }
            });
            list.add_controller(click);
        }
        for (slice, b) in &s.slice_buttons {
            let weak = Rc::downgrade(&s);
            let slice = *slice;
            b.connect_toggled(move |b| {
                let Some(s) = weak.upgrade() else { return };
                if s.quiet.get() {
                    return;
                }
                if b.is_active() {
                    s.slice.set(slice);
                    s.refresh();
                } else {
                    // the one in front stays pressed
                    s.quiet.set(true);
                    b.set_active(true);
                    s.quiet.set(false);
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
        self.progress.2.store(0, Ordering::Relaxed);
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
                // then inside the big messages, for what is attached
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                progress.2.store(1, Ordering::Relaxed);
                progress.0.store(0, Ordering::Relaxed);
                progress
                    .1
                    .store(storage::pending_analysis(&dir).max(1), Ordering::Relaxed);
                storage::analyse(&dir, |done, total| {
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
            if self.progress.2.load(Ordering::Relaxed) == 1 {
                format!("Looking inside big messages… {done} of {total}")
            } else {
                format!("Counting folders… {done} of {total}")
            }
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
        // what was picked, and with the Trash left out if that is asked for
        let picked = self.filter.borrow().clone();
        let filter = Filter {
            exclude: if self.hide_trash.get() {
                self.trash_folders()
            } else {
                Vec::new()
            },
            ..picked.clone()
        };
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
        let mut words: Vec<(String, Option<Drop>)> = removable(&picked, &root)
            .into_iter()
            .map(|(w, d)| (w, Some(d)))
            .collect();
        if self.hide_trash.get() {
            words.push(("not in the Trash".to_owned(), None));
        }
        self.chips.set_visible(!words.is_empty());
        self.clear_button.set_visible(!words.is_empty());
        for (w, drop) in words.iter().cloned() {
            let b = gtk::Button::builder()
                .label(format!("{w}  ✕"))
                .tooltip_text("Remove this filter")
                .css_classes(["pill", "caption"])
                .focusable(false)
                .build();
            let weak = self.me.borrow().clone();
            b.connect_clicked(move |_| {
                let Some(s) = weak.upgrade() else { return };
                match drop {
                    Some(drop) => {
                        let was = s.filter.borrow().clone();
                        drop(&mut s.filter.borrow_mut());
                        s.before.borrow_mut().push(was);
                        s.refresh();
                    }
                    None => s.set_hide_trash(false),
                }
            });
            self.chips.insert(&b, -1);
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
                if slice == Slice::Type {
                    "attachment"
                } else {
                    "message"
                },
                r.bytes as f64 / max as f64,
                b.bytes,
            ));
        }
        let nothing_yet = slice == Slice::Type && b.rows.is_empty();
        self.more.set_visible(b.more > 0 || nothing_yet);
        self.more.set_label(&if nothing_yet {
            "Nothing looked inside yet: s looks inside the big messages for what is attached"
                .to_owned()
        } else {
            format!("and {} more, smaller than these", count_text(b.more as u64))
        });
        if let Some(row) = self
            .list
            .row_at_index(selected.min(b.rows.len().saturating_sub(1) as i32))
        {
            self.list.select_row(Some(&row));
        }
        *self.rows.borrow_mut() = b;

        // the biggest messages of what is picked
        let found = storage::messages(&dir, &filter, Order::Biggest, BIGGEST);
        self.biggest_title.set_label(&if words.is_empty() {
            "Biggest messages".to_owned()
        } else {
            "Biggest of these".to_owned()
        });
        let at = self.biggest.selected_row().map_or(0, |r| r.index());
        while let Some(c) = self.biggest.first_child() {
            self.biggest.remove(&c);
        }
        for m in &found {
            self.biggest.append(&message_widget(m));
        }
        if let Some(row) = self
            .biggest
            .row_at_index(at.min(found.len().saturating_sub(1) as i32))
        {
            self.biggest.select_row(Some(&row));
        }
        *self.found.borrow_mut() = found;
        self.show_hint();
    }

    fn show_hint(&self) {
        let hint = if self.on_messages.get() {
            "j k move · Enter opens in a tab · w goes back to the breakdown · r reviews all · d cleans up all"
        } else if self.before.borrow().is_empty() {
            "j k move · Enter narrows to the row · w moves to the messages · Tab, 1–9, 0 or i changes the cut"
        } else {
            "j k move · Enter narrows · Backspace widens · w moves to the messages · Tab, 1–9, 0 or i changes the cut"
        };
        self.status.set_label(hint);
    }

    /// Which list the keys move in: the breakdown, or the messages.
    fn set_pane(&self, messages: bool) {
        self.on_messages.set(messages);
        self.show_hint();
    }

    /// Count again what the index knows, after mail moved.
    pub(crate) fn rescan(self: &Rc<Self>) {
        self.scan();
        self.refresh();
    }

    /// Open the biggest messages (what the right-hand list shows) in a tab,
    /// the one at `at` showing.
    fn open_review(self: &Rc<Self>, at: usize) {
        let items: Vec<Item> = self
            .found
            .borrow()
            .iter()
            .map(|m| Item {
                path: m.path.clone(),
                size: m.size,
                flagged: m.flagged,
                unread: m.unread,
                from: m.from.clone(),
                subject: m.subject.clone(),
                date: m.date,
                keeper: None,
            })
            .collect();
        let label = format!("the biggest of {}", self.picked_words());
        crate::review::open(&self.main, items, &label, at);
    }

    fn move_row(&self, by: &str) {
        let (list, n) = if self.on_messages.get() {
            (&self.biggest, self.found.borrow().len() as i32)
        } else {
            (&self.list, self.rows.borrow().rows.len() as i32)
        };
        if n == 0 {
            return;
        }
        let at = list.selected_row().map_or(0, |r| r.index());
        let to = match by {
            "next" => (at + 1).min(n - 1),
            "prev" => (at - 1).max(0),
            "first" => 0,
            "last" => n - 1,
            "page-down" => (at + 10).min(n - 1),
            "page-up" => (at - 10).max(0),
            _ => at,
        };
        if let Some(row) = list.row_at_index(to) {
            list.select_row(Some(&row));
            // keep it in view
            row.grab_focus();
            list.set_can_focus(false);
        }
    }

    /// Pick the messages of the selected row.
    fn narrow(self: &Rc<Self>) {
        if self.on_messages.get() {
            if let Some(at) = self.biggest.selected_row().map(|r| r.index() as usize) {
                self.open_review(at);
            }
            return;
        }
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
        if all && self.hide_trash.get() {
            self.hide_trash.set(false);
            self.quiet.set(true);
            self.trash_toggle.set_active(false);
            self.quiet.set(false);
            if self.before.borrow().is_empty() && *self.filter.borrow() == Filter::default() {
                self.refresh();
                return;
            }
        }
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
            "duplicates" => {
                let now = self.filter.borrow().clone();
                let next = Filter {
                    duplicates: !now.duplicates,
                    ..now.clone()
                };
                if now.duplicates {
                    self.before.borrow_mut().pop();
                } else {
                    self.before.borrow_mut().push(now);
                }
                *self.filter.borrow_mut() = next;
                self.refresh();
            }
            "review" => self.review(p.arg(0) == Some("list")),
            "hide-trash" => self.set_hide_trash(match p.arg(0) {
                Some("on") => true,
                Some("off") => false,
                _ => !self.hide_trash.get(),
            }),
            "pane" => self.set_pane(match p.arg(0) {
                Some("messages") => true,
                Some("rows") => false,
                _ => !self.on_messages.get(),
            }),
            "cleanup" => self.cleanup()?,
            "undo" => {
                self.main.execute("undo")?;
                self.scan();
                self.refresh();
            }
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

    /// The Trash folders of every account.
    fn trash_folders(&self) -> Vec<std::path::PathBuf> {
        use rical_maildir::store::Role;
        self.state
            .borrow()
            .folders
            .iter()
            .filter(|f| f.role == Role::Trash)
            .map(|f| f.path.clone())
            .collect()
    }

    /// Leave the Trash folders out of the totals and lists, or put them back.
    fn set_hide_trash(self: &Rc<Self>, on: bool) {
        self.hide_trash.set(on);
        self.quiet.set(true);
        self.trash_toggle.set_active(on);
        self.quiet.set(false);
        self.refresh();
    }

    /// Folders a clean-up never touches: Drafts and the Trash.
    fn untouchable(&self) -> Vec<std::path::PathBuf> {
        use rical_maildir::store::Role;
        self.state
            .borrow()
            .folders
            .iter()
            .filter(|f| matches!(f.role, Role::Drafts | Role::Trash))
            .map(|f| f.path.clone())
            .collect()
    }

    /// Which account each folder is in (a key; the same for all when there
    /// is one), by the app's own idea of accounts.
    fn account_map(&self) -> std::collections::HashMap<std::path::PathBuf, String> {
        let s = self.state.borrow();
        let accounts = s.accounts_raw();
        s.folders
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    crate::state::account_in(&accounts, &f.name).unwrap_or_default(),
                )
            })
            .collect()
    }

    /// The accounts whose folders mirror each other as Gmail's do: the one
    /// with an All Mail has every message there, and the rest are labels.
    fn label_accounts(
        &self,
        of: &std::collections::HashMap<std::path::PathBuf, String>,
    ) -> std::collections::HashSet<String> {
        self.state
            .borrow()
            .folders
            .iter()
            .filter(|f| {
                f.path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("all mail"))
            })
            .filter_map(|f| of.get(&f.path).cloned())
            .collect()
    }

    /// The messages the filter picks (the extra copies if it is about
    /// duplicates), found off the main thread.
    fn find(self: &Rc<Self>, order: Order, then: impl FnOnce(&Rc<Storage>, Vec<Item>) + 'static) {
        let Some(dir) = self.cache_dir() else { return };
        let (accounts, filter, never) = (
            self.account_map(),
            self.filter.borrow().clone(),
            self.untouchable(),
        );
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let items = gio::spawn_blocking(move || {
                let item = |m: Found, keeper: Option<std::path::PathBuf>| Item {
                    path: m.path,
                    size: m.size,
                    flagged: m.flagged,
                    unread: m.unread,
                    from: m.from,
                    subject: m.subject,
                    date: m.date,
                    keeper,
                };
                if filter.duplicates {
                    let f = Filter {
                        exclude: never,
                        ..filter
                    };
                    let acct = |p: &std::path::Path| accounts.get(p).cloned().unwrap_or_default();
                    let mut all: Vec<Extra> = storage::extras(&dir, &acct, &f);
                    if order == Order::Biggest {
                        all.sort_by_key(|e| std::cmp::Reverse(e.copy.size));
                    }
                    all.into_iter()
                        .map(|e| item(e.copy, Some(e.keeper)))
                        .collect()
                } else {
                    let f = Filter {
                        exclude: never,
                        ..filter
                    };
                    storage::messages(&dir, &f, order, usize::MAX >> 1)
                        .into_iter()
                        .map(|m| item(m, None))
                        .collect()
                }
            })
            .await
            .unwrap_or_default();
            if let Some(s) = weak.upgrade() {
                then(&s, items);
            }
        });
    }

    /// Words for what is picked, for a title.
    fn picked_words(&self) -> String {
        let words = chips(&self.filter.borrow(), &self.mail_root());
        if words.is_empty() {
            "everything".to_owned()
        } else {
            words.join(", ")
        }
    }

    /// The picked messages as a list in the mail tab, biggest first: to read,
    /// and to act on one by one, or pick some and delete.
    fn review(self: &Rc<Self>, in_list: bool) {
        const MOST_IN_LIST: usize = 3000;
        self.find(Order::Biggest, move |s, items| {
            if items.is_empty() {
                s.toast("Nothing is picked");
                return;
            }
            if !in_list {
                let label = s.picked_words();
                crate::review::open(&s.main, items, &label, 0);
                return;
            }
            let n = items.len();
            let paths: Vec<_> = items
                .into_iter()
                .take(MOST_IN_LIST)
                .map(|i| i.path)
                .collect();
            let label = format!("storage: {}", s.picked_words());
            match s.main.show_found(&paths, &label) {
                Ok(()) if n > MOST_IN_LIST => {
                    s.toast(&format!("The biggest {MOST_IN_LIST} of {n}. Esc goes back"))
                }
                Ok(()) => {}
                Err(e) => s.toast(&e),
            }
        });
    }

    /// Ask, then move what is picked to the Trash (or remove the extra
    /// copies of Gmail-style accounts), as one undo step.
    fn cleanup(self: &Rc<Self>) -> Result<(), String> {
        let filter = self.filter.borrow().clone();
        if filter.is_empty() {
            return Err(
                "that is everything: narrow it first (Enter on a sender, a year, a folder…)".into(),
            );
        }
        self.find(Order::Oldest, move |s, items| {
            s.confirm_cleanup(filter, items)
        });
        Ok(())
    }

    fn confirm_cleanup(self: &Rc<Self>, filter: Filter, items: Vec<Item>) {
        if items.is_empty() {
            self.toast("Nothing is picked");
            return;
        }
        let items = Rc::new(items);
        let accounts = Rc::new(self.account_map());
        let labels = Rc::new(self.label_accounts(&accounts));
        let gmail = {
            let (labels, accounts) = (labels.clone(), accounts.clone());
            move |i: &Item| {
                i.path
                    .parent()
                    .and_then(std::path::Path::parent)
                    .and_then(|f| accounts.get(f))
                    .is_some_and(|a| labels.contains(a))
            }
        };

        // what a person picked on purpose is not "protected" from them
        let can_flag = filter.flagged.is_none();
        let can_unread = filter.unread.is_none();
        let keep_flagged = gtk::CheckButton::builder()
            .label("Keep flagged messages")
            .active(true)
            .visible(can_flag)
            .build();
        let keep_unread = gtk::CheckButton::builder()
            .label("Keep unread messages")
            .active(true)
            .visible(can_unread)
            .build();
        let extra = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        extra.append(&keep_flagged);
        extra.append(&keep_unread);

        let dialog = adw::AlertDialog::builder().extra_child(&extra).build();
        dialog.add_responses(&[
            ("cancel", "_Cancel"),
            ("review", "_Review First"),
            ("go", "_Clean Up"),
        ]);
        dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let update = {
            let (dialog, items, keep_flagged, keep_unread) = (
                dialog.clone(),
                items.clone(),
                keep_flagged.clone(),
                keep_unread.clone(),
            );
            let gmail = gmail.clone();
            let duplicates = filter.duplicates;
            Rc::new(move || {
                let t = tally(
                    &items,
                    keep_flagged.is_active(),
                    keep_unread.is_active(),
                    &gmail,
                );
                let n = t.to_trash + t.to_remove;
                dialog.set_heading(Some(&if duplicates && t.to_remove > 0 && t.to_trash > 0 {
                    format!("Clean up {n} extra copies?")
                } else if duplicates && t.to_remove > 0 {
                    format!("Remove {n} extra copies?")
                } else if duplicates {
                    format!("Move {n} extra copies to the Trash?")
                } else {
                    format!("Move {n} messages to the Trash?")
                }));
                let mut body = format!("{} in all.", size_text(t.bytes));
                if duplicates {
                    body += "\n\nOf each message that is in several places one copy stays: \nAll Mail, else the inbox, else an archive.";
                }
                if t.to_trash > 0 {
                    body += &format!(
                        "\n\n{} go to the Trash of their account, where you can get them back. \
                         The space is freed when the Trash is emptied.",
                        t.to_trash
                    );
                }
                if t.to_remove > 0 {
                    body += &format!(
                        "\n\n{} are labels of messages that stay in All Mail, so only that copy goes. \
                         (Moving it to the Trash would trash the message itself.)",
                        t.to_remove
                    );
                }
                let kept = t.kept_flagged + t.kept_unread;
                if kept > 0 {
                    body += &format!("\n\n{kept} flagged or unread are left alone.");
                }
                body += "\n\nDrafts and the Trash are never touched, and u undoes this.";
                dialog.set_body(&body);
                dialog.set_response_enabled("go", n > 0);
            })
        };
        update();
        for c in [&keep_flagged, &keep_unread] {
            let update = update.clone();
            c.connect_toggled(move |_| update());
        }

        let weak = Rc::downgrade(self);
        let (flag, unread) = (keep_flagged, keep_unread);
        dialog.connect_response(None, move |_, r| {
            let Some(s) = weak.upgrade() else { return };
            let (kf, ku) = (
                flag.is_active() && can_flag,
                unread.is_active() && can_unread,
            );
            match r {
                "review" => {
                    let picked: Vec<Item> = chosen(&items, kf, ku).cloned().collect();
                    let label = s.picked_words();
                    crate::review::open(&s.main, picked, &label, 0);
                }
                "go" => {
                    let work: Vec<_> = chosen(&items, kf, ku).cloned().collect();
                    s.carry(work, &gmail);
                }
                _ => {}
            }
        });
        dialog.present(Some(&self.main.window));
    }

    /// Do a clean-up off the main thread, then tell the window.
    fn carry(self: &Rc<Self>, items: Vec<Item>, gmail: &impl Fn(&Item) -> bool) {
        // each to the Trash of its own account, found once per folder
        let mut dest: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf> =
            Default::default();
        let work: Vec<(Item, How)> = items
            .into_iter()
            .map(|i| {
                let how = if i.keeper.is_some() && gmail(&i) {
                    How::Remove
                } else {
                    let from = i
                        .path
                        .parent()
                        .and_then(std::path::Path::parent)
                        .map(std::path::Path::to_owned)
                        .unwrap_or_default();
                    How::Trash(
                        dest.entry(from)
                            .or_insert_with(|| {
                                self.state
                                    .borrow()
                                    .folder_for(&i.path, rical_maildir::store::Role::Trash)
                            })
                            .clone(),
                    )
                };
                (i, how)
            })
            .collect();
        self.main.quiet();
        let weak = Rc::downgrade(self);
        self.status
            .set_label(&format!("Cleaning up {} messages…", work.len()));
        glib::spawn_future_local(async move {
            let done = gio::spawn_blocking(move || carry_out(work)).await;
            let Some(s) = weak.upgrade() else { return };
            let Ok(d) = done else {
                s.toast("The clean-up stopped unexpectedly");
                return;
            };
            let mut said = Vec::new();
            if d.trashed > 0 {
                said.push(format!("{} to the Trash", d.trashed));
            }
            if d.removed > 0 {
                said.push(format!("{} extra copies removed", d.removed));
            }
            let mut text = if said.is_empty() {
                "Nothing was changed".to_owned()
            } else {
                format!("{} ({}). u to undo", said.join(", "), size_text(d.bytes))
            };
            if d.missing > 0 {
                text += &format!("; {} were already gone", d.missing);
            }
            if let Some(first) = d.failed.first() {
                log::warn!("clean-up: {first}");
                text += &format!("; {} could not be done: {first}", d.failed.len());
            }
            if d.undo.is_empty() {
                s.toast(&text);
            } else {
                s.main
                    .bulk_done(crate::state::Undo::Batch(d.undo), &d.gone, &text);
            }
            // what the index knows is out of date: count again what moved
            s.scan();
            s.refresh();
        });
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

/// One message a clean-up would act on.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) path: std::path::PathBuf,
    pub(crate) size: u64,
    pub(crate) flagged: bool,
    pub(crate) unread: bool,
    /// What a list shows of it.
    pub(crate) from: String,
    pub(crate) subject: String,
    pub(crate) date: i64,
    /// For an extra copy: the copy of the same message that stays.
    pub(crate) keeper: Option<std::path::PathBuf>,
}
/// What a clean-up comes to with the protections as they are set.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    to_trash: usize,
    to_remove: usize,
    bytes: u64,
    kept_flagged: usize,
    kept_unread: usize,
}

/// Which items to act on: all, less the flagged and the unread if those are kept.
fn chosen(items: &[Item], keep_flagged: bool, keep_unread: bool) -> impl Iterator<Item = &Item> {
    items
        .iter()
        .filter(move |i| !(keep_flagged && i.flagged) && !(keep_unread && i.unread))
}

fn tally(
    items: &[Item],
    keep_flagged: bool,
    keep_unread: bool,
    gmail: &dyn Fn(&Item) -> bool,
) -> Tally {
    let mut t = Tally::default();
    for i in items {
        if keep_flagged && i.flagged {
            t.kept_flagged += 1;
        } else if keep_unread && i.unread {
            t.kept_unread += 1;
        } else {
            t.bytes += i.size;
            if i.keeper.is_some() && gmail(i) {
                t.to_remove += 1;
            } else {
                t.to_trash += 1;
            }
        }
    }
    t
}

/// What was done: the undo steps, the messages that went from where they
/// were, and what could not be.
#[derive(Default)]
pub(crate) struct Done {
    pub(crate) undo: Vec<crate::state::Undo>,
    pub(crate) gone: Vec<std::path::PathBuf>,
    pub(crate) trashed: usize,
    pub(crate) removed: usize,
    pub(crate) bytes: u64,
    pub(crate) missing: usize,
    pub(crate) failed: Vec<String>,
}

pub(crate) enum How {
    /// Into the Trash folder of its account.
    Trash(std::path::PathBuf),
    /// Gone, as the copy that stays has the same message.
    Remove,
}

/// Do it: move or remove each message. A message another client moved
/// since is found again by its name; one that is gone is counted, and a
/// copy is only removed while the copy that stays is still there, the same size.
pub(crate) fn carry_out(work: Vec<(Item, How)>) -> Done {
    use crate::state::Undo;
    use rical_maildir::store;
    let mut d = Done::default();
    for (item, how) in work {
        let path = if item.path.exists() {
            item.path.clone()
        } else if let Some(p) = store::relocate(&item.path) {
            p
        } else {
            d.missing += 1;
            continue;
        };
        let Some(folder) = path
            .parent()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_owned)
        else {
            d.failed
                .push(format!("{}: not in a folder", path.display()));
            continue;
        };
        match how {
            How::Trash(dest) => match store::move_to(&path, &dest) {
                Ok(now) => {
                    d.undo.push(Undo::Moved {
                        now,
                        back_to: folder,
                    });
                    d.trashed += 1;
                }
                Err(e) => {
                    d.failed.push(format!("{e:#}"));
                    continue;
                }
            },
            How::Remove => {
                let keeper = item.keeper.clone().unwrap_or_default();
                let same = std::fs::metadata(&keeper)
                    .ok()
                    .zip(std::fs::metadata(&path).ok())
                    .is_some_and(|(a, b)| a.len() == b.len());
                if !same {
                    d.failed.push(format!(
                        "{}: the copy that stays is not there",
                        path.display()
                    ));
                    continue;
                }
                let flags = store::flags_of(&path);
                match store::remove(&path) {
                    Ok(()) => {
                        d.undo.push(Undo::Removed {
                            keeper,
                            folder,
                            flags,
                        });
                        d.removed += 1;
                    }
                    Err(e) => {
                        d.failed.push(format!("{e:#}"));
                        continue;
                    }
                }
            }
        }
        d.bytes += item.size;
        d.gone.push(item.path);
    }
    d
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

fn row_widget(
    label: &str,
    bytes: u64,
    messages: u64,
    noun: &str,
    share: f64,
    total: u64,
) -> gtk::Widget {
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
            "{} {noun}{} · {of}",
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

pub(crate) fn message_widget(m: &Found) -> gtk::Widget {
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

    fn msg(dir: &std::path::Path, flags: &str, text: &str) -> std::path::PathBuf {
        for s in ["cur", "new", "tmp"] {
            std::fs::create_dir_all(dir.join(s)).unwrap();
        }
        let p = dir
            .join("cur")
            .join(format!("{}:2,{flags}", rical_maildir::store::unique_name()));
        std::fs::write(&p, text).unwrap();
        p
    }

    fn item(
        path: &std::path::Path,
        keeper: Option<&std::path::Path>,
        flagged: bool,
        unread: bool,
    ) -> Item {
        Item {
            size: std::fs::metadata(path).map_or(0, |m| m.len()),
            path: path.to_owned(),
            flagged,
            unread,
            from: String::new(),
            subject: String::new(),
            date: 0,
            keeper: keeper.map(std::path::Path::to_owned),
        }
    }

    #[test]
    fn protections_leave_flagged_and_unread_alone_and_the_tally_says_how_many() {
        let d = tempfile::tempdir().unwrap();
        let p = msg(&d.path().join("a/INBOX"), "S", "x");
        let k = msg(&d.path().join("a/All Mail"), "S", "x");
        let items = vec![
            item(&p, None, false, false),
            item(&p, None, true, false),
            item(&p, None, false, true),
            item(&p, Some(&k), false, false),
        ];
        let gmail = |i: &Item| i.keeper.is_some();
        let t = tally(&items, true, true, &gmail);
        assert_eq!(
            (t.to_trash, t.to_remove, t.kept_flagged, t.kept_unread),
            (1, 1, 1, 1)
        );
        let t = tally(&items, false, false, &gmail);
        assert_eq!(
            (t.to_trash, t.to_remove, t.kept_flagged, t.kept_unread),
            (3, 1, 0, 0)
        );
        assert_eq!(chosen(&items, true, true).count(), 2);
    }

    #[test]
    fn a_clean_up_trashes_or_removes_and_one_undo_puts_it_all_back() {
        let d = tempfile::tempdir().unwrap();
        let inbox = d.path().join("a/INBOX");
        let all = d.path().join("a/[Gmail]/All Mail");
        let trash = d.path().join("a/Trash");
        let (big, label, keeper) = (
            msg(&inbox, "S", "a message to throw away"),
            msg(&inbox, "FS", "the same everywhere"),
            msg(&all, "S", "the same everywhere"),
        );
        let work = vec![
            (item(&big, None, false, false), How::Trash(trash.clone())),
            (item(&label, Some(&keeper), true, false), How::Remove),
        ];
        let done = carry_out(work);
        assert_eq!(
            (done.trashed, done.removed, done.missing, done.failed.len()),
            (1, 1, 0, 0)
        );
        assert!(!big.exists() && !label.exists() && keeper.exists());
        assert_eq!(std::fs::read_dir(trash.join("cur")).unwrap().count(), 1);
        assert_eq!(done.gone, [big, label.clone()]);

        // undo: the trashed one moves back, the removed one is copied from the keeper, flags and all
        let mut back = Vec::new();
        crate::window::Window::undo_step(crate::state::Undo::Batch(done.undo), &mut back).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(std::fs::read_dir(trash.join("cur")).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(inbox.join("cur")).unwrap().count(), 2);
        let restored = back
            .iter()
            .find(|p| std::fs::read_to_string(p).unwrap() == "the same everywhere")
            .unwrap();
        assert!(rical_maildir::store::flags_of(restored).flagged);
    }

    #[test]
    fn a_copy_is_only_removed_while_the_one_that_stays_is_there() {
        let d = tempfile::tempdir().unwrap();
        let copy = msg(&d.path().join("a/INBOX"), "S", "same");
        let keeper = msg(&d.path().join("a/All Mail"), "S", "same");
        let other = msg(&d.path().join("a/Other"), "S", "different length");
        // the keeper is gone, or is not the same size: nothing is removed
        std::fs::remove_file(&keeper).unwrap();
        let done = carry_out(vec![(
            item(&copy, Some(&keeper), false, false),
            How::Remove,
        )]);
        assert_eq!((done.removed, done.failed.len()), (0, 1));
        assert!(copy.exists());
        let done = carry_out(vec![(item(&copy, Some(&other), false, false), How::Remove)]);
        assert_eq!(done.removed, 0);
        assert!(copy.exists());
        // a message already gone is counted, not an error
        std::fs::remove_file(&other).unwrap();
        let ghost = Item {
            path: d.path().join("a/Other/cur/gone:2,S"),
            size: 5,
            from: String::new(),
            subject: String::new(),
            date: 0,
            flagged: false,
            unread: false,
            keeper: None,
        };
        let done = carry_out(vec![(ghost, How::Trash(d.path().join("a/Trash")))]);
        assert_eq!((done.missing, done.trashed, done.failed.len()), (1, 0, 0));
    }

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
